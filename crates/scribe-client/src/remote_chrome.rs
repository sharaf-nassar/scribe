//! Feature 013 remote (tailnet) chrome state shared between the IPC reader and
//! the GPUI window.
//!
//! The tailnet surface reaches the running client from four directions and they
//! all land here, behind one mutex, exactly as [`crate::lan`] holds the
//! feature-014 LAN surface:
//!
//! * **Discovery / environment.** The startup remote probe's
//!   [`RemoteEnv`](scribe_common::protocol::ServerMessage::RemoteEnv) and
//!   [`RemotePeerList`](scribe_common::protocol::ServerMessage::RemotePeerList)
//!   answers say whether Tailscale is there at all and which machines are on
//!   its tailnet. A dial this client makes is not kept here:
//!   it is the same on both routes and lives in [`crate::lan`].
//! * **Displacement.** A
//!   [`WindowTakenOver`](scribe_common::protocol::ServerMessage::WindowTakenOver)
//!   parks a [`LostControlState`] here; the window renders the frozen banner
//!   from it and suppresses every keystroke but the one-action reclaim. A
//!   [`RemoteDisconnect`](scribe_common::protocol::ServerMessage::RemoteDisconnect)
//!   records the typed reason the peer severed the link.
//! * **Automation.** `RunAction` and `RunActionCorrelated` are queued here for
//!   the foreground to execute, because the action they name (open a tab, split
//!   a pane, focus a session) may only be run on the thread that owns the window.
//!
//! Everything here is display-independent: the state is a set of plain values
//! plus one derived actionable [`RemoteChrome::status_line`], so the whole
//! module is testable without a window.

use std::collections::VecDeque;

use scribe_common::protocol::{AutomationAction, LanRefusal, RemotePeerInfo};

use crate::lost_control::LostControlState;

/// How many automation requests are held for the foreground.
///
/// Automation is a human-paced surface (`scribe action …` from a shell), and the
/// foreground drains the queue every lifecycle tick, so a backlog this deep only
/// happens when the window is wedged — at which point replaying a minute of
/// stale actions would be worse than losing them.
const MAX_QUEUED_ACTIONS: usize = 16;

/// One foreground action, optionally tied to an agent completion report.
#[derive(Debug, Clone)]
pub struct QueuedAction {
    pub action: AutomationAction,
    pub correlation_id: Option<u64>,
}

/// This machine's own tailnet environment, from the last
/// [`RemoteEnv`](scribe_common::protocol::ServerMessage::RemoteEnv).
///
/// It fails closed: any `LocalAPI` error on the server answers
/// `tailscale_detected: false`, which is exactly the shape that drives the
/// passive "Tailscale not detected" copy (FR-015).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemoteEnvSummary {
    /// Whether the server reached `tailscaled` at all.
    pub tailscale_detected: bool,
}

/// Tailnet state the IPC reader folds server answers into and the window
/// renders.
#[derive(Debug, Default)]
pub struct RemoteChrome {
    /// The tailnet's machines from the last `RemotePeerList`, in server order.
    peers: Vec<RemotePeerInfo>,
    /// This machine's own tailnet environment, once probed.
    env: Option<RemoteEnvSummary>,
    /// What the current connection said about itself; see [`LinkState`].
    link: LinkState,
    /// Automation actions taken off the wire and not yet run by the foreground.
    actions: VecDeque<QueuedAction>,
}

/// What one connection said about its own standing. It is true of that
/// connection only, so [`RemoteChrome::retire_link`] drops it whole.
#[derive(Debug, Default)]
struct LinkState {
    /// The displaced-client state a `WindowTakenOver` raised. `Some` freezes the
    /// window: the render pass draws the banner and the key path drops every
    /// keystroke but the reclaim.
    displaced: Option<LostControlState>,
    /// The typed reason the peer severed this connection, from the last
    /// `RemoteDisconnect`.
    severed: Option<LanRefusal>,
}

impl RemoteChrome {
    /// Empty state: no peers, no environment, not displaced.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the peer list from a `RemotePeerList` reply.
    pub fn set_peers(&mut self, peers: Vec<RemotePeerInfo>) {
        self.peers = peers;
    }

    /// The peers from the last `RemotePeerList`.
    #[must_use]
    pub fn peers(&self) -> &[RemotePeerInfo] {
        &self.peers
    }

    /// How many of the tailnet's machines are online right now. Offline-but-known peers
    /// are excluded, so this is what a connect affordance would offer.
    #[must_use]
    pub fn online_peer_count(&self) -> usize {
        self.peers.iter().filter(|peer| peer.online).count()
    }

    /// Record this machine's own tailnet environment from a `RemoteEnv` reply.
    pub fn set_env(&mut self, env: RemoteEnvSummary) {
        self.env = Some(env);
    }

    /// Freeze the window under a displaced banner naming the new controller.
    pub fn displace(&mut self, state: LostControlState) {
        self.link.displaced = Some(state);
    }

    /// The displaced state, when this window has lost control.
    #[must_use]
    pub fn displaced(&self) -> Option<&LostControlState> {
        self.link.displaced.as_ref()
    }

    /// Clear the displaced state for a user-initiated reclaim.
    ///
    /// Returns whether the window was actually displaced, so the caller only
    /// puts a reclaim on the wire for a banner that was really up.
    pub fn reclaim(&mut self) -> bool {
        self.link.displaced.take().is_some()
    }

    /// Record the typed reason the peer severed this connection.
    pub fn sever(&mut self, reason: LanRefusal) {
        self.link.severed = Some(reason);
    }

    /// The typed reason the peer severed this connection, if it did.
    #[must_use]
    pub fn severed(&self) -> Option<LanRefusal> {
        self.link.severed
    }

    /// Forget what the previous connection said about itself: the lost-control
    /// banner and the sever reason.
    ///
    /// The peers and the environment are the machine's and are kept. The
    /// automation queue is not touched here either, because this runs before
    /// every `Hello` on both transports; a connection that ended drops what it
    /// must through [`Self::retire_correlated_actions`], and a remote link the
    /// whole queue through [`Self::retire_actions`].
    pub fn retire_link(&mut self) {
        self.link = LinkState::default();
    }

    /// Drop every correlated action the ended connection delivered and the
    /// foreground has not run yet, on either transport.
    ///
    /// The server fails each outstanding action when the connection that
    /// carried it goes away, so its caller has already been told the action did
    /// not happen and may retry it. The foreground does not drain the queue
    /// while the window is displaced or a recovery overlay is up, so an action
    /// left here would run after the redial, possibly hours later, on whatever
    /// tab is focused by then, and its completion would be dropped as stale. A
    /// reserved slot is a promise to the connection that reserved it, not to
    /// the next one. A plain action was failed to nobody and is kept.
    pub fn retire_correlated_actions(&mut self) {
        let before = self.actions.len();
        self.actions.retain(|queued| queued.correlation_id.is_none());
        let dropped = before - self.actions.len();
        if dropped > 0 {
            tracing::warn!(dropped, "dropped agent actions queued on an ended connection");
        }
    }

    /// Drop every action an ended remote link delivered, plain ones included:
    /// its redial may take hours, and they name whatever is focused by then.
    pub fn retire_actions(&mut self) {
        let dropped = self.actions.len();
        self.actions.clear();
        if dropped > 0 {
            tracing::warn!(dropped, "dropped automation actions queued on an ended remote link");
        }
    }

    /// Queue one legacy action for the foreground to execute.
    ///
    /// Legacy overflow keeps its newest-wins behavior, but may only evict an
    /// older legacy action. A correlated action has already reserved its slot
    /// and must survive until execution or an explicit failure report.
    pub fn queue_action(&mut self, action: AutomationAction) {
        if self.actions.len() >= MAX_QUEUED_ACTIONS {
            let Some(index) =
                self.actions.iter().position(|queued| queued.correlation_id.is_none())
            else {
                tracing::warn!(
                    ?action,
                    "automation queue full of correlated work; dropped RunAction"
                );
                return;
            };
            let dropped = self.actions.remove(index);
            tracing::warn!(?dropped, "automation queue full; dropped the oldest RunAction");
        }
        self.actions.push_back(QueuedAction { action, correlation_id: None });
    }

    /// Reserve one queue slot for a correlated action.
    ///
    /// Returns `false` without disturbing older work when all 16 slots are in
    /// use, so the reader can report a typed execution failure to the server.
    pub fn queue_correlated_action(
        &mut self,
        correlation_id: u64,
        action: AutomationAction,
    ) -> bool {
        if self.actions.len() >= MAX_QUEUED_ACTIONS {
            return false;
        }
        self.actions.push_back(QueuedAction { action, correlation_id: Some(correlation_id) });
        true
    }

    /// Take the next queued automation action, if any.
    pub fn take_action(&mut self) -> Option<QueuedAction> {
        self.actions.pop_front()
    }

    /// One actionable tailnet warning/error, or `None` for routine healthy
    /// state. Displacement has its own modal banner and is not duplicated here.
    #[must_use]
    pub fn status_line(&self) -> Option<String> {
        if let Some(reason) = self.link.severed {
            return Some(format!("Remote connection closed: {}", crate::lan::refusal_text(reason)));
        }
        let env = self.env.as_ref()?;
        if !env.tailscale_detected {
            return Some(String::from("Tailscale not detected"));
        }
        None
    }
}

#[cfg(test)]
mod tests;
