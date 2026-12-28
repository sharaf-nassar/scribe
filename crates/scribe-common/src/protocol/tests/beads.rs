//! Beads board, detail, write and epic-graph frames, and their capability bits.

use super::*;

#[derive(Serialize)]
#[serde(tag = "type")]
enum WelcomeWithoutBeadsDetail {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum WelcomeWithoutBeadsWrite {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum WelcomeWithoutBeadsFlow {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        pi_provider: bool,
    },
}

// @lat: [[protocol#Server Messages#Connection#Beads detail capability defaults safely]]
#[test]
fn welcome_without_beads_detail_capability_defaults_to_false() {
    let bytes = rmp_serde::to_vec_named(&WelcomeWithoutBeadsDetail::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
    })
    .expect("serialize old Welcome");

    let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize old Welcome");
    assert!(matches!(decoded, ServerMessage::Welcome { beads_detail: false, .. }));
}

// @lat: [[client#Client#Beads Board CLI Data Source]]
#[test]
fn beads_board_messages_round_trip_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let request = ClientMessage::RequestBeadsBoard {
        workspace_id,
        protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
    };
    let bytes = rmp_serde::to_vec_named(&request).expect("serialize board request");
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize board request");
    assert!(matches!(
        decoded,
        ClientMessage::RequestBeadsBoard {
            workspace_id: decoded_id,
            protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
        } if decoded_id == workspace_id
    ));

    let item = BeadsBoardItem {
        id: "scribe-1bf.2".into(),
        title: "Add board cache".into(),
        priority: 2,
        blocker_ids: vec!["scribe-blocker".into()],
        parent_epic_name: Some("Workspace board".into()),
        parent_epic_id: Some("scribe-1bf".into()),
        updated_at: "2026-08-19T09:00:00Z".into(),
    };
    let response = ServerMessage::BeadsBoard {
        workspace_id,
        protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
        state: BeadsBoardState::Ready {
            snapshot: BeadsBoardSnapshot {
                refreshed_at_epoch_ms: 42,
                blocked: vec![item.clone()],
                ..BeadsBoardSnapshot::default()
            },
            stale: true,
            refresh_error: Some("refresh timed out".into()),
        },
    };
    let response_bytes = rmp_serde::to_vec_named(&response).expect("serialize board response");
    let decoded_response: ServerMessage =
        rmp_serde::from_slice(&response_bytes).expect("deserialize board response");
    assert!(matches!(
        decoded_response,
        ServerMessage::BeadsBoard {
            workspace_id: decoded_id,
            protocol_version: BEADS_BOARD_PROTOCOL_VERSION,
            state: BeadsBoardState::Ready {
                snapshot: BeadsBoardSnapshot { blocked, .. },
                stale: true,
                refresh_error: Some(_),
            },
        } if decoded_id == workspace_id && blocked == vec![item]
    ));
}

fn sample_beads_issue_detail() -> BeadsIssueDetail {
    BeadsIssueDetail {
        id: "scribe-5wh1.2".into(),
        title: "Add issue detail protocol".into(),
        description: "Carry the complete issue.".into(),
        acceptance_criteria: "Named MessagePack round trips.".into(),
        notes: "Read-only slice.".into(),
        design: "Server derives the queue.".into(),
        spec_id: Some("024-beads-card-detail".into()),
        status: "open".into(),
        priority: 1,
        issue_type: "task".into(),
        labels: vec!["protocol".into(), "beads".into()],
        parent_epic_name: Some("Beads card detail".into()),
        assignee: Some("mamba".into()),
        owner: Some("maintainer".into()),
        created_at: "2026-08-14T18:00:00Z".into(),
        updated_at: "2026-08-15T04:00:00Z".into(),
        closed_at: None,
        close_reason: None,
        defer_until: Some("2026-08-16T00:00:00Z".into()),
        due_at: Some("2026-08-20T00:00:00Z".into()),
        estimated_minutes: Some(90),
        external_ref: Some("GH-24".into()),
        blockers: vec![BeadsIssueLink {
            id: "scribe-blocker".into(),
            title: "Select the read contract".into(),
        }],
        dependents: vec![BeadsIssueLink {
            id: "scribe-dependent".into(),
            title: "Render the detail panel".into(),
        }],
        comments: vec![BeadsIssueComment {
            author: "maintainer".into(),
            created_at: "2026-08-15T04:01:00Z".into(),
            body: "Ship the read slice first.".into(),
        }],
        hidden_comment_count: 7,
        queue: BeadsIssueQueue::Blocked,
        queue_basis: BeadsIssueQueueBasis::OpenBlockers,
    }
}

// @lat: [[protocol#Client Messages#Beads issue detail#Named MessagePack round trip]]
#[test]
fn beads_issue_detail_messages_round_trip_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let request =
        ClientMessage::RequestBeadsIssueDetail { workspace_id, issue_id: "scribe-5wh1.2".into() };
    let request_bytes = rmp_serde::to_vec_named(&request).expect("serialize issue detail request");
    let decoded_request: ClientMessage =
        rmp_serde::from_slice(&request_bytes).expect("deserialize issue detail request");
    assert!(matches!(
        decoded_request,
        ClientMessage::RequestBeadsIssueDetail { workspace_id: decoded_id, issue_id }
            if decoded_id == workspace_id && issue_id == "scribe-5wh1.2"
    ));

    let detail = sample_beads_issue_detail();
    let response = ServerMessage::BeadsIssueDetail {
        workspace_id,
        issue_id: detail.id.clone(),
        detail: Some(Box::new(detail.clone())),
    };
    let response_bytes =
        rmp_serde::to_vec_named(&response).expect("serialize issue detail response");
    let decoded_response: ServerMessage =
        rmp_serde::from_slice(&response_bytes).expect("deserialize issue detail response");
    assert!(matches!(
        decoded_response,
        ServerMessage::BeadsIssueDetail {
            workspace_id: decoded_id,
            issue_id,
            detail: Some(decoded),
        } if decoded_id == workspace_id
            && issue_id == "scribe-5wh1.2"
            && *decoded == detail
    ));

    let not_found = ServerMessage::BeadsIssueDetail {
        workspace_id,
        issue_id: "scribe-vanished".into(),
        detail: None,
    };
    let not_found_bytes =
        rmp_serde::to_vec_named(&not_found).expect("serialize missing issue detail");
    let decoded_not_found: ServerMessage =
        rmp_serde::from_slice(&not_found_bytes).expect("deserialize missing issue detail");
    assert!(matches!(
        decoded_not_found,
        ServerMessage::BeadsIssueDetail {
            workspace_id: decoded_id,
            issue_id,
            detail: None,
        } if decoded_id == workspace_id && issue_id == "scribe-vanished"
    ));
}

// @lat: [[protocol#Client Messages#Beads issue writes#Named MessagePack round trip]]
#[test]
fn beads_issue_write_messages_round_trip_every_verb() {
    let workspace_id = WorkspaceId::new();
    let guard_sets = [
        BeadsIssueWriteGuards { if_status: Some("open".into()), if_assignee: Some("mamba".into()) },
        BeadsIssueWriteGuards::default(),
    ];
    let verbs = vec![
        BeadsIssueWrite::SetTitle { title: "Protocol writes".into() },
        BeadsIssueWrite::SetDescription { description: "Typed client intent.".into() },
        BeadsIssueWrite::SetAcceptance { acceptance: "Every verb round-trips.".into() },
        BeadsIssueWrite::SetNotes { notes: "No server execution yet.".into() },
        BeadsIssueWrite::SetDesign { design: "Server composes argv.".into() },
        BeadsIssueWrite::SetSpecId { spec_id: Some("024-beads-card-detail".into()) },
        BeadsIssueWrite::SetPriority { priority: 1 },
        BeadsIssueWrite::SetType { issue_type: "task".into() },
        BeadsIssueWrite::SetLabels { labels: vec!["protocol".into(), "beads".into()] },
        BeadsIssueWrite::SetStatus { status: "open".into(), clear_defer: true },
        BeadsIssueWrite::Claim,
        BeadsIssueWrite::CloseIssue,
        BeadsIssueWrite::UndoClose,
        BeadsIssueWrite::AddComment { body: "Ship the protocol first.".into() },
    ];

    for expected in verbs {
        for guards in &guard_sets {
            let message = ClientMessage::BeadsIssueWrite {
                workspace_id,
                issue_id: "scribe-5wh1.11".into(),
                expected_project_root: guards.if_status.as_ref().map(|_| "/work/scribe".into()),
                verb: expected.clone(),
                guards: guards.clone(),
            };
            let bytes = rmp_serde::to_vec_named(&message).expect("serialize issue write");
            let decoded: ClientMessage =
                rmp_serde::from_slice(&bytes).expect("deserialize issue write");
            assert!(matches!(
                decoded,
                ClientMessage::BeadsIssueWrite {
                    workspace_id: decoded_id,
                    issue_id,
                    verb,
                    guards: decoded_guards,
                    expected_project_root,
                } if decoded_id == workspace_id
                    && expected_project_root == guards.if_status.as_ref().map(|_| "/work/scribe".into())
                    && issue_id == "scribe-5wh1.11"
                    && verb == expected
                    && decoded_guards == *guards
            ));
        }
    }
}

// @lat: [[protocol#Client Messages#Beads issue writes#Named MessagePack round trip]]
#[test]
fn beads_issue_write_result_is_compatible_with_rootless_named_replies() {
    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type")]
    enum LegacyReply {
        BeadsIssueWriteResult {
            workspace_id: WorkspaceId,
            issue_id: String,
            result: BeadsIssueWriteResult,
        },
    }
    let workspace_id = WorkspaceId::new();
    let results = [
        BeadsIssueWriteResult::Applied { generation: 42 },
        BeadsIssueWriteResult::PreconditionFailed,
        BeadsIssueWriteResult::Failed { reason: "bd exited 1".into(), timed_out: false },
        BeadsIssueWriteResult::Failed {
            reason: "bd issue write timed out".into(),
            timed_out: true,
        },
    ];
    for expected in results {
        let root = Some(PathBuf::from("/work/scribe"));
        let message = ServerMessage::BeadsIssueWriteResult {
            workspace_id,
            issue_id: "scribe-5wh1.11".into(),
            result: expected.clone(),
            project_root: root.clone(),
        };
        let bytes = rmp_serde::to_vec_named(&message).expect("serialize issue write result");
        let decoded: ServerMessage =
            rmp_serde::from_slice(&bytes).expect("deserialize issue write result");
        assert!(matches!(
            decoded,
            ServerMessage::BeadsIssueWriteResult {
                workspace_id: decoded_id,
                issue_id,
                result,
                project_root,
            } if decoded_id == workspace_id
                && project_root == root
                && issue_id == "scribe-5wh1.11"
                && result == expected
        ));
        let legacy: LegacyReply = rmp_serde::from_slice(&bytes).expect("legacy decoder");
        let legacy_bytes = rmp_serde::to_vec_named(&legacy).expect("legacy encoder");
        assert!(matches!(
            rmp_serde::from_slice::<ServerMessage>(&legacy_bytes).expect("legacy reply"),
            ServerMessage::BeadsIssueWriteResult { project_root: None, result, .. }
                if result == expected
        ));
    }
}

// @lat: [[protocol#Client Messages#Beads issue writes#Typed write timeout]]
#[test]
fn beads_write_timeout_flag_is_additive_in_both_directions() {
    /// The result as a peer built before `timed_out` existed defines it.
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum LegacyResult {
        Applied { generation: u64 },
        PreconditionFailed,
        Failed { reason: String },
    }
    let reason = "bd issue write timed out";

    // Older server to current client: no field means not typed as a timeout.
    let legacy_bytes = rmp_serde::to_vec_named(&LegacyResult::Failed { reason: reason.into() })
        .expect("serialize legacy failure");
    assert_eq!(
        rmp_serde::from_slice::<BeadsIssueWriteResult>(&legacy_bytes).expect("legacy failure"),
        BeadsIssueWriteResult::Failed { reason: reason.into(), timed_out: false }
    );

    // Current server to older client: the flag is an extra map key the
    // older decoder skips, and the reason it matches on is untouched.
    let timed_out = BeadsIssueWriteResult::Failed { reason: reason.into(), timed_out: true };
    let typed_bytes = rmp_serde::to_vec_named(&timed_out).expect("serialize typed timeout");
    assert_eq!(
        rmp_serde::from_slice::<LegacyResult>(&typed_bytes).expect("older decoder"),
        LegacyResult::Failed { reason: reason.into() }
    );
    assert_eq!(
        rmp_serde::from_slice::<BeadsIssueWriteResult>(&typed_bytes).expect("typed timeout"),
        timed_out
    );

    // Every other result is byte-for-byte what an older server sends.
    for (current, legacy) in [
        (
            BeadsIssueWriteResult::Failed { reason: "bd exited 1".into(), timed_out: false },
            LegacyResult::Failed { reason: "bd exited 1".into() },
        ),
        (BeadsIssueWriteResult::PreconditionFailed, LegacyResult::PreconditionFailed),
        (BeadsIssueWriteResult::Applied { generation: 7 }, LegacyResult::Applied { generation: 7 }),
    ] {
        assert_eq!(
            rmp_serde::to_vec_named(&current).expect("serialize current result"),
            rmp_serde::to_vec_named(&legacy).expect("serialize legacy result")
        );
    }
}

// @lat: [[protocol#Server Messages#Connection#Beads write capability defaults safely]]
#[test]
fn beads_write_capability_is_independent_from_detail() {
    let detail_bytes = rmp_serde::to_vec_named(&WelcomeWithoutBeadsWrite::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
    })
    .expect("serialize detail-only Welcome");
    let decoded_detail: ServerMessage =
        rmp_serde::from_slice(&detail_bytes).expect("deserialize detail-only Welcome");
    assert!(matches!(
        decoded_detail,
        ServerMessage::Welcome { beads_detail: true, beads_write: false, .. }
    ));

    let mut message = ServerMessage::bare_welcome(WindowId::new());
    if let ServerMessage::Welcome { beads_write, .. } = &mut message {
        *beads_write = true;
    }
    let write_bytes = rmp_serde::to_vec_named(&message).expect("serialize write-only Welcome");
    let decoded_write: ServerMessage =
        rmp_serde::from_slice(&write_bytes).expect("deserialize write-only Welcome");
    assert!(matches!(
        decoded_write,
        ServerMessage::Welcome { beads_detail: false, beads_write: true, .. }
    ));
}

// @lat: [[protocol#Server Messages#Connection#Beads flow capability defaults safely]]
#[test]
fn beads_flow_capability_is_independent_from_detail_and_write() {
    let legacy_bytes = rmp_serde::to_vec_named(&WelcomeWithoutBeadsFlow::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        pi_provider: true,
    })
    .expect("serialize pre-flow Welcome");
    let decoded_legacy: ServerMessage =
        rmp_serde::from_slice(&legacy_bytes).expect("deserialize pre-flow Welcome");
    assert!(matches!(
        decoded_legacy,
        ServerMessage::Welcome { beads_detail: true, beads_write: true, beads_flow: false, .. }
    ));

    // Every combination is representable: flow is not implied by, and does
    // not imply, either older capability.
    for (detail, write, flow) in
        [(false, false, true), (true, false, true), (false, true, false), (true, true, true)]
    {
        let mut message = ServerMessage::bare_welcome(WindowId::new());
        if let ServerMessage::Welcome { beads_detail, beads_write, beads_flow, .. } = &mut message {
            (*beads_detail, *beads_write, *beads_flow) = (detail, write, flow);
        }
        let bytes = rmp_serde::to_vec_named(&message).expect("serialize Welcome");
        let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize Welcome");
        let ServerMessage::Welcome {
            beads_detail: got_detail,
            beads_write: got_write,
            beads_flow: got_flow,
            ..
        } = decoded
        else {
            panic!("expected Welcome");
        };
        assert_eq!((got_detail, got_write, got_flow), (detail, write, flow));
    }
}

// @lat: [[protocol#Client Messages#Beads epic graph#Parent epic id defaults safely]]
#[test]
fn board_item_without_parent_epic_id_defaults_to_none() {
    #[derive(Serialize)]
    struct BoardItemWithoutParentEpicId {
        id: String,
        title: String,
        priority: u8,
        blocker_ids: Vec<String>,
        parent_epic_name: Option<String>,
    }

    let bytes = rmp_serde::to_vec_named(&BoardItemWithoutParentEpicId {
        id: "scribe-1bf.2".into(),
        title: "Add board cache".into(),
        priority: 2,
        blocker_ids: Vec::new(),
        parent_epic_name: Some("Workspace board".into()),
    })
    .expect("serialize pre-flow board item");

    let decoded: BeadsBoardItem =
        rmp_serde::from_slice(&bytes).expect("deserialize pre-flow board item");
    assert_eq!(decoded.parent_epic_id, None);
    assert_eq!(decoded.parent_epic_name.as_deref(), Some("Workspace board"));
}

// @lat: [[protocol#Client Messages#Beads epic graph#Board item age defaults safely]]
#[test]
fn board_item_without_updated_at_defaults_to_empty() {
    #[derive(Serialize)]
    struct BoardItemWithoutUpdatedAt {
        id: String,
        title: String,
        priority: u8,
        blocker_ids: Vec<String>,
        parent_epic_name: Option<String>,
        parent_epic_id: Option<String>,
    }

    let bytes = rmp_serde::to_vec_named(&BoardItemWithoutUpdatedAt {
        id: "scribe-1bf.2".into(),
        title: "Add board cache".into(),
        priority: 2,
        blocker_ids: Vec::new(),
        parent_epic_name: Some("Workspace board".into()),
        parent_epic_id: Some("scribe-1bf".into()),
    })
    .expect("serialize pre-age board item");

    let decoded: BeadsBoardItem =
        rmp_serde::from_slice(&bytes).expect("deserialize pre-age board item");
    assert_eq!(decoded.updated_at, "");
    assert_eq!(decoded.parent_epic_id.as_deref(), Some("scribe-1bf"));
}

fn sample_beads_epic_graph() -> BeadsEpicGraph {
    BeadsEpicGraph {
        epic_id: "scribe-lpi2".into(),
        epic_title: "beads-flow-view".into(),
        closed: 1,
        total: 3,
        nodes: vec![
            BeadsGraphNode {
                id: "scribe-lpi2.1".into(),
                title: "Add Flow protocol types".into(),
                priority: 1,
                status: "closed".into(),
                queue: BeadsIssueQueue::Done,
                assignee: Some("mamba".into()),
                updated_at: "2026-08-18T08:00:00Z".into(),
            },
            BeadsGraphNode {
                id: "scribe-lpi2.3".into(),
                title: "Build the Flow layout engine".into(),
                priority: 1,
                status: "in_progress".into(),
                queue: BeadsIssueQueue::InProgress,
                assignee: None,
                updated_at: "2026-08-18T09:00:00Z".into(),
            },
            BeadsGraphNode {
                id: "scribe-lpi2.9".into(),
                title: "Render the Flow view".into(),
                priority: 1,
                status: "open".into(),
                queue: BeadsIssueQueue::Blocked,
                assignee: None,
                updated_at: "2026-08-18T09:30:00Z".into(),
            },
        ],
        edges: vec![
            // A satisfied edge: the blocker is closed and `bd blocked` would
            // not report it, but the graph still shows what was waited on.
            BeadsGraphEdge { from: "scribe-lpi2.1".into(), to: "scribe-lpi2.3".into() },
            BeadsGraphEdge { from: "scribe-lpi2.3".into(), to: "scribe-lpi2.9".into() },
        ],
    }
}

// @lat: [[protocol#Client Messages#Beads epic graph#Named MessagePack round trip]]
#[test]
fn beads_epic_graph_messages_round_trip_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let request =
        ClientMessage::RequestBeadsEpicGraph { workspace_id, epic_id: "scribe-lpi2".into() };
    let request_bytes = rmp_serde::to_vec_named(&request).expect("serialize graph request");
    let decoded_request: ClientMessage =
        rmp_serde::from_slice(&request_bytes).expect("deserialize graph request");
    assert!(matches!(
        decoded_request,
        ClientMessage::RequestBeadsEpicGraph { workspace_id: decoded_id, epic_id }
            if decoded_id == workspace_id && epic_id == "scribe-lpi2"
    ));

    let graph = sample_beads_epic_graph();
    let outcomes = [
        BeadsEpicGraphOutcome::Graph(Box::new(graph.clone())),
        BeadsEpicGraphOutcome::NoGraph { reason: BeadsEpicGraphRefusal::NoEpic },
        BeadsEpicGraphOutcome::NoGraph { reason: BeadsEpicGraphRefusal::Cycle },
        BeadsEpicGraphOutcome::NoGraph { reason: BeadsEpicGraphRefusal::Disconnected },
        BeadsEpicGraphOutcome::NoGraph { reason: BeadsEpicGraphRefusal::ExternalBlocker },
        BeadsEpicGraphOutcome::NoGraph { reason: BeadsEpicGraphRefusal::TooLarge },
        BeadsEpicGraphOutcome::Unavailable { message: "bd not on PATH".into() },
    ];

    for expected in outcomes {
        let message = ServerMessage::BeadsEpicGraph {
            workspace_id,
            epic_id: "scribe-lpi2".into(),
            outcome: expected.clone(),
        };
        let bytes = rmp_serde::to_vec_named(&message).expect("serialize graph outcome");
        let decoded: ServerMessage =
            rmp_serde::from_slice(&bytes).expect("deserialize graph outcome");
        assert!(matches!(
            decoded,
            ServerMessage::BeadsEpicGraph {
                workspace_id: decoded_id,
                epic_id,
                outcome,
            } if decoded_id == workspace_id
                && epic_id == "scribe-lpi2"
                && outcome == expected
        ));
    }

    // The graph arm survives field-for-field, including the satisfied edge
    // and the absent assignee that the live halo depends on.
    let message = ServerMessage::BeadsEpicGraph {
        workspace_id,
        epic_id: graph.epic_id.clone(),
        outcome: BeadsEpicGraphOutcome::Graph(Box::new(graph.clone())),
    };
    let bytes = rmp_serde::to_vec_named(&message).expect("serialize graph");
    let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize graph");
    let ServerMessage::BeadsEpicGraph {
        outcome: BeadsEpicGraphOutcome::Graph(decoded_graph), ..
    } = decoded
    else {
        panic!("expected a graph outcome");
    };
    assert_eq!(*decoded_graph, graph);
}

// @lat: [[protocol#Server Messages#Focused Beads issue#Named MessagePack round trip]]
#[test]
fn issue_focused_round_trips_set_and_clear() {
    let session_id = SessionId::new();
    for issue_id in [Some(String::from("scribe-lpi2.8")), None] {
        let message = ServerMessage::IssueFocused { session_id, issue_id: issue_id.clone() };
        let bytes = rmp_serde::to_vec_named(&message).expect("serialize focused issue");
        let decoded: ServerMessage =
            rmp_serde::from_slice(&bytes).expect("deserialize focused issue");
        assert!(matches!(
            decoded,
            ServerMessage::IssueFocused { session_id: decoded_id, issue_id: decoded_issue }
                if decoded_id == session_id && decoded_issue == issue_id
        ));
    }
}
