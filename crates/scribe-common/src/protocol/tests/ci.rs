//! CI run-bar frames.

use super::*;

// @lat: [[protocol#Server Messages#CI Run State#State message round trip]]
#[test]
fn ci_run_state_round_trips_through_msgpack_named() {
    let state = CiRunState {
        repository: "acme/scribe".into(),
        head_sha: "0123456789abcdef".into(),
        branch: "main".into(),
        workflows: vec![CiWorkflowRun {
            run_id: 42,
            name: "quality".into(),
            status: CiWorkflowStatus::Completed,
            conclusion: Some(CiRunConclusion::Failure),
            started_at_epoch_secs: Some(1_723_600_000),
            updated_at_epoch_secs: Some(1_723_600_030),
        }],
        rollup: CiRunStatus::Failure,
        observed_at_epoch_secs: Some(1_723_600_050),
        replay: false,
        stale: true,
    };
    let message = ServerMessage::CiRunState {
        repo_root: PathBuf::from("/work/scribe"),
        delta: CiRunDelta::Set(state.clone()),
    };

    let bytes = rmp_serde::to_vec_named(&message).expect("serialize CI state");
    let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize CI state");

    assert!(matches!(
        decoded,
        ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Set(decoded) }
            if repo_root == std::path::Path::new("/work/scribe") && decoded == state
    ));

    let clear_message = ServerMessage::CiRunState {
        repo_root: PathBuf::from("/work/scribe"),
        delta: CiRunDelta::Cleared { head_sha: "head-a".into() },
    };
    let clear_bytes = rmp_serde::to_vec_named(&clear_message).expect("serialize CI clear");
    let decoded_clear: ServerMessage =
        rmp_serde::from_slice(&clear_bytes).expect("deserialize CI clear");

    assert!(matches!(
        decoded_clear,
        ServerMessage::CiRunState {
            repo_root,
            delta: CiRunDelta::Cleared { head_sha }
        } if repo_root == std::path::Path::new("/work/scribe") && head_sha == "head-a"
    ));
}

// @lat: [[protocol#Client Messages#CI Run State#Dismiss message round trip]]
#[test]
fn dismiss_ci_run_round_trips_through_msgpack_named() {
    let message = ClientMessage::DismissCiRun {
        repo_root: PathBuf::from("/work/scribe"),
        head_sha: "0123456789abcdef".into(),
    };

    let bytes = rmp_serde::to_vec_named(&message).expect("serialize CI dismissal");
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize CI dismissal");

    assert!(matches!(
        decoded,
        ClientMessage::DismissCiRun { repo_root, head_sha }
            if repo_root == std::path::Path::new("/work/scribe")
                && head_sha == "0123456789abcdef"
    ));
}

// @lat: [[protocol#Client Messages#CI Run State#Detail-interest message round trip]]
#[test]
fn ci_run_details_interest_round_trips_through_msgpack_named() {
    let message = ClientMessage::SetCiRunDetailsInterest {
        repo_root: PathBuf::from("/work/scribe"),
        head_sha: "0123456789abcdef".into(),
        interested: true,
    };

    let bytes = rmp_serde::to_vec_named(&message).expect("serialize CI detail interest");
    let decoded: ClientMessage =
        rmp_serde::from_slice(&bytes).expect("deserialize CI detail interest");

    assert!(matches!(
        decoded,
        ClientMessage::SetCiRunDetailsInterest { repo_root, head_sha, interested: true }
            if repo_root == std::path::Path::new("/work/scribe")
                && head_sha == "0123456789abcdef"
    ));
}

// @lat: [[protocol#Server Messages#CI Run State#Job-detail message round trip]]
#[test]
fn ci_run_details_round_trip_through_msgpack_named() {
    let details = CiRunDetails {
        unavailable: false,
        head_sha: "0123456789abcdef".into(),
        jobs: vec![CiJob {
            job_id: 7,
            workflow_run_id: 42,
            workflow_name: "quality".into(),
            name: "rust-linux".into(),
            status: CiWorkflowStatus::InProgress,
            conclusion: None,
            started_at_epoch_secs: Some(1_723_600_000),
            completed_at_epoch_secs: None,
            steps: vec![CiJobStep {
                name: "cargo test".into(),
                status: CiWorkflowStatus::InProgress,
                conclusion: None,
            }],
        }],
    };
    let message = ServerMessage::CiRunDetails {
        repo_root: PathBuf::from("/work/scribe"),
        details: details.clone(),
    };

    let bytes = rmp_serde::to_vec_named(&message).expect("serialize CI details");
    let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize CI details");

    assert!(matches!(
        decoded,
        ServerMessage::CiRunDetails { repo_root, details: decoded }
            if repo_root == std::path::Path::new("/work/scribe") && decoded == details
    ));
}
