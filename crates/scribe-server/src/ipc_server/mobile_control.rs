//! Session input for authenticated mobile connections: an exclusive lease
//! where the host hands control over, or leaseless typing where it shares.

use super::session_access::{Access, Attachment, HeldControl};
use super::{Arc, IpcServerState, SessionId, WindowId};
use scribe_common::protocol::TerminalSize;
use scribe_remote_core::session::{
    ControlRole, ControlStatus, InputAction, InputOutcome, Refusal, Request, Response,
};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt as _;

const INPUT_DEADLINE: Duration = Duration::from_secs(2);

fn free_claim(server: &IpcServerState) -> bool {
    matches!(
        server.remote_control.sharing_snapshot().control_acquisition,
        scribe_common::config::ControlAcquisition::FreeClaim
    )
}

struct Target {
    writer: Arc<tokio::sync::Mutex<tokio::io::WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>,
    handoff: Arc<tokio::sync::Mutex<()>>,
    authority: crate::session_control::SharedAuthority,
    term: Arc<
        tokio::sync::Mutex<
            alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>,
        >,
    >,
    exit: Arc<crate::session_exit::SessionExitGate>,
    desktop_focus: Arc<std::sync::atomic::AtomicBool>,
    sinks: super::ClientWriter,
    ai_state_revision: Option<u64>,
}

async fn target(
    live_sessions: &super::LiveSessionRegistry,
    session: SessionId,
) -> Result<Target, Refusal> {
    let sessions = live_sessions.read().await;
    let live = sessions.get(&session).ok_or(Refusal::SessionNotFound)?;
    Ok(Target {
        writer: Arc::clone(&live.handles.pty_write),
        handoff: Arc::clone(&live.handles.input_handoff),
        authority: Arc::clone(&live.handles.input_authority),
        term: Arc::clone(&live.handles.term),
        exit: Arc::clone(&live.handles.exit_gate),
        desktop_focus: Arc::clone(&live.handles.has_focus),
        sinks: Arc::clone(&live.handles.client_writer),
        ai_state_revision: live.meta.ai_state.as_ref().map(|_| live.ai_state_revision),
    })
}

async fn eligible(
    server: &IpcServerState,
    session: SessionId,
    sinks: &super::ClientWriter,
) -> Result<Option<WindowId>, Refusal> {
    let window = server.workspace_manager.read().await.window_for_session(session);
    if window.is_none() && !super::lock_sinks(sinks).is_empty() {
        return Err(Refusal::DesktopUpdateRequired);
    }
    if let Some(window) = window {
        let shares = server.window_shares.read().await;
        if shares.get(&window).is_some_and(|share| {
            share.participants.values().any(|participant| {
                participant.session_controls != super::SessionControlSupport::Supported
            })
        }) {
            return Err(Refusal::DesktopUpdateRequired);
        }
    }
    Ok(window)
}

fn lease_error(error: crate::session_control::ControlError) -> Refusal {
    match error {
        crate::session_control::ControlError::NotHolder => Refusal::ControlLost,
        crate::session_control::ControlError::RepeatedInput => Refusal::RepeatedInput,
        crate::session_control::ControlError::Exhausted => Refusal::ResourceLimit,
        crate::session_control::ControlError::Busy => Refusal::InputBusy,
    }
}

pub(super) async fn status(
    access: Access<'_>,
    attachment: &mut Attachment,
    renew: bool,
) -> ControlStatus {
    expire(access, attachment).await;
    let Ok(target) = target(&access.server.live_sessions, attachment.session).await else {
        return ControlStatus::default();
    };
    let permission = eligible(access.server, attachment.session, &target.sinks).await;
    if attachment
        .held
        .as_ref()
        .is_some_and(|held| !permission.as_ref().is_ok_and(|window| *window == held.window))
    {
        disconnect(access, attachment).await;
    }
    let mut authority = target.authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if renew
        && let Some(held) = &attachment.held
        && authority.renew(access.identity.connection, held.epoch, Instant::now()).is_err()
    {
        attachment.held = None;
    }
    let now = Instant::now();
    let connection = access.identity.connection;
    let shared = access.server.remote_control.shares_input();
    // A decision or lapse is reported exactly once to the requester.
    let denied = authority.take_request_outcome(connection, now) == Some(false);
    let pending = authority.pending(now).is_some_and(|pending| pending.connection == connection);
    // A desktop grant created the lease outside this connection's request
    // loop; record it so later input names the granted epoch.
    if let Some(lease) = authority.holder(now)
        && lease.connection == connection
        && attachment.held.as_ref().is_none_or(|held| held.epoch != lease.epoch)
    {
        let window = permission.as_ref().ok().copied().flatten();
        attachment.held = Some(HeldControl { epoch: lease.epoch, window });
    }
    let holder = authority.holder(now);
    let yours = holder.is_some_and(|lease| lease.connection == connection);
    let role = if yours {
        ControlRole::Holder
    } else if pending {
        ControlRole::Pending
    } else {
        ControlRole::Observer
    };
    if shared {
        // Nothing is claimed on a sharing host. Typing still waits for every
        // desktop in the window to be one that shows who is connected, since
        // that presence stands in for per-session consent.
        return ControlStatus {
            holder: holder.map(|lease| lease.label.clone()),
            shared: attachment.ready && holder.is_none() && permission.is_ok(),
            refusal: permission.err(),
            ..ControlStatus::default()
        };
    }
    ControlStatus {
        holder: holder.map(|lease| lease.label.clone()),
        epoch: holder.filter(|_| yours).map(|lease| lease.epoch),
        role,
        can_claim: permission.is_ok() && attachment.ready && role == ControlRole::Observer,
        refusal: permission.err().or(denied.then_some(Refusal::ApprovalDenied)),
        shared: false,
    }
}

/// The sharing setting changed. A lease or petition granted under the old
/// setting ends with it, so a host that now shares is not left locked out of
/// its own session, and every window learns what its devices may now do.
pub(super) async fn sharing_changed(server: &IpcServerState) {
    let ended: Vec<_> = {
        let now = Instant::now();
        let sessions = server.live_sessions.read().await;
        sessions
            .iter()
            .filter_map(|(id, live)| {
                let mut authority = live
                    .handles
                    .input_authority
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let active = authority.holder(now).is_some() || authority.pending(now).is_some();
                active.then(|| authority.revoke()).map(|()| *id)
            })
            .collect()
    };
    for session in ended {
        after_control_change(server, session).await;
    }
    super::session_access::notify_desktop_windows(server).await;
}

pub(super) async fn deadline(access: Access<'_>, attachment: &Attachment) -> Option<Instant> {
    let target = target(&access.server.live_sessions, attachment.session).await.ok()?;
    target
        .authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .deadline(access.identity.connection)
}

pub(super) async fn expire(access: Access<'_>, attachment: &mut Attachment) {
    let Ok(target) = target(&access.server.live_sessions, attachment.session).await else {
        attachment.held = None;
        return;
    };
    let expired = target
        .authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expire(access.identity.connection, Instant::now());
    if expired {
        disconnect(access, attachment).await;
    }
}

pub(super) async fn disconnect(access: Access<'_>, attachment: &mut Attachment) {
    let held = attachment.held.take();
    let had_lease = held.is_some();
    let old = held.and_then(|held| held.window);
    let mut owned = false;
    if let Ok(target) = target(&access.server.live_sessions, attachment.session).await {
        // The connection's write future has finished or was cancelled before
        // cleanup. Invalidate only this connection, never a later holder.
        let mut authority =
            target.authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let connection = access.identity.connection;
        owned = authority.deadline(connection).is_some()
            || authority
                .pending(Instant::now())
                .is_some_and(|pending| pending.connection == connection);
        authority.disconnected(connection);
    }
    if !had_lease && !owned {
        return;
    }
    notify(access.server, attachment.session, old).await;
    let server = access.server.clone();
    let session = attachment.session;
    tokio::spawn(async move {
        after_control_change(&server, session).await;
    });
}

/// A desktop's exclusive `Hello` took the window. Every session's authority is
/// revoked, claimed or not: this is the only fence between the new connection
/// and a claim checked, or input admitted, before it. Its own attach does not
/// repeat it.
pub(super) async fn desktop_attached(server: &IpcServerState, window: WindowId) {
    let ids = server.workspace_manager.read().await.sessions_for_window(window);
    let changed: Vec<_> = {
        let sessions = server.live_sessions.read().await;
        ids.into_iter()
            .filter(|id| {
                let Some(session) = sessions.get(id) else { return false };
                let mut authority = session
                    .handles
                    .input_authority
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let active = authority.holder(Instant::now()).is_some();
                authority.revoke();
                active
            })
            .collect()
    };
    for id in &changed {
        after_control_change(server, *id).await;
    }
    super::session_access::notify_desktop_window(server, window).await;
}

/// Every control transition ends here: focus reporting follows the effective
/// controller, and a geometry override ends with the desktop size restored.
///
/// An `AttachSessions` that ends a claim is the exception, because it brings
/// a size of its own. It does both parts itself, as it attaches
/// (`attach_flow`), and leaves no override behind for a later call here.
pub(super) async fn after_control_change(server: &IpcServerState, session: SessionId) {
    refresh_focus(&server.live_sessions, session).await;
    if restore_desktop_size(&server.live_sessions, session).await {
        super::broadcast_post_resize_snapshot(session, &server.live_sessions).await;
    }
}

/// Take the desktop size an ended override owes and apply it. Returns whether
/// the grid moved.
///
/// Both happen under the session's replay order, which an attach holds from
/// before it installs its sink until its replay is out. Taken without it, an
/// old size could be applied after the attach's own. It is let go before the
/// caller's repaint, which takes it again.
///
/// The order is not taken when nothing is owed, which is nearly always. A
/// workspace move ends here for every session it moved and must not wait for
/// an attach over that. Nothing can come to be owed in between: only a phone
/// in control records a size, and the end of its control ends here again.
async fn restore_desktop_size(
    live_sessions: &super::LiveSessionRegistry,
    session: SessionId,
) -> bool {
    let Ok(target) = target(live_sessions, session).await else { return false };
    let owed = target
        .authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .owes_geometry_restore(Instant::now());
    if !owed {
        return false;
    }
    let order = Arc::clone(&super::lock_sinks(&target.sinks).replay_order);
    let _order = order.lock().await;
    let restore = target
        .authority
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take_geometry_restore(Instant::now());
    let Some(size) = restore else { return false };
    let moved = super::apply_session_resize(session, size, live_sessions).await;
    if moved {
        super::note_unpaced_resize_apply(session, live_sessions).await;
    }
    moved
}

/// [`refresh_focus`] on a task of its own, for an attach: a program that is
/// not reading its input must not hold the attach's replay back.
pub fn refresh_focus_soon(live_sessions: &super::LiveSessionRegistry, session: SessionId) {
    let live_sessions = Arc::clone(live_sessions);
    tokio::spawn(async move { refresh_focus(&live_sessions, session).await });
}

async fn refresh_focus(live_sessions: &super::LiveSessionRegistry, session: SessionId) {
    let Ok(target) = target(live_sessions, session).await else { return };
    let update = async {
        let _handoff = target.handoff.lock().await;
        let mut writer = target.writer.lock().await;
        if !target
            .term
            .lock()
            .await
            .mode()
            .contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT)
        {
            return Ok::<_, std::io::Error>(());
        }
        let mobile = target
            .authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .holder(Instant::now())
            .is_some();
        let focused = mobile || target.desktop_focus.load(std::sync::atomic::Ordering::Relaxed);
        writer.write_all(if focused { super::FOCUS_GAINED } else { super::FOCUS_LOST }).await
    };
    if !matches!(tokio::time::timeout(INPUT_DEADLINE, update).await, Ok(Ok(()))) {
        tracing::debug!(%session, "focus refresh after control change could not be delivered");
    }
}

async fn notify(server: &IpcServerState, session: SessionId, old: Option<WindowId>) {
    let current = server.workspace_manager.read().await.window_for_session(session);
    if let Some(window) = current {
        super::session_access::notify_desktop_window(server, window).await;
    }
    if let Some(window) = old.filter(|old| Some(*old) != current) {
        super::session_access::notify_desktop_window(server, window).await;
    }
}

pub(super) async fn dispatch(
    request: Request,
    attachment: Option<&mut Attachment>,
    access: Access<'_>,
) -> Response {
    let id = request.id();
    let Some(attachment) = attachment else { return refused(id, Refusal::StaleAttachment) };
    let (Request::Claim { attachment_id: supplied, .. }
    | Request::Release { attachment_id: supplied, .. }
    | Request::Input { attachment_id: supplied, .. }
    | Request::Resize { attachment_id: supplied, .. }) = &request
    else {
        return refused(id, Refusal::InvalidRequest);
    };
    if supplied != &attachment.id {
        return refused(id, Refusal::StaleAttachment);
    }
    match request {
        Request::Claim { .. } => match claim(access, attachment).await {
            Ok(()) => Response::Control {
                request_id: id,
                control: status(access, attachment, false).await,
            },
            Err(reason) => refused(id, reason),
        },
        Request::Release { epoch, .. } => {
            // Epoch zero never names a lease; it withdraws a pending petition.
            if attachment.held.as_ref().is_none_or(|held| held.epoch != epoch) && epoch != 0 {
                return refused(id, Refusal::ControlLost);
            }
            disconnect(access, attachment).await;
            Response::Control { request_id: id, control: status(access, attachment, false).await }
        }
        Request::Input { epoch, sequence, action, .. } => {
            match input(access, attachment, epoch, sequence, action).await {
                Ok(outcome) => Response::Input { request_id: id, sequence, outcome },
                Err(reason) => refused(id, reason),
            }
        }
        Request::Resize { epoch, columns, rows, .. } => {
            match resize(access, attachment, epoch, (columns, rows)).await {
                Ok((columns, rows)) => Response::Resized { request_id: id, columns, rows },
                Err(reason) => refused(id, reason),
            }
        }
        _ => refused(id, Refusal::InvalidRequest),
    }
}

const fn refused(request_id: u64, reason: Refusal) -> Response {
    Response::Refused { request_id, reason }
}

async fn claim(access: Access<'_>, attachment: &mut Attachment) -> Result<(), Refusal> {
    // A sharing host hands out no lease; the next status says so.
    if !attachment.ready || access.server.remote_control.shares_input() {
        return Err(Refusal::NotReady);
    }
    let target = target(&access.server.live_sessions, attachment.session).await?;
    let operation = async {
        let _handoff = target.handoff.lock().await;
        let _writer = target.writer.lock().await;
        if target.exit.is_finalized() {
            return Err(Refusal::SessionNotFound);
        }
        let generation =
            target.authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation();
        let window = eligible(access.server, attachment.session, &target.sinks).await?;
        let label: String =
            access.identity.label.chars().filter(|value| !value.is_control()).take(128).collect();
        let mut authority =
            target.authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if authority.generation() != generation {
            return Err(Refusal::ControlLost);
        }
        // Asked again under the authority: the setting is stored before
        // `sharing_changed` takes this lock to revoke, so a claim that waited
        // across a switch to sharing can never create a lease after it.
        if access.server.remote_control.shares_input() {
            return Err(Refusal::NotReady);
        }
        if !free_claim(access.server) {
            // Request-and-grant: the desktop decides; status reports pending.
            authority
                .request(access.identity.connection, label, Instant::now())
                .map_err(lease_error)?;
            return Ok(None);
        }
        let epoch = authority
            .claim(access.identity.connection, label, Instant::now())
            .map_err(lease_error)?;
        Ok(Some(HeldControl { epoch, window }))
    };
    let held =
        tokio::time::timeout(INPUT_DEADLINE, operation).await.map_err(|_| Refusal::InputBusy)??;
    let Some(held) = held else {
        notify(access.server, attachment.session, None).await;
        return Ok(());
    };
    let window = held.window;
    attachment.held = Some(held);
    after_control_change(access.server, attachment.session).await;
    notify(access.server, attachment.session, window).await;
    Ok(())
}

/// The desktop's grant or denial. Authorization matches reclaim: the session
/// must belong to the window and the participant must be an eligible owner or
/// controller. Stale requests are ignored; a grant creates the lease under the
/// same handoff/writer serialization as any other control transition.
pub(super) async fn decide_desktop(
    context: &mut super::ClientDispatchContext<'_>,
    session_id: SessionId,
    request_id: u64,
    accept: bool,
) {
    if !super::session_access::desktop_may_control(context, session_id).await {
        return;
    }
    let Ok(target) = target(&context.server.live_sessions, session_id).await else { return };
    let decision = async {
        let _handoff = target.handoff.lock().await;
        let _writer = target.writer.lock().await;
        target
            .authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .decide(request_id, accept, Instant::now())
            .is_ok()
    };
    match tokio::time::timeout(INPUT_DEADLINE, decision).await {
        Ok(true) => after_control_change(context.server, session_id).await,
        Ok(false) => tracing::debug!(%session_id, request_id, "stale session control decision"),
        Err(_) => {
            super::send_error(
                context.writer,
                "Session input is busy; retry the decision after the current paste finishes",
            )
            .await;
        }
    }
    super::session_access::notify_desktop_window(context.server, context.window_id).await;
}

/// The controller's explicit size for its one session. Desktop panes keep
/// their own layout; their size requests are restored when control ends.
async fn resize(
    access: Access<'_>,
    attachment: &mut Attachment,
    epoch: u64,
    (columns, rows): (u16, u16),
) -> Result<(u16, u16), Refusal> {
    if !attachment.ready {
        return Err(Refusal::NotReady);
    }
    if attachment.held.as_ref().is_none_or(|held| held.epoch != epoch) {
        return Err(Refusal::ControlLost);
    }
    scribe_remote_core::frame::validate_size(columns, rows).map_err(|_| Refusal::InvalidRequest)?;
    let (target, resize_fd, authority, (cell_width, cell_height)) = {
        let sessions = access.server.live_sessions.read().await;
        let live = sessions.get(&attachment.session).ok_or(Refusal::SessionNotFound)?;
        (
            live.grid_target(attachment.session),
            Arc::clone(&live.handles.resize_fd),
            Arc::clone(&live.handles.input_authority),
            (live.meta.cell_width, live.meta.cell_height),
        )
    };
    {
        use alacritty_terminal::grid::Dimensions as _;
        // The override is recorded with the Term held, as an attach asks for
        // one with the Term held: a desktop size lands either before the grid
        // is read here or as the size to restore, never between the two.
        let term = target.term.lock().await;
        let current = TerminalSize {
            cols: u16::try_from(term.columns()).map_err(|_| Refusal::InternalError)?,
            rows: u16::try_from(term.screen_lines()).map_err(|_| Refusal::InternalError)?,
            cell_width,
            cell_height,
        };
        authority
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_geometry_override(access.identity.connection, epoch, current, Instant::now())
            .map_err(lease_error)?;
    }
    let size = TerminalSize { cols: columns, rows, cell_width, cell_height };
    let reflowed = super::resize_term(&target, size).await;
    if let Err(error) = super::set_pty_winsize(resize_fd.as_ref(), size) {
        tracing::warn!(session = %attachment.session, %error, "mobile TIOCSWINSZ failed");
    }
    super::note_unpaced_resize_apply(attachment.session, &access.server.live_sessions).await;
    if reflowed {
        super::broadcast_post_resize_snapshot(attachment.session, &access.server.live_sessions)
            .await;
    }
    Ok((columns, rows))
}

/// What lets one input through: the lease this connection holds, scoped to
/// the window it was granted in, or the host sharing the session.
#[derive(Clone, Copy)]
enum Grant {
    Lease { epoch: u64, scope: Option<WindowId> },
    Shared,
}

/// Admit one input under the PTY writer, after its bytes are known to be
/// valid: a refused input never consumes a sequence number.
async fn admit(
    access: Access<'_>,
    target: &Target,
    grant: Grant,
    (session, sequence): (SessionId, u64),
    shared_sequence: &mut u64,
) -> Result<(), Refusal> {
    let now = Instant::now();
    match grant {
        Grant::Lease { epoch, scope } => {
            if eligible(access.server, session, &target.sinks).await? != scope {
                return Err(Refusal::ControlLost);
            }
            target
                .authority
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_input(access.identity.connection, epoch, sequence, now)
                .map_err(lease_error)
        }
        Grant::Shared => {
            // The setting may have changed while this input waited its turn.
            if !access.server.remote_control.shares_input() {
                return Err(Refusal::ControlLost);
            }
            // Whichever window the session is in, its desktops must be able
            // to show this device.
            eligible(access.server, session, &target.sinks).await?;
            if sequence <= *shared_sequence {
                return Err(Refusal::RepeatedInput);
            }
            // The same gate desktop typing passes: no one holds a lease.
            if !crate::session_control::permits_legacy(&target.authority) {
                return Err(Refusal::InputBusy);
            }
            *shared_sequence = sequence;
            Ok(())
        }
    }
}

async fn input(
    access: Access<'_>,
    attachment: &mut Attachment,
    epoch: u64,
    sequence: u64,
    action: InputAction,
) -> Result<InputOutcome, Refusal> {
    if !attachment.ready {
        return Err(Refusal::NotReady);
    }
    // Epoch zero never names a lease: it is how a shared session is typed in.
    let grant = match attachment.held.as_ref().filter(|held| held.epoch == epoch) {
        Some(held) => Grant::Lease { epoch, scope: held.window },
        None if epoch == 0 && access.server.remote_control.shares_input() => Grant::Shared,
        None => return Err(Refusal::ControlLost),
    };
    let session = attachment.session;
    let shared_sequence = &mut attachment.shared_sequence;
    let target = target(&access.server.live_sessions, session).await?;
    let mut admitted = false;
    let operation = async {
        let _handoff = target.handoff.lock().await;
        let mut writer = target.writer.lock().await;
        if target.exit.is_finalized() {
            return Err(Refusal::SessionNotFound);
        }
        let bytes = encode(&action, &target).await?;
        admit(access, &target, grant, (session, sequence), shared_sequence).await?;
        admitted = true;
        if bytes.is_empty() {
            return Ok(InputOutcome::NoBytes);
        }
        match tokio::time::timeout(INPUT_DEADLINE, writer.write_all(&bytes)).await {
            Ok(Ok(())) => Ok(InputOutcome::Written),
            _ => Ok(InputOutcome::Uncertain),
        }
    };
    // Waiting for another input transaction is bounded independently of the
    // write itself. No retry or re-send occurs after an uncertain write.
    let result = match tokio::time::timeout(Duration::from_secs(4), operation).await {
        Ok(result) => result,
        Err(_) if admitted => Ok(InputOutcome::Uncertain),
        Err(_) => Err(Refusal::InputBusy),
    };
    // The writer and handoff locks must be released before taking the registry lock.
    if matches!(result, Ok(InputOutcome::Written))
        && matches!(
            action,
            InputAction::Text { .. } | InputAction::Key { .. } | InputAction::Paste { .. }
        )
        && let Some(revision) = target.ai_state_revision
    {
        super::update_live_session(session, &access.server.live_sessions, |live| {
            if live.ai_state_revision == revision {
                super::dismiss_persisted_attention_state(live);
            }
        })
        .await;
    }
    if matches!(
        result,
        Ok(InputOutcome::Uncertain)
            | Err(Refusal::ControlLost
                | Refusal::ApprovalRequired
                | Refusal::DesktopUpdateRequired)
    ) {
        disconnect(access, attachment).await;
    }
    result
}

async fn encode(action: &InputAction, target: &Target) -> Result<Vec<u8>, Refusal> {
    let bytes = match action {
        InputAction::Text { text, submit } => {
            if text.len() > super::MAX_KEY_INPUT_BYTES || text.chars().any(char::is_control) {
                return Err(Refusal::InvalidRequest);
            }
            let mut bytes = text.as_bytes().to_vec();
            if *submit {
                use scribe_remote_core::keyboard::{
                    KeyInput, KeyLocation, KeyState, KeyToken, Modifiers, NamedKey,
                };
                let enter = KeyInput {
                    token: KeyToken::Named(NamedKey::Enter),
                    base: None,
                    text: None,
                    modifiers: Modifiers::default(),
                    location: KeyLocation::Standard,
                    state: KeyState::Pressed,
                };
                let terminal = target.term.lock().await;
                let modes = crate::session_frame::capture_modes(*terminal.mode());
                bytes.extend(encode_stroke(enter, modes));
            }
            bytes
        }
        InputAction::Paste { text } => {
            // No escape can enter, so the text cannot forge the end marker.
            if text.chars().any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')) {
                return Err(Refusal::InvalidRequest);
            }
            let bracketed = target
                .term
                .lock()
                .await
                .mode()
                .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE);
            if bracketed {
                [b"\x1b[200~", text.as_bytes(), b"\x1b[201~"].concat()
            } else {
                text.as_bytes().to_vec()
            }
        }
        InputAction::Wheel { column, row, up } => {
            use alacritty_terminal::grid::Dimensions as _;
            let terminal = target.term.lock().await;
            // A swipe can arrive after the application exited or the pane shrank.
            if !crate::session_frame::capture_modes(*terminal.mode()).wheel
                || usize::from(*column) >= terminal.columns()
                || usize::from(*row) >= terminal.screen_lines()
            {
                return Ok(Vec::new());
            }
            let button = if *up { 64 } else { 65 };
            format!("\x1b[<{button};{};{}M", u32::from(*column) + 1, u32::from(*row) + 1)
                .into_bytes()
        }
        InputAction::Key { key } => {
            if key.state != scribe_remote_core::keyboard::KeyState::Pressed {
                return Err(Refusal::InvalidRequest);
            }
            if key.text.as_ref().is_some_and(|text| text.len() > super::MAX_KEY_INPUT_BYTES) {
                return Err(Refusal::ResourceLimit);
            }
            let terminal = target.term.lock().await;
            let modes = crate::session_frame::capture_modes(*terminal.mode());
            encode_stroke(key.clone(), modes)
        }
    };
    if bytes.len() > super::MAX_KEY_INPUT_BYTES {
        return Err(Refusal::ResourceLimit);
    }
    Ok(bytes)
}

fn encode_stroke(
    mut key: scribe_remote_core::keyboard::KeyInput,
    modes: scribe_remote_core::frame::InputModes,
) -> Vec<u8> {
    let mut bytes = scribe_remote_core::keyboard::encode(&key, modes.into()).unwrap_or_default();
    key.state = scribe_remote_core::keyboard::KeyState::Released;
    bytes.extend(scribe_remote_core::keyboard::encode(&key, modes.into()).unwrap_or_default());
    bytes
}
