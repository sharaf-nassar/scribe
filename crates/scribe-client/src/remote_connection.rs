//! Recovery belongs to one remote desktop, never to the local upgrade queue.

use std::convert::Infallible;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};

use scribe_client::lan_dial::{LanDialError, LanDialErrorKind};
use scribe_client::remote::{PickerKey, PickerView, ReconnectAction, ReconnectOverlay};
use scribe_common::ids::WindowId;
use scribe_common::protocol::{LanRefusal, ServerMessage, WindowInfo};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, oneshot};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::{
    IpcSink, IpcThread, LanConnectOutcome, RemoteTarget, Shared, Transport, redial_for_reclaim,
    remote_dial, serve_connection,
};

#[cfg(test)]
mod tests;

const MAX_RETRIES: u32 = 8;
const PROBE_INTERVAL: Duration = Duration::from_secs(30);
const REPLY_TIMEOUT: Duration = Duration::from_secs(20);

/// Why a served connection ended on purpose, on either transport.
///
/// A stream that merely failed (I/O, a protocol fault, the watchdog, a torn
/// writer) is the `Err` beside this in the connection's `Result`. These are
/// the ends a supervisor has to tell apart. They once travelled as `Ok(())`,
/// as an error string, or as a flag the supervisor read back out of shared
/// state after the fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEnd {
    /// The server acknowledged this window's own close. Nothing is left to
    /// redial for, and a redial would claim a window the server destroyed.
    WindowClosed,
    /// The host ended the link by policy and said why. Remote only.
    Severed(LanRefusal),
    /// Every terminal this window showed exited while its link was down, so
    /// the window quits as it would after a live last-session exit. Remote only.
    SessionsGone,
    /// The host released the window this connection was displaced from, so a
    /// plain claim can have it back. Remote only.
    RejoinAvailable,
}

/// Why an attempt never produced a served connection, or why the one it
/// produced was lost.
#[derive(Debug)]
pub enum Failure {
    Transport(String),
    /// This machine could not present its own device identity, so the peer
    /// was never contacted. Retried like a lost link, described as ours.
    Local(String),
    Refused(LanRefusal),
    ChangedPeer,
    Cancelled,
}

/// The one mapping from a failed dial to what the supervisor does about it.
impl From<LanDialError> for Failure {
    fn from(error: LanDialError) -> Self {
        match error.kind() {
            LanDialErrorKind::Local => Self::Local(error.to_string()),
            LanDialErrorKind::Unreachable => Self::Transport(error.to_string()),
            LanDialErrorKind::PeerChanged => Self::ChangedPeer,
        }
    }
}

/// Only a real approval hold gets the host's full two-minute decision budget.
pub async fn await_approval(
    handshake: impl Future<Output = LanConnectOutcome>,
    pending: &Notify,
) -> Result<LanConnectOutcome, Failure> {
    tokio::pin!(handshake);
    tokio::select! {
        result = &mut handshake => Ok(result),
        () = pending.notified() => timeout(Duration::from_secs(130), handshake).await
            .map_err(|_| Failure::Transport("remote approval timed out".into())),
        () = sleep(Duration::from_secs(10)) => Err(Failure::Transport("remote preamble timed out".into())),
    }
}

struct Prompt {
    overlay: ReconnectOverlay,
    response: Option<oneshot::Sender<ReconnectAction>>,
}

#[derive(Default)]
pub struct Recovery {
    prompt: Mutex<Option<Prompt>>,
    retire_consent: AtomicBool,
}

impl Recovery {
    fn show(
        &self,
        overlay: ReconnectOverlay,
        shared: &Shared,
    ) -> oneshot::Receiver<ReconnectAction> {
        let (response, rx) = oneshot::channel();
        *self.prompt.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Prompt { overlay, response: Some(response) });
        shared.generation.bump();
        rx
    }

    fn clear(&self) {
        self.prompt.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    }

    pub(super) fn active(&self) -> bool {
        self.prompt.lock().is_ok_and(|prompt| prompt.is_some())
    }

    pub(super) fn view(&self) -> Option<PickerView> {
        self.prompt.lock().ok()?.as_ref().map(|prompt| prompt.overlay.view())
    }

    pub(super) fn retire(&self, shared: &Shared) {
        if let Ok(mut bridge) = shared.clipboard.lock() {
            *bridge = super::ClipboardBridge::default();
        }
        if let Ok(mut prompts) = shared.agent_prompt.lock() {
            *prompts = super::AgentPromptSlot::default();
        }
        // The host has already failed these to their callers.
        if let Ok(mut remote) = shared.remote.lock() {
            remote.retire_actions();
        }
        self.retire_consent.store(true, Ordering::Release);
        shared.generation.bump();
    }

    pub(super) fn take_retired_consent(&self) -> bool {
        self.retire_consent.swap(false, Ordering::AcqRel)
    }

    // A response belongs to this prompt only. Two clicks cannot cancel the next dial.
    pub(super) fn respond(&self, key: PickerKey) {
        let Ok(mut state) = self.prompt.lock() else { return };
        let Some(prompt) = state.as_mut() else { return };
        let action = prompt.overlay.key_action(key);
        if action != ReconnectAction::None
            && let Some(tx) = prompt.response.take()
            && tx.send(action).is_err()
        {
            tracing::debug!("recovery prompt already finished");
        }
    }
}

fn delay(attempt: u32) -> Duration {
    Duration::from_millis((500_u64 << attempt.saturating_sub(1).min(5)).min(15_000))
}

/// Only a previously usable window earns automatic retries. A refused device
/// must not keep raising approval prompts, and a changed host never gets Hello.
fn settled(
    target: &RemoteTarget,
    failure: &Failure,
    established: bool,
    attempt: u32,
) -> Option<ReconnectOverlay> {
    let peer = || target.label.clone();
    match *failure {
        Failure::Cancelled => Some(ReconnectOverlay::settled_cancelled(peer())),
        Failure::ChangedPeer => Some(ReconnectOverlay::changed_peer(peer())),
        Failure::Refused(reason) if reason != LanRefusal::Busy => {
            Some(ReconnectOverlay::settled_refused(peer(), reason))
        }
        Failure::Refused(_) | Failure::Transport(_) | Failure::Local(_)
            if established && attempt < MAX_RETRIES =>
        {
            None
        }
        Failure::Refused(reason) => Some(ReconnectOverlay::settled_refused(peer(), reason)),
        Failure::Transport(_) => Some(ReconnectOverlay::settled_unreachable(peer(), target.route)),
        Failure::Local(_) => Some(ReconnectOverlay::settled_local(peer())),
    }
}

async fn attempt<S: AsyncRead + AsyncWrite + Unpin>(
    ctx: &mut IpcThread,
    target: &RemoteTarget,
    number: u32,
    first: bool,
    dial: &impl AsyncFn(&Shared, &RemoteTarget) -> Result<S, Failure>,
) -> Result<LinkEnd, Failure> {
    let response = (number > 0).then(|| {
        target
            .recovery
            .show(ReconnectOverlay::reconnecting(target.label.clone(), number), &ctx.shared)
    });
    let run = async {
        if number > 0 {
            sleep(delay(number)).await;
        }
        let stream = dial(&ctx.shared, target).await?;
        if !first {
            ctx.sink.reset_remote_outbox();
        }
        let transport = Transport::Remote {
            window_id: ctx.window_claim().or_else(remote_dial::remote_dial_window_from_env),
            takeover: first && remote_dial::remote_dial_takeover_from_env(),
        };
        let (reader, writer) = tokio::io::split(stream);
        serve_connection(ctx, reader, writer, transport).await.map_err(Failure::Transport)
    };
    let Some(response) = response else { return run.await };
    tokio::select! {
        biased;
        Ok(ReconnectAction::Cancel) = response => Err(Failure::Cancelled),
        result = run => result,
    }
}

/// What the supervisor does with the attempt that just ended.
enum Step {
    /// The window is finished; the supervisor returns.
    Stop,
    /// The user asked for a displaced window back: dial at once, fresh budget.
    Reclaim,
    /// Dial again after the next backoff step, spending one retry.
    Retry,
    /// Stop dialling and show this until the user answers it.
    Settle(ReconnectOverlay),
}

/// Decide the next step from how the attempt ended.
///
/// `reclaim` is consulted only for a window that still exists, so a reclaim
/// request is never consumed on behalf of a closed one. A released window is
/// rejoined on the ordinary retry budget and backoff whether or not this
/// window was usable before: the host has just admitted this device and said
/// the window is free, so there is nothing for the user to confirm, and the
/// budget still bounds a host that keeps displacing and releasing.
fn next_step(
    target: &RemoteTarget,
    result: &Result<LinkEnd, Failure>,
    reclaim: impl FnOnce() -> bool,
    established: bool,
    attempt: u32,
) -> Step {
    let settle = |failure: &Failure| {
        settled(target, failure, established, attempt).map_or(Step::Retry, Step::Settle)
    };
    match result {
        Ok(LinkEnd::WindowClosed) => Step::Stop,
        _ if reclaim() => Step::Reclaim,
        Ok(LinkEnd::SessionsGone) => Step::Stop,
        Ok(LinkEnd::Severed(reason)) => settle(&Failure::Refused(*reason)),
        Ok(LinkEnd::RejoinAvailable) if attempt < MAX_RETRIES => Step::Retry,
        Ok(LinkEnd::RejoinAvailable) => {
            Step::Settle(ReconnectOverlay::settled_unreachable(target.label.clone(), target.route))
        }
        Err(failure) => settle(failure),
    }
}

pub async fn supervise<S: AsyncRead + AsyncWrite + Unpin>(
    ctx: &mut IpcThread,
    target: &RemoteTarget,
    dial: impl AsyncFn(&Shared, &RemoteTarget) -> Result<S, Failure>,
) {
    let mut established = false;
    let mut reclaiming = false;
    let mut number = 0;
    let mut first = true;
    loop {
        let result = attempt(ctx, target, number, first, &dial).await;
        first = false;
        if super::connection_ended(ctx) {
            established = true;
            number = 0;
        }
        ctx.sink.reset_remote_outbox();
        target.recovery.retire(&ctx.shared);
        let reclaim = || redial_for_reclaim(&ctx.shared.reclaim, &mut reclaiming);
        let overlay = match next_step(target, &result, reclaim, established, number) {
            Step::Stop => return,
            Step::Reclaim => {
                number = 0;
                continue;
            }
            Step::Retry => {
                log_attempt_end(&result, number);
                number += 1;
                continue;
            }
            Step::Settle(overlay) => overlay,
        };
        log_attempt_end(&result, number);
        let response = target.recovery.show(overlay, &ctx.shared);
        if !matches!(response.await, Ok(ReconnectAction::Reconnect)) {
            if let Ok(mut lifecycle) = ctx.shared.lifecycle.lock() {
                lifecycle.on_quit_requested();
            }
            ctx.shared.generation.bump();
            return;
        }
        number = 1;
    }
}

fn log_attempt_end(result: &Result<LinkEnd, Failure>, attempt: u32) {
    match result {
        Err(Failure::Transport(error)) => {
            tracing::warn!(%error, attempt, "remote connection failed");
        }
        Err(Failure::Local(error)) => {
            tracing::warn!(%error, attempt, "this machine could not start the remote dial");
        }
        Ok(LinkEnd::RejoinAvailable) => {
            tracing::info!(attempt, "remote window was released; claiming it again");
        }
        _ => {}
    }
}

/// A stale TCP connection may still occupy the window on the host after wake.
/// Wait for a release or a free seat, then try another *plain* claim. Names
/// alone cannot prove that the incumbent is our old connection.
#[derive(Default)]
pub struct Occupancy(Option<usize>);

impl Occupancy {
    fn released(&mut self, window: &WindowInfo) -> bool {
        let previous = self.0.replace(window.participant_count);
        !window.connected || previous.is_some_and(|count| window.participant_count < count)
    }
}

/// What the reader has already seen on this connection, as the gate needs it.
#[derive(Debug, Clone, Copy)]
pub struct Seen {
    /// `Welcome` has assigned this connection its window.
    pub adopted: bool,
    /// No `SessionList` has been dispatched on this connection yet.
    pub first_session_list: bool,
}

/// The gate's ruling on one frame from a remote host.
///
/// The gate only decides. Every effect a ruling implies is carried out by the
/// reader, which is what lets the rules be tested without a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admit {
    /// Hand the frame to the dispatcher.
    Dispatch,
    /// Dispatch it, and let the window ask for its first shell: none was ever
    /// acknowledged and the host's inventory is still empty.
    DispatchArmingShell,
    /// Drop it. A displaced connection is no longer the window's.
    Skip,
    /// A probe reply for the watchdog. The first one of a window being
    /// restored is acknowledged only `after_drain`: once the replayed output
    /// has been applied.
    Reply { after_drain: bool },
    /// The window is no longer this connection's: raise the banner, and tell
    /// the watchdog this is all the inventory there will be.
    Displaced,
    /// The connection is over for this reason.
    End(LinkEnd),
    /// The host broke the protocol; the stream cannot be trusted further.
    Reject(&'static str),
}

/// The admission rules for frames from a remote host, in the order they
/// apply. Nothing reaches the dispatcher before `Welcome`, a second or
/// mismatched `Welcome` is refused, and a displaced connection passes only
/// what lets the window leave.
pub struct RemoteGate {
    /// This window has seen a session list before, so this is a redial.
    resuming: bool,
    standing: Standing,
    occupancy: Occupancy,
    claim: Option<WindowId>,
}

/// Where this connection stands with the window it claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The window is this connection's, and its first probe reply has not
    /// yet waited for the restored output.
    Restoring,
    /// The window is this connection's and has been restored.
    Live,
    /// Another controller holds the window, or its share ended. Nothing on
    /// this connection undoes that; only a new one can claim it.
    Displaced,
}

impl RemoteGate {
    pub(super) fn new(resuming: bool, claim: Option<WindowId>) -> Self {
        Self { resuming, standing: Standing::Restoring, occupancy: Occupancy::default(), claim }
    }

    /// Rule on one frame. `attached` says whether this window had terminals
    /// attached; it is asked only for an empty first inventory on a redial.
    pub(super) fn admit(
        &mut self,
        message: &ServerMessage,
        seen: Seen,
        attached: impl FnOnce() -> bool,
    ) -> Admit {
        match message {
            ServerMessage::RemoteDisconnect { reason } => Admit::End(LinkEnd::Severed(*reason)),
            ServerMessage::Welcome { window_id, .. }
                if seen.adopted || self.claim.is_some_and(|id| id != *window_id) =>
            {
                Admit::Reject("unexpected remote window assignment")
            }
            ServerMessage::Welcome { .. } => Admit::Dispatch,
            _ if !seen.adopted => Admit::Reject("remote application frame arrived before Welcome"),
            ServerMessage::WindowList { windows } => self.probe_reply(windows, seen),
            // A share that ended is this connection's last word on the window
            // too: the host refuses what it asks about it from then on. The
            // host says `WindowTakenOver` next, but hosts from before
            // 2026-12-24 left it at this when their own window closed.
            ServerMessage::ShareEnded { .. } if self.standing != Standing::Displaced => {
                self.standing = Standing::Displaced;
                Admit::Displaced
            }
            ServerMessage::WindowTakenOver { .. } => {
                self.standing = Standing::Displaced;
                Admit::Displaced
            }
            ServerMessage::QuitRequested | ServerMessage::WindowClosed { .. } => Admit::Dispatch,
            _ if self.standing == Standing::Displaced => Admit::Skip,
            ServerMessage::SessionList { sessions, .. }
                if self.resuming && seen.first_session_list && sessions.is_empty() =>
            {
                if attached() {
                    Admit::End(LinkEnd::SessionsGone)
                } else {
                    Admit::DispatchArmingShell
                }
            }
            _ => Admit::Dispatch,
        }
    }

    fn probe_reply(&mut self, windows: &[WindowInfo], seen: Seen) -> Admit {
        if self.resuming
            && self.standing == Standing::Displaced
            && seen.first_session_list
            && let Some(window) = windows.iter().find(|row| Some(row.window_id) == self.claim)
            && self.occupancy.released(window)
        {
            return Admit::End(LinkEnd::RejoinAvailable);
        }
        let after_drain = self.standing == Standing::Restoring;
        if after_drain {
            self.standing = Standing::Live;
        }
        Admit::Reply { after_drain }
    }
}

/// Monotonic clocks can pause during sleep. A wall-clock gap only asks for
/// an earlier probe; it never declares a healthy connection dead.
async fn next_probe_budget() -> Duration {
    let deadline = tokio::time::Instant::now() + PROBE_INTERVAL;
    loop {
        let before = SystemTime::now();
        sleep(Duration::from_secs(3)).await;
        if before.elapsed().is_ok_and(|elapsed| elapsed >= Duration::from_secs(12)) {
            return Duration::from_secs(5);
        }
        if tokio::time::Instant::now() >= deadline {
            return REPLY_TIMEOUT;
        }
    }
}

/// A `WindowList` reply is an ordered round trip behind the new attachments.
/// Never cancel a partial frame read to probe: a timeout retires the stream.
#[derive(Default)]
pub struct LinkWatch {
    inventory: Notify,
    reply: Notify,
    last_read: Mutex<Option<Instant>>,
}

/// A single replay can take longer than a probe budget. Observe bytes without
/// cancelling a partial frame or treating progress as the ordered reply.
pub struct ProgressReader<'a, R> {
    pub inner: R,
    pub watch: Option<&'a LinkWatch>,
}

impl<R: AsyncRead + Unpin> AsyncRead for ProgressReader<'_, R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = std::pin::Pin::new(&mut this.inner).poll_read(cx, buf);
        if buf.filled().len() > before
            && let Some(watch) = this.watch
        {
            *watch.last_read.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Instant::now());
        }
        result
    }
}

impl LinkWatch {
    pub(super) fn inventory_received(&self) {
        self.inventory.notify_one();
    }

    pub(super) fn received_reply(&self) {
        self.reply.notify_one();
    }

    async fn probe(&self, sink: &IpcSink, budget: Duration) -> Result<(), String> {
        sink.list_windows().map_err(|error| error.to_string())?;
        let start = Instant::now();
        // Continuous unrelated output must not keep a broken input path alive.
        let limit = start + budget * 4;
        let mut deadline = start + budget;
        while timeout_at(deadline, self.reply.notified()).await.is_err() {
            let last = *self.last_read.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            deadline = (last.unwrap_or(start) + budget).min(limit);
            if deadline <= Instant::now() {
                return Err("remote desktop stopped responding".to_owned());
            }
        }
        Ok(())
    }

    pub(super) async fn monitor(
        &self,
        shared: &Shared,
        sink: &IpcSink,
    ) -> Result<Infallible, String> {
        let Some(target) = &shared.remote_target else { return std::future::pending().await };
        timeout(REPLY_TIMEOUT, self.inventory.notified())
            .await
            .map_err(|_| "remote session list timed out".to_owned())?;
        self.probe(sink, Duration::from_mins(1)).await?;
        if shared.remote.lock().is_ok_and(|remote| remote.displaced().is_none()) {
            sink.finish_remote_restore();
        }
        shared.connected.store(true, Ordering::Release);
        target.recovery.clear();
        shared.generation.bump();
        loop {
            self.probe(sink, next_probe_budget().await).await?;
        }
    }
}
