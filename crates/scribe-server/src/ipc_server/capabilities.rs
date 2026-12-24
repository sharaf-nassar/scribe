//! What one connection said in its `Hello` that it can decode or do.
//!
//! The answers are one bit each in a single word that lives on the
//! connection's output queue. Fan-out reads it from inside a std lock, where
//! nothing may await, and a window share reads the same word through its
//! participant's writer, so a capability has one home whoever asks.
//!
//! The image-renderer capability is not here: it is a feature set, narrowed by
//! the master switch before it is stored, and keeps its own word on the queue.

use super::ClientMessage;
use std::sync::atomic::{AtomicU16, Ordering};

/// One capability bit of `Hello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cap {
    /// The connection reads the binary output framing.
    BinaryOutput,
    /// It can decode structured Pi provider state.
    PiProvider,
    /// It can decode `AiState::WaitingForBackground`.
    AiBackgroundWait,
    /// It can decode `ServerMessage::LanApprovalDismiss`.
    LanApprovalDismiss,
    /// It gates OSC 52 clipboard access itself (spec 010 C7).
    ClipboardGating,
    /// It renders the CI run bar, so it is sent CI state after `Welcome`.
    CiRunBar,
    /// It can decode agent activity and prompt frames.
    AgentApi,
    /// It implements the spec-029 workspace transfer.
    WorkspaceTransfer,
    /// It implements a workspace move into an existing window.
    WorkspaceMove,
    /// It implements a cross-window tab transfer.
    TabTransfer,
    /// It can decode `ServerMessage::ResumeProgramChanged`. Cleared for a
    /// remote connection whatever it advertised: a resume command stays on
    /// this machine.
    ProgramResume,
}

impl Cap {
    const fn bit(self) -> u16 {
        match self {
            Self::BinaryOutput => 1 << 0,
            Self::PiProvider => 1 << 1,
            Self::AiBackgroundWait => 1 << 2,
            Self::LanApprovalDismiss => 1 << 3,
            Self::ClipboardGating => 1 << 4,
            Self::CiRunBar => 1 << 5,
            Self::AgentApi => 1 << 6,
            Self::WorkspaceTransfer => 1 << 7,
            Self::WorkspaceMove => 1 << 8,
            Self::TabTransfer => 1 << 9,
            Self::ProgramResume => 1 << 10,
        }
    }
}

/// The capabilities one connection advertised. Empty until its `Hello`, and
/// for a legacy connection that never sends one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ConnectionCaps(u16);

impl ConnectionCaps {
    pub(super) const fn has(self, cap: Cap) -> bool {
        self.0 & cap.bit() != 0
    }

    #[must_use]
    pub(super) const fn with(self, cap: Cap, on: bool) -> Self {
        if on { Self(self.0 | cap.bit()) } else { Self(self.0 & !cap.bit()) }
    }

    /// What of these the server serves a peer, given where it connects from.
    ///
    /// A resume command is this machine's to keep, so a remote connection is
    /// never sent one whatever its `Hello` says it can decode.
    #[must_use]
    pub(super) const fn served_to(self, is_remote: bool) -> Self {
        self.with(Cap::ProgramResume, self.has(Cap::ProgramResume) && !is_remote)
    }

    /// Read the capability bits of a `Hello`; any other frame advertises none.
    ///
    /// The pattern names every field, so a field added to `Hello` does not
    /// compile until it is either mapped to a [`Cap`] or ignored here.
    pub(super) fn from_hello(hello: &ClientMessage) -> Self {
        let ClientMessage::Hello {
            window_id: _,
            clipboard_gating,
            takeover: _,
            join_window: _,
            terminal_images: _,
            ci_run_bar,
            pi_provider,
            agent_api,
            workspace_transfer,
            workspace_move,
            tab_transfer,
            ai_background_wait,
            lan_approval_dismiss,
            program_resume,
            binary_output,
            protocol_generation: _,
        } = hello
        else {
            return Self::default();
        };
        Self::default()
            .with(Cap::BinaryOutput, *binary_output)
            .with(Cap::PiProvider, *pi_provider)
            .with(Cap::AiBackgroundWait, *ai_background_wait)
            .with(Cap::LanApprovalDismiss, *lan_approval_dismiss)
            .with(Cap::ClipboardGating, *clipboard_gating)
            .with(Cap::CiRunBar, *ci_run_bar)
            .with(Cap::AgentApi, *agent_api)
            .with(Cap::WorkspaceTransfer, *workspace_transfer)
            .with(Cap::WorkspaceMove, *workspace_move)
            .with(Cap::TabTransfer, *tab_transfer)
            .with(Cap::ProgramResume, *program_resume)
    }
}

/// A connection's [`ConnectionCaps`], readable without a lock.
#[derive(Default)]
pub(super) struct SharedCaps(AtomicU16);

impl SharedCaps {
    pub(super) fn load(&self) -> ConnectionCaps {
        ConnectionCaps(self.0.load(Ordering::Relaxed))
    }

    pub(super) fn store(&self, caps: ConnectionCaps) {
        self.0.store(caps.0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::{Cap, ClientMessage, ConnectionCaps, SharedCaps};
    use scribe_common::terminal_images::TerminalImageCapabilities;

    const ALL: [Cap; 11] = [
        Cap::BinaryOutput,
        Cap::PiProvider,
        Cap::AiBackgroundWait,
        Cap::LanApprovalDismiss,
        Cap::ClipboardGating,
        Cap::CiRunBar,
        Cap::AgentApi,
        Cap::WorkspaceTransfer,
        Cap::WorkspaceMove,
        Cap::TabTransfer,
        Cap::ProgramResume,
    ];

    /// A `Hello` advertising exactly `cap`.
    fn hello_with(cap: Option<Cap>) -> ClientMessage {
        let on = |wanted| cap == Some(wanted);
        ClientMessage::Hello {
            window_id: None,
            clipboard_gating: on(Cap::ClipboardGating),
            takeover: true,
            join_window: true,
            terminal_images: TerminalImageCapabilities::default(),
            ci_run_bar: on(Cap::CiRunBar),
            pi_provider: on(Cap::PiProvider),
            agent_api: on(Cap::AgentApi),
            workspace_transfer: on(Cap::WorkspaceTransfer),
            workspace_move: on(Cap::WorkspaceMove),
            tab_transfer: on(Cap::TabTransfer),
            ai_background_wait: on(Cap::AiBackgroundWait),
            lan_approval_dismiss: on(Cap::LanApprovalDismiss),
            program_resume: on(Cap::ProgramResume),
            binary_output: on(Cap::BinaryOutput),
            protocol_generation: None,
        }
    }

    #[test]
    fn each_hello_field_sets_its_own_bit_and_no_other() {
        assert_eq!(ConnectionCaps::from_hello(&hello_with(None)), ConnectionCaps::default());
        for advertised in ALL {
            let caps = ConnectionCaps::from_hello(&hello_with(Some(advertised)));
            for cap in ALL {
                assert_eq!(caps.has(cap), cap == advertised, "{advertised:?} set {cap:?}");
            }
        }
    }

    // @lat: [[test#Test Harness#Program Resume#Only capable clients are told]]
    #[test]
    fn a_remote_peer_is_never_served_the_program_resume_capability() {
        let mut everything = ConnectionCaps::default();
        for cap in ALL {
            everything = everything.with(cap, true);
        }
        assert_eq!(everything.served_to(false), everything);
        let remote = everything.served_to(true);
        for cap in ALL {
            assert_eq!(remote.has(cap), cap != Cap::ProgramResume, "{cap:?}");
        }
        assert_eq!(ConnectionCaps::default().served_to(true), ConnectionCaps::default());
    }

    #[test]
    fn a_frame_other_than_hello_advertises_nothing() {
        assert_eq!(
            ConnectionCaps::from_hello(&ClientMessage::ListWindows),
            ConnectionCaps::default()
        );
    }

    #[test]
    fn a_bit_can_be_cleared_and_the_shared_word_round_trips() {
        let caps = ConnectionCaps::default().with(Cap::AgentApi, true).with(Cap::TabTransfer, true);
        let shared = SharedCaps::default();
        assert_eq!(shared.load(), ConnectionCaps::default());
        shared.store(caps);
        assert_eq!(shared.load(), caps);

        let cleared = caps.with(Cap::AgentApi, false);
        assert!(!cleared.has(Cap::AgentApi));
        assert!(cleared.has(Cap::TabTransfer));
    }
}
