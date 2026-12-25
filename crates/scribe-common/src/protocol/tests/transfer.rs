//! Workspace transfer, workspace move and tab transfer frames.

use super::*;

// @lat: [[protocol#Client Messages#Workspace transfer]]
#[test]
fn transfer_tab_message_round_trips_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let tab_session_id = SessionId::new();
    let target_window_id = WindowId::new();
    let request = ClientMessage::TransferTab {
        transfer_id: 77,
        workspace_id,
        tab_session_id,
        target_window_id,
    };
    let request_bytes = rmp_serde::to_vec_named(&request).expect("serialize transfer-tab");
    let decoded_request: ClientMessage =
        rmp_serde::from_slice(&request_bytes).expect("deserialize transfer-tab");
    assert!(matches!(
        decoded_request,
        ClientMessage::TransferTab {
            transfer_id: 77,
            workspace_id: decoded_workspace_id,
            tab_session_id: decoded_tab_session_id,
            target_window_id: decoded_target_window_id,
        } if decoded_workspace_id == workspace_id
            && decoded_tab_session_id == tab_session_id
            && decoded_target_window_id == target_window_id
    ));
}

// @lat: [[protocol#Server Messages#Workspace transfer]]
#[test]
fn workspace_transfer_messages_round_trip_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let target_window_id = WindowId::new();
    let request =
        ClientMessage::TransferWorkspace { transfer_id: 42, workspace_id, target_window_id };
    let request_bytes = rmp_serde::to_vec_named(&request).expect("serialize transfer request");
    let decoded_request: ClientMessage =
        rmp_serde::from_slice(&request_bytes).expect("deserialize transfer request");
    assert!(matches!(
        decoded_request,
        ClientMessage::TransferWorkspace {
            transfer_id: 42,
            workspace_id: decoded_workspace_id,
            target_window_id: decoded_target_window_id,
        } if decoded_workspace_id == workspace_id && decoded_target_window_id == target_window_id
    ));

    let results = [
        WorkspaceTransferResult::Transferred,
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::UnknownWorkspace },
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::NotWorkspaceOwner },
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::NoWindowControl },
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::CapabilityAbsent },
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::SoleWorkspace },
        WorkspaceTransferResult::Refused {
            reason: WorkspaceTransferRefusal::TargetWindowIdCollision,
        },
        WorkspaceTransferResult::Refused { reason: WorkspaceTransferRefusal::HandoffInProgress },
        WorkspaceTransferResult::Refused {
            reason: WorkspaceTransferRefusal::EnvironmentRebindFailed,
        },
    ];
    for result in results {
        let response = ServerMessage::WorkspaceTransferResult { transfer_id: 42, result };
        let response_bytes = rmp_serde::to_vec_named(&response).expect("serialize transfer result");
        let decoded_response: ServerMessage =
            rmp_serde::from_slice(&response_bytes).expect("deserialize transfer result");
        assert!(matches!(
            decoded_response,
            ServerMessage::WorkspaceTransferResult {
                transfer_id: 42,
                result: decoded_result,
            } if decoded_result == result
        ));
    }
}

#[test]
fn workspace_transfer_frames_remain_byte_compatible() {
    #[derive(Serialize)]
    #[serde(tag = "type")]
    enum LegacyClientMessage {
        TransferWorkspace {
            transfer_id: u64,
            workspace_id: WorkspaceId,
            target_window_id: WindowId,
        },
    }

    #[derive(Serialize)]
    #[serde(tag = "type")]
    enum LegacyServerMessage {
        WorkspaceTransferResult { transfer_id: u64, result: WorkspaceTransferResult },
    }

    let workspace_id = WorkspaceId::new();
    let target_window_id = WindowId::new();
    let request =
        ClientMessage::TransferWorkspace { transfer_id: 42, workspace_id, target_window_id };
    let legacy_request =
        LegacyClientMessage::TransferWorkspace { transfer_id: 42, workspace_id, target_window_id };
    assert_eq!(
        rmp_serde::to_vec_named(&request).expect("serialize transfer request"),
        rmp_serde::to_vec_named(&legacy_request).expect("serialize legacy transfer request")
    );

    let response = ServerMessage::WorkspaceTransferResult {
        transfer_id: 42,
        result: WorkspaceTransferResult::Transferred,
    };
    let legacy_response = LegacyServerMessage::WorkspaceTransferResult {
        transfer_id: 42,
        result: WorkspaceTransferResult::Transferred,
    };
    assert_eq!(
        rmp_serde::to_vec_named(&response).expect("serialize transfer result"),
        rmp_serde::to_vec_named(&legacy_response).expect("serialize legacy transfer result")
    );
}

// @lat: [[protocol#Server Messages#Workspace move]]
#[test]
fn workspace_move_messages_round_trip_through_msgpack_named() {
    let workspace_id = WorkspaceId::new();
    let target_window_id = WindowId::new();
    let target_workspace_id = WorkspaceId::new();
    let requests = [
        WorkspaceMoveOperation::InsertAtEdge { edge: WorkspaceTreeEdge::Left },
        WorkspaceMoveOperation::Swap,
        WorkspaceMoveOperation::MoveTab { tab_session_id: SessionId::new(), target_index: 2 },
    ];
    for operation in requests {
        let request = ClientMessage::MoveWorkspace {
            move_id: 42,
            workspace_id,
            target_window_id,
            target_workspace_id,
            operation,
        };
        let request_bytes =
            rmp_serde::to_vec_named(&request).expect("serialize workspace move request");
        let decoded_request: ClientMessage =
            rmp_serde::from_slice(&request_bytes).expect("deserialize workspace move request");
        assert!(matches!(
            decoded_request,
            ClientMessage::MoveWorkspace {
                move_id: 42,
                workspace_id: decoded_workspace_id,
                target_window_id: decoded_target_window_id,
                target_workspace_id: decoded_target_workspace_id,
                operation: decoded_operation,
            } if decoded_workspace_id == workspace_id
                && decoded_target_window_id == target_window_id
                && decoded_target_workspace_id == target_workspace_id
                && decoded_operation == operation
        ));
    }

    let results = [
        WorkspaceMoveResult::Moved,
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::UnknownWorkspace },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::NotWorkspaceOwner },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::SoleWorkspace },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::TargetWindowUnavailable },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::TargetWorkspaceUnavailable },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::NoSourceWindowControl },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::NoTargetWindowControl },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::CapabilityAbsent },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::HandoffInProgress },
        WorkspaceMoveResult::Refused { reason: WorkspaceMoveRefusal::EnvironmentRebindFailed },
    ];
    for result in results {
        let response = ServerMessage::WorkspaceMoveResult { move_id: 42, result };
        let response_bytes =
            rmp_serde::to_vec_named(&response).expect("serialize workspace move result");
        let decoded_response: ServerMessage =
            rmp_serde::from_slice(&response_bytes).expect("deserialize workspace move result");
        assert!(matches!(
            decoded_response,
            ServerMessage::WorkspaceMoveResult {
                move_id: 42,
                result: decoded_result,
            } if decoded_result == result
        ));
    }
}
