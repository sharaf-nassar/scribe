//! What a workspace's project shows a phone beside its terminals: the CI
//! runs every window is shown, and its issue board. Read-only. A phone is a
//! remote viewer and gets what a remote window gets: no issue detail, no
//! writes and no way to dismiss a run.

use std::path::PathBuf;
use std::str::FromStr as _;

use scribe_common::protocol::{
    BeadsBoardItem, BeadsBoardSnapshot, BeadsBoardState, CiRunConclusion, CiRunState, CiRunStatus,
    CiWorkflowStatus,
};
use scribe_remote_core::{
    project::{
        BoardHead, CiHead, Issue, Lane, Lanes, MAX_BLOCKERS, MAX_CI_HEADS, MAX_CI_WORKFLOWS,
        MAX_LANE_ISSUES, Project, RunState, Totals, Workflow,
    },
    session::{Refusal, Request, Response},
};

use super::{IpcServerState, WorkspaceId, session_access::display};

/// Answer the two project requests; anything else is a caller's mistake.
/// Each names a workspace and the revision its sender holds, and gets the
/// content back only when that is not the current one.
pub(super) async fn dispatch(request: Request, server: &IpcServerState) -> Response {
    let request_id = request.id();
    match request {
        // What is on show, read from memory. Nothing is started for it.
        Request::Project { workspace_id, known, .. } => {
            let project = match project_root(server, &workspace_id).await {
                Some(root) => project(server, &root).await,
                None => Project::default(),
            };
            let revision = project.revision();
            Response::Project {
                request_id,
                revision,
                now_epoch_secs: super::epoch_secs(),
                project: (known != Some(revision)).then_some(project),
            }
        }
        // Someone is looking at the board, which is what has it read again
        // once the copy held has aged, as a window's hover or pin does.
        Request::Board { workspace_id, known, .. } => {
            let Some(root) = project_root(server, &workspace_id).await else {
                return Response::Board { request_id, revision: 0, lanes: None };
            };
            let lookup = server.beads_boards.lookup(&root).await;
            if lookup.refresh {
                super::spawn_beads_board_refresh(server, root, lookup.key, None);
            }
            let Some(snapshot) = snapshot(&lookup.state) else {
                return Response::Board { request_id, revision: 0, lanes: None };
            };
            let lanes = (known != Some(lookup.revision)).then(|| Box::new(lanes(snapshot)));
            Response::Board { request_id, revision: lookup.revision, lanes }
        }
        _ => Response::Refused { request_id, reason: Refusal::InvalidRequest },
    }
}

/// The project a workspace is in. One outside any project, or a name that is
/// no workspace of this host, has none and shows nothing.
async fn project_root(server: &IpcServerState, workspace_id: &str) -> Option<PathBuf> {
    let workspace = WorkspaceId::from_str(workspace_id).ok()?;
    server.workspace_manager.read().await.workspace_info(workspace)?.3
}

async fn project(server: &IpcServerState, root: &std::path::Path) -> Project {
    let ci = server
        .ci_views
        .read()
        .await
        .shown
        .get(root)
        .into_iter()
        .flatten()
        .take(MAX_CI_HEADS)
        .map(ci_head)
        .collect();
    // A board is described once it has been read, which is when a window
    // shows its mark. Most projects have none, and a computer without the
    // tracker's tool would otherwise report every project's board as broken.
    let board = server.beads_boards.summary(root).await.map(|board| {
        let [backlog, ready, in_progress, blocked, done] = board.totals;
        BoardHead {
            revision: board.revision,
            totals: Totals { backlog, ready, in_progress, blocked, done },
            problem: board.problem.map(|problem| display(&problem, 512)),
        }
    });
    Project { ci, board }
}

/// The snapshot a state can paint, current or kept from before.
const fn snapshot(state: &BeadsBoardState) -> Option<&BeadsBoardSnapshot> {
    match state {
        BeadsBoardState::Ready { snapshot, .. }
        | BeadsBoardState::Loading { cached: Some(snapshot) } => Some(snapshot),
        BeadsBoardState::Loading { cached: None }
        | BeadsBoardState::NotDetected
        | BeadsBoardState::Unavailable { .. } => None,
    }
}

fn lanes(snapshot: &BeadsBoardSnapshot) -> Lanes {
    let lane = |counted: u32, items: &[BeadsBoardItem]| Lane {
        // A snapshot from before counts were kept carries zero.
        total: counted.max(u32::try_from(items.len()).unwrap_or(u32::MAX)),
        issues: items.iter().take(MAX_LANE_ISSUES).map(issue).collect(),
    };
    Lanes {
        backlog: lane(snapshot.backlog_total, &snapshot.backlog),
        ready: lane(snapshot.ready_total, &snapshot.ready),
        in_progress: lane(snapshot.in_progress_total, &snapshot.in_progress),
        blocked: lane(snapshot.blocked_total, &snapshot.blocked),
        done: lane(snapshot.done_total, &snapshot.done),
    }
}

fn issue(item: &BeadsBoardItem) -> Issue {
    Issue {
        id: display(&item.id, 128),
        title: display(&item.title, 512),
        priority: item.priority,
        blocker_ids: item
            .blocker_ids
            .iter()
            .take(MAX_BLOCKERS)
            .map(|id| display(id, 128))
            .collect(),
        epic: item.parent_epic_name.as_deref().map(|name| display(name, 512)),
        updated_at: display(&item.updated_at, 64),
    }
}

fn ci_head(state: &CiRunState) -> CiHead {
    CiHead {
        repository: display(&state.repository, 256),
        branch: display(&state.branch, 256),
        head_sha: display(&state.head_sha, 64),
        state: match state.rollup {
            CiRunStatus::Queued => RunState::Queued,
            CiRunStatus::Running => RunState::Running,
            CiRunStatus::Success => RunState::Passed,
            CiRunStatus::Failure => RunState::Failed,
            CiRunStatus::Cancelled => RunState::Cancelled,
        },
        stale: state.stale,
        workflows: state
            .workflows
            .iter()
            .take(MAX_CI_WORKFLOWS)
            .map(|run| Workflow {
                run_id: run.run_id,
                name: display(&run.name, 256),
                // The states a desktop's band draws its cells in.
                state: match (run.status, run.conclusion) {
                    (CiWorkflowStatus::Queued, _) => RunState::Queued,
                    (CiWorkflowStatus::InProgress, _) => RunState::Running,
                    (CiWorkflowStatus::Completed, Some(CiRunConclusion::Success)) => {
                        RunState::Passed
                    }
                    (CiWorkflowStatus::Completed, Some(CiRunConclusion::Failure)) => {
                        RunState::Failed
                    }
                    (CiWorkflowStatus::Completed, Some(CiRunConclusion::Cancelled) | None) => {
                        RunState::Cancelled
                    }
                },
                started_at_epoch_secs: run.started_at_epoch_secs,
                updated_at_epoch_secs: run.updated_at_epoch_secs,
            })
            .collect(),
    }
}
