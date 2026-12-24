//! What the server does with each client frame, one decision per table.
//!
//! [`route`] names the dispatcher a frame goes to once its connection has a
//! window, [`guard`] what dispatch checks of the sender first, and
//! [`first_frame`] what a local connection that opens with the frame becomes.
//! Like [`remote_access`](super::remote_policy::remote_access), each is a match
//! over every [`ClientMessage`] variant with no wildcard arm: a new variant does
//! not compile until every table has given it a class, so none is routed,
//! authorized or admitted by omission.
//!
//! rustfmt keeps one variant per line, so each match grows by a line per
//! variant towards Clippy's 80-line function cap.

use super::{ClientMessage, SessionId};

/// The dispatcher that handles a frame read from an established connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Route {
    /// Sessions: create, type, resize, attach, search, close.
    Session,
    /// Workspaces, their session lists and their Beads boards.
    Workspace,
    /// Windows, CI runs, updates, automation actions and workspace transfers.
    Window,
    /// The answer to an OSC 52 clipboard prompt or bridge read.
    ClipboardAnswer,
    /// The owning user's decision on a LAN device waiting for approval.
    LanApproval,
    /// The connect picker's tailnet and LAN peer lists.
    LocalQuery,
    /// A tab mirror's viewport, wheel step or close.
    Mirror,
    /// Per-session mobile control: opt-in, reclaim, decision.
    SessionControl,
    /// Read only as a connection's first frame. Once the connection has a
    /// window the frame is logged and dropped.
    FirstFrameOnly,
}

/// Name the dispatcher for one frame read after `Hello`.
pub(super) fn route(msg: &ClientMessage) -> Route {
    match msg {
        ClientMessage::CreateSession { .. }
        | ClientMessage::KeyInput { .. }
        | ClientMessage::PasteInput { .. }
        | ClientMessage::CloseSession { .. }
        | ClientMessage::Resize { .. }
        | ClientMessage::AttachSessions { .. }
        | ClientMessage::ConfigReloaded
        | ClientMessage::FocusChanged { .. }
        | ClientMessage::SearchRequest { .. }
        | ClientMessage::SearchClosed { .. } => Route::Session,
        ClientMessage::Subscribe { .. }
        | ClientMessage::RequestSnapshot { .. }
        | ClientMessage::CreateWorkspace
        | ClientMessage::CloseWorkspace { .. }
        | ClientMessage::MoveSession { .. }
        | ClientMessage::ListSessions
        | ClientMessage::RequestBeadsBoard { .. }
        | ClientMessage::RequestBeadsIssueDetail { .. }
        | ClientMessage::RequestBeadsEpicGraph { .. }
        | ClientMessage::BeadsIssueWrite { .. }
        | ClientMessage::ReportWorkspaceTree { .. } => Route::Workspace,
        ClientMessage::CloseWindow { .. }
        | ClientMessage::QuitAll
        | ClientMessage::TriggerUpdate
        | ClientMessage::DismissUpdate
        | ClientMessage::DismissCiRun { .. }
        | ClientMessage::SetCiRunDetailsInterest { .. }
        | ClientMessage::CheckForUpdates
        | ClientMessage::ListReleases
        | ClientMessage::ListWindows
        | ClientMessage::DispatchAction { .. }
        | ClientMessage::ActionCompleted { .. }
        | ClientMessage::AgentPromptResponse { .. }
        | ClientMessage::EnvPreflight
        | ClientMessage::TransferWorkspace { .. }
        | ClientMessage::MoveWorkspace { .. }
        | ClientMessage::TransferTab { .. } => Route::Window,
        ClientMessage::ClipboardPromptResponse { .. }
        | ClientMessage::ClipboardBridgeReadReply { .. } => Route::ClipboardAnswer,
        ClientMessage::LanApprovalDecision { .. } => Route::LanApproval,
        ClientMessage::ListRemotePeers | ClientMessage::ListLanPeers => Route::LocalQuery,
        ClientMessage::MirrorViewport { .. }
        | ClientMessage::MirrorClose { .. }
        | ClientMessage::MirrorScroll { .. } => Route::Mirror,
        ClientMessage::SessionControlsReady
        | ClientMessage::ReclaimSession { .. }
        | ClientMessage::SessionControlDecision { .. } => Route::SessionControl,
        ClientMessage::Hello { .. }
        | ClientMessage::LanHello { .. }
        | ClientMessage::AgentRequest(_)
        | ClientMessage::HookEvent(_)
        | ClientMessage::GetRemoteEnv
        | ClientMessage::GetLanEnv
        | ClientMessage::GetLanDialIdentity
        | ClientMessage::ListTrustedDevices
        | ClientMessage::RevokeTrustedDevice { .. }
        | ClientMessage::ListTrustedNetworks
        | ClientMessage::AddCurrentNetworkTrusted
        | ClientMessage::RemoveTrustedNetwork { .. }
        | ClientMessage::MirrorStreamAttach { .. }
        | ClientMessage::MirrorFrame { .. } => Route::FirstFrameOnly,
    }
}

/// What dispatch checks of a frame's sender before the frame reaches its
/// handler. A connection keeps its window id and its attached sessions after
/// it loses the window, displaced by a takeover or welcomed to a window
/// another controller holds without being registered. Those alone would let
/// it go on acting on the window it lost, so every class but `Handler`
/// asks the window's share about the sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Guard {
    /// Nothing here. The handler authorizes the frame itself, or the frame
    /// changes nothing a displaced connection could misuse.
    Handler,
    /// A remote sender must still belong to its window: its controller, or
    /// any participant of a shared window. The handler then checks what the
    /// frame names against that window. A local sender is not checked.
    PeerMember,
    /// Window control only.
    WindowControl,
    /// A focus report: window control, and the connection queues it in order
    /// with its input. The handler drops each session the window no longer
    /// owns.
    Focus,
    /// Window control, and the window must still own the session the frame
    /// names. A workspace transfer ends the attachments of the window the
    /// sessions left as it re-homes them; the ownership check does not rely
    /// on that.
    Session(SessionId),
    /// Typed or pasted input: as `Session`, queued in order on the
    /// connection, and refused without an input generation from a client that
    /// negotiated session controls.
    Input { session_id: SessionId, generation: Option<u64> },
}

impl Guard {
    /// Whether the sender must still hold control of its window.
    pub(super) fn requires_window_control(self) -> bool {
        match self {
            Self::Handler | Self::PeerMember => false,
            Self::WindowControl | Self::Focus | Self::Session(_) | Self::Input { .. } => true,
        }
    }

    /// Whether a remote sender must still belong to its window.
    pub(super) fn requires_peer_membership(self) -> bool {
        match self {
            Self::PeerMember => true,
            Self::Handler
            | Self::WindowControl
            | Self::Focus
            | Self::Session(_)
            | Self::Input { .. } => false,
        }
    }

    /// Whether a connection writes the frame through its per-session input
    /// lane, so that it reaches the PTY in the order it was sent.
    pub(super) fn is_ordered_input(self) -> bool {
        match self {
            Self::Focus | Self::Input { .. } => true,
            Self::Handler | Self::PeerMember | Self::WindowControl | Self::Session(_) => false,
        }
    }
}

/// Classify one frame for the checks dispatch makes before routing it.
pub(super) fn guard(msg: &ClientMessage) -> Guard {
    match msg {
        ClientMessage::CreateSession { .. } | ClientMessage::CloseWindow { .. } => {
            Guard::WindowControl
        }
        ClientMessage::FocusChanged { .. } => Guard::Focus,
        ClientMessage::Resize { session_id, .. }
        | ClientMessage::CloseSession { session_id }
        | ClientMessage::SearchRequest { session_id, .. }
        | ClientMessage::SearchClosed { session_id } => Guard::Session(*session_id),
        ClientMessage::KeyInput { session_id, generation, .. }
        | ClientMessage::PasteInput { session_id, generation, .. } => {
            Guard::Input { session_id: *session_id, generation: *generation }
        }
        // The window's workspaces and layout, a tab mirror of one of its
        // sessions, and the answer to a clipboard prompt one of them raised.
        // Then what describes the window to whoever asks: its session list,
        // a subscription to its sessions' metadata, a session's screen, a
        // workspace's Beads board, and a new workspace for it. A desktop that
        // lost its window drops every reply to these unread, so it loses
        // nothing. `RequestSnapshot`'s own check is the connection's
        // attachment to the session, which such a peer still has until its
        // sinks are taken out, a step behind the change to the share.
        ClientMessage::CloseWorkspace { .. }
        | ClientMessage::MoveSession { .. }
        | ClientMessage::ReportWorkspaceTree { .. }
        | ClientMessage::MirrorViewport { .. }
        | ClientMessage::MirrorClose { .. }
        | ClientMessage::MirrorScroll { .. }
        | ClientMessage::ClipboardPromptResponse { .. }
        | ClientMessage::ClipboardBridgeReadReply { .. }
        | ClientMessage::ListSessions
        | ClientMessage::Subscribe { .. }
        | ClientMessage::RequestSnapshot { .. }
        | ClientMessage::RequestBeadsBoard { .. }
        | ClientMessage::CreateWorkspace => Guard::PeerMember,
        // `AttachSessions` denies per session, with a reply, in
        // `filter_attachable_sessions`.
        ClientMessage::AttachSessions { .. }
        | ClientMessage::ConfigReloaded
        | ClientMessage::SessionControlsReady
        | ClientMessage::ReclaimSession { .. }
        | ClientMessage::SessionControlDecision { .. }
        | ClientMessage::MirrorStreamAttach { .. }
        | ClientMessage::MirrorFrame { .. }
        | ClientMessage::RequestBeadsIssueDetail { .. }
        | ClientMessage::RequestBeadsEpicGraph { .. }
        | ClientMessage::BeadsIssueWrite { .. }
        | ClientMessage::Hello { .. }
        | ClientMessage::QuitAll
        | ClientMessage::TriggerUpdate
        | ClientMessage::DismissUpdate
        | ClientMessage::DismissCiRun { .. }
        | ClientMessage::SetCiRunDetailsInterest { .. }
        | ClientMessage::CheckForUpdates
        | ClientMessage::ListReleases
        | ClientMessage::ListWindows
        | ClientMessage::DispatchAction { .. }
        | ClientMessage::AgentRequest(_)
        | ClientMessage::AgentPromptResponse { .. }
        | ClientMessage::ActionCompleted { .. }
        | ClientMessage::HookEvent(_)
        | ClientMessage::EnvPreflight
        | ClientMessage::TransferWorkspace { .. }
        | ClientMessage::MoveWorkspace { .. }
        | ClientMessage::TransferTab { .. }
        | ClientMessage::ListRemotePeers
        | ClientMessage::GetRemoteEnv
        | ClientMessage::LanHello { .. }
        | ClientMessage::LanApprovalDecision { .. }
        | ClientMessage::ListLanPeers
        | ClientMessage::ListTrustedDevices
        | ClientMessage::RevokeTrustedDevice { .. }
        | ClientMessage::ListTrustedNetworks
        | ClientMessage::AddCurrentNetworkTrusted
        | ClientMessage::RemoveTrustedNetwork { .. }
        | ClientMessage::GetLanEnv
        | ClientMessage::GetLanDialIdentity => Guard::Handler,
    }
}

/// What a local connection becomes when this is the first frame it sends.
///
/// A remote connection may open only with `Hello`, or with `ListWindows` as a
/// read-only probe before it; `establish_client_window` closes it on anything
/// else without consulting this table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FirstFrame {
    /// A window claim.
    Hello,
    /// A Pi session's mirror stream: long-lived, but it registers no window.
    MirrorStream,
    /// A one-shot action that answers at most one frame, registers no window
    /// and closes, so it is charged to the transient pool.
    Transient,
    /// Acts on a registered window, so the connection is closed instead.
    NeedsWindow,
    /// A legacy claim without `Hello`: the server registers a window for the
    /// connection and then dispatches the frame to it.
    LegacyClaim,
}

/// Classify the first frame of a local connection.
pub(super) fn first_frame(msg: &ClientMessage) -> FirstFrame {
    match msg {
        ClientMessage::Hello { .. } => FirstFrame::Hello,
        ClientMessage::MirrorStreamAttach { .. } => FirstFrame::MirrorStream,
        ClientMessage::ListWindows
        | ClientMessage::DispatchAction { .. }
        | ClientMessage::AgentRequest(_)
        | ClientMessage::CheckForUpdates
        | ClientMessage::ListReleases
        | ClientMessage::TriggerUpdate
        | ClientMessage::HookEvent(_)
        | ClientMessage::ListRemotePeers
        | ClientMessage::GetRemoteEnv
        | ClientMessage::EnvPreflight
        | ClientMessage::ListLanPeers
        | ClientMessage::GetLanEnv
        | ClientMessage::GetLanDialIdentity
        | ClientMessage::ListTrustedNetworks
        | ClientMessage::AddCurrentNetworkTrusted
        | ClientMessage::RemoveTrustedNetwork { .. }
        | ClientMessage::ListTrustedDevices
        | ClientMessage::RevokeTrustedDevice { .. }
        // A reload request needs no window. As a claim it registered one for
        // a connection that has none, and closing that connection then looked
        // like the last terminal window going away.
        | ClientMessage::ConfigReloaded => FirstFrame::Transient,
        ClientMessage::SessionControlsReady
        | ClientMessage::ReclaimSession { .. }
        | ClientMessage::SessionControlDecision { .. }
        | ClientMessage::PasteInput { .. } => FirstFrame::NeedsWindow,
        ClientMessage::CreateSession { .. }
        | ClientMessage::KeyInput { .. }
        | ClientMessage::CloseSession { .. }
        | ClientMessage::Resize { .. }
        | ClientMessage::AttachSessions { .. }
        | ClientMessage::FocusChanged { .. }
        | ClientMessage::SearchRequest { .. }
        | ClientMessage::SearchClosed { .. }
        | ClientMessage::ClipboardPromptResponse { .. }
        | ClientMessage::ClipboardBridgeReadReply { .. }
        | ClientMessage::MirrorFrame { .. }
        | ClientMessage::MirrorViewport { .. }
        | ClientMessage::MirrorClose { .. }
        | ClientMessage::MirrorScroll { .. }
        | ClientMessage::Subscribe { .. }
        | ClientMessage::RequestSnapshot { .. }
        | ClientMessage::CreateWorkspace
        | ClientMessage::CloseWorkspace { .. }
        | ClientMessage::MoveSession { .. }
        | ClientMessage::ListSessions
        | ClientMessage::RequestBeadsBoard { .. }
        | ClientMessage::RequestBeadsIssueDetail { .. }
        | ClientMessage::RequestBeadsEpicGraph { .. }
        | ClientMessage::BeadsIssueWrite { .. }
        | ClientMessage::ReportWorkspaceTree { .. }
        | ClientMessage::CloseWindow { .. }
        | ClientMessage::QuitAll
        | ClientMessage::DismissUpdate
        | ClientMessage::DismissCiRun { .. }
        | ClientMessage::SetCiRunDetailsInterest { .. }
        | ClientMessage::AgentPromptResponse { .. }
        | ClientMessage::ActionCompleted { .. }
        | ClientMessage::TransferWorkspace { .. }
        | ClientMessage::MoveWorkspace { .. }
        | ClientMessage::TransferTab { .. }
        | ClientMessage::LanHello { .. }
        | ClientMessage::LanApprovalDecision { .. } => FirstFrame::LegacyClaim,
    }
}

#[cfg(test)]
mod tests {
    use super::super::remote_policy::tests::{samples, variant_name};
    use super::super::{
        input_lanes, is_transient_first_frame, needs_established_window, requires_window_control,
    };
    use super::{ClientMessage, FirstFrame, Guard, Route, first_frame, guard, route};
    use std::collections::{BTreeMap, BTreeSet};

    /// Every variant has a sample in `samples`, so a class's count is checked
    /// against this.
    const VARIANTS: usize = 62;

    /// The names of the sampled variants `keep` accepts.
    fn names_where(keep: impl Fn(&ClientMessage) -> bool) -> BTreeSet<String> {
        samples().iter().filter(|msg| keep(msg)).map(variant_name).collect()
    }

    fn named(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    /// The frames a connection displaced by a takeover can no longer send.
    const WINDOW_CONTROL: [&str; 9] = [
        "CloseSession",
        "CloseWindow",
        "CreateSession",
        "FocusChanged",
        "KeyInput",
        "PasteInput",
        "Resize",
        "SearchClosed",
        "SearchRequest",
    ];

    /// The frames that register no window when a local connection opens with
    /// them.
    const TRANSIENT: [&str; 19] = [
        "AddCurrentNetworkTrusted",
        "AgentRequest",
        "CheckForUpdates",
        "ConfigReloaded",
        "DispatchAction",
        "EnvPreflight",
        "GetLanDialIdentity",
        "GetLanEnv",
        "GetRemoteEnv",
        "HookEvent",
        "ListLanPeers",
        "ListReleases",
        "ListRemotePeers",
        "ListTrustedDevices",
        "ListTrustedNetworks",
        "ListWindows",
        "RemoveTrustedNetwork",
        "RevokeTrustedDevice",
        "TriggerUpdate",
    ];

    const NEEDS_WINDOW: [&str; 4] =
        ["PasteInput", "ReclaimSession", "SessionControlDecision", "SessionControlsReady"];

    /// The frames a local connection without `Hello` is given a window for.
    const LEGACY_CLAIM: [&str; 37] = [
        "ActionCompleted",
        "AgentPromptResponse",
        "AttachSessions",
        "BeadsIssueWrite",
        "ClipboardBridgeReadReply",
        "ClipboardPromptResponse",
        "CloseSession",
        "CloseWindow",
        "CloseWorkspace",
        "CreateSession",
        "CreateWorkspace",
        "DismissCiRun",
        "DismissUpdate",
        "FocusChanged",
        "KeyInput",
        "LanApprovalDecision",
        "LanHello",
        "ListSessions",
        "MirrorClose",
        "MirrorFrame",
        "MirrorScroll",
        "MirrorViewport",
        "MoveSession",
        "MoveWorkspace",
        "QuitAll",
        "ReportWorkspaceTree",
        "RequestBeadsBoard",
        "RequestBeadsEpicGraph",
        "RequestBeadsIssueDetail",
        "RequestSnapshot",
        "Resize",
        "SearchClosed",
        "SearchRequest",
        "SetCiRunDetailsInterest",
        "Subscribe",
        "TransferTab",
        "TransferWorkspace",
    ];

    /// The frames dispatch checks nothing of: their handlers authorize them.
    const HANDLER: [&str; 40] = [
        "ActionCompleted",
        "AddCurrentNetworkTrusted",
        "AgentPromptResponse",
        "AgentRequest",
        "AttachSessions",
        "BeadsIssueWrite",
        "CheckForUpdates",
        "ConfigReloaded",
        "DismissCiRun",
        "DismissUpdate",
        "DispatchAction",
        "EnvPreflight",
        "GetLanDialIdentity",
        "GetLanEnv",
        "GetRemoteEnv",
        "Hello",
        "HookEvent",
        "LanApprovalDecision",
        "LanHello",
        "ListLanPeers",
        "ListReleases",
        "ListRemotePeers",
        "ListTrustedDevices",
        "ListTrustedNetworks",
        "ListWindows",
        "MirrorFrame",
        "MirrorStreamAttach",
        "MoveWorkspace",
        "QuitAll",
        "ReclaimSession",
        "RemoveTrustedNetwork",
        "RequestBeadsEpicGraph",
        "RequestBeadsIssueDetail",
        "RevokeTrustedDevice",
        "SessionControlDecision",
        "SessionControlsReady",
        "SetCiRunDetailsInterest",
        "TransferTab",
        "TransferWorkspace",
        "TriggerUpdate",
    ];

    /// The frames a peer may send only while it still belongs to its window.
    const PEER_MEMBER: [&str; 13] = [
        "ClipboardBridgeReadReply",
        "ClipboardPromptResponse",
        "CloseWorkspace",
        "CreateWorkspace",
        "ListSessions",
        "MirrorClose",
        "MirrorScroll",
        "MirrorViewport",
        "MoveSession",
        "ReportWorkspaceTree",
        "RequestBeadsBoard",
        "RequestSnapshot",
        "Subscribe",
    ];

    /// The predicates the connection code asks, over every variant. They kept
    /// these answers when they became readers of the tables below.
    #[test]
    fn the_connection_predicates_answer_every_variant_as_pinned() {
        assert_eq!(names_where(requires_window_control), named(&WINDOW_CONTROL));
        assert_eq!(names_where(is_transient_first_frame), named(&TRANSIENT));
        assert_eq!(names_where(needs_established_window), named(&NEEDS_WINDOW));
        assert_eq!(
            names_where(input_lanes::is_input),
            named(&["FocusChanged", "KeyInput", "PasteInput"])
        );
        assert_eq!(samples().len(), VARIANTS);
    }

    const ROUTES: [(Route, &[&str]); 9] = [
        (
            Route::Session,
            &[
                "AttachSessions",
                "CloseSession",
                "ConfigReloaded",
                "CreateSession",
                "FocusChanged",
                "KeyInput",
                "PasteInput",
                "Resize",
                "SearchClosed",
                "SearchRequest",
            ],
        ),
        (
            Route::Workspace,
            &[
                "BeadsIssueWrite",
                "CloseWorkspace",
                "CreateWorkspace",
                "ListSessions",
                "MoveSession",
                "ReportWorkspaceTree",
                "RequestBeadsBoard",
                "RequestBeadsEpicGraph",
                "RequestBeadsIssueDetail",
                "RequestSnapshot",
                "Subscribe",
            ],
        ),
        (
            Route::Window,
            &[
                "ActionCompleted",
                "AgentPromptResponse",
                "CheckForUpdates",
                "CloseWindow",
                "DismissCiRun",
                "DismissUpdate",
                "DispatchAction",
                "EnvPreflight",
                "ListReleases",
                "ListWindows",
                "MoveWorkspace",
                "QuitAll",
                "SetCiRunDetailsInterest",
                "TransferTab",
                "TransferWorkspace",
                "TriggerUpdate",
            ],
        ),
        (Route::ClipboardAnswer, &["ClipboardBridgeReadReply", "ClipboardPromptResponse"]),
        (Route::LanApproval, &["LanApprovalDecision"]),
        (Route::LocalQuery, &["ListLanPeers", "ListRemotePeers"]),
        (Route::Mirror, &["MirrorClose", "MirrorScroll", "MirrorViewport"]),
        (
            Route::SessionControl,
            &["ReclaimSession", "SessionControlDecision", "SessionControlsReady"],
        ),
        (
            Route::FirstFrameOnly,
            &[
                "AddCurrentNetworkTrusted",
                "AgentRequest",
                "GetLanDialIdentity",
                "GetLanEnv",
                "GetRemoteEnv",
                "Hello",
                "HookEvent",
                "LanHello",
                "ListTrustedDevices",
                "ListTrustedNetworks",
                "MirrorFrame",
                "MirrorStreamAttach",
                "RemoveTrustedNetwork",
                "RevokeTrustedDevice",
            ],
        ),
    ];

    #[test]
    fn route_names_the_dispatcher_of_every_variant_as_pinned() {
        let mut actual: BTreeMap<Route, BTreeSet<String>> = BTreeMap::new();
        for msg in &samples() {
            actual.entry(route(msg)).or_default().insert(variant_name(msg));
        }
        let expected: BTreeMap<Route, BTreeSet<String>> =
            ROUTES.iter().map(|&(route, names)| (route, named(names))).collect();

        assert_eq!(actual, expected);
        let routed: usize = ROUTES.iter().map(|(_, names)| names.len()).sum();
        assert_eq!(routed, VARIANTS);
    }

    #[test]
    fn guard_classifies_every_variant_as_pinned() {
        let class = |wanted: fn(Guard) -> bool| names_where(|msg| wanted(guard(msg)));

        assert_eq!(
            class(|guard| guard == Guard::WindowControl),
            named(&["CloseWindow", "CreateSession"])
        );
        assert_eq!(class(|guard| guard == Guard::Focus), named(&["FocusChanged"]));
        assert_eq!(
            class(|guard| matches!(guard, Guard::Session(_))),
            named(&["CloseSession", "Resize", "SearchClosed", "SearchRequest"])
        );
        assert_eq!(
            class(|guard| matches!(guard, Guard::Input { .. })),
            named(&["KeyInput", "PasteInput"])
        );
        assert_eq!(class(|guard| guard == Guard::PeerMember), named(&PEER_MEMBER));
        assert_eq!(class(Guard::requires_peer_membership), named(&PEER_MEMBER));
        assert_eq!(class(|guard| guard == Guard::Handler), named(&HANDLER));
        assert_eq!(HANDLER.len() + PEER_MEMBER.len() + WINDOW_CONTROL.len(), VARIANTS);
    }

    #[test]
    fn guard_carries_the_session_and_generation_the_frame_names() {
        let session_id = super::SessionId::new();
        let key = ClientMessage::KeyInput {
            session_id,
            data: Vec::new(),
            generation: Some(7),
            dismisses_attention: false,
        };
        let paste = ClientMessage::PasteInput { session_id, text: String::new(), generation: None };

        assert_eq!(guard(&key), Guard::Input { session_id, generation: Some(7) });
        assert_eq!(guard(&paste), Guard::Input { session_id, generation: None });
        assert_eq!(guard(&ClientMessage::CloseSession { session_id }), Guard::Session(session_id));
    }

    #[test]
    fn first_frame_classifies_every_variant_as_pinned() {
        let class = |wanted: FirstFrame| names_where(|msg| first_frame(msg) == wanted);

        assert_eq!(class(FirstFrame::Hello), named(&["Hello"]));
        assert_eq!(class(FirstFrame::MirrorStream), named(&["MirrorStreamAttach"]));
        assert_eq!(class(FirstFrame::Transient), named(&TRANSIENT));
        assert_eq!(class(FirstFrame::NeedsWindow), named(&NEEDS_WINDOW));
        assert_eq!(class(FirstFrame::LegacyClaim), named(&LEGACY_CLAIM));
        assert_eq!(2 + TRANSIENT.len() + NEEDS_WINDOW.len() + LEGACY_CLAIM.len(), VARIANTS);
    }
}
