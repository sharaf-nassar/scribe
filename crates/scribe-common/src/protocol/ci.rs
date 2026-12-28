//! CI run-bar payloads and the rule for how long a tracked head is shown.
//!
//! Carried by the CI variants of [`super::ClientMessage`] and
//! [`super::ServerMessage`]. Re-exported from [`crate::protocol`], so every
//! path through that module keeps working.

use serde::{Deserialize, Serialize};

/// Aggregate state rendered by the CI run bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiRunStatus {
    Queued,
    Running,
    Success,
    Failure,
    Cancelled,
}

impl CiRunStatus {
    /// Whether every workflow has stopped, so the status will not change.
    #[must_use]
    pub const fn finished(self) -> bool {
        matches!(self, Self::Success | Self::Failure | Self::Cancelled)
    }
}

/// GitHub workflow execution phase before its terminal conclusion is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiWorkflowStatus {
    Queued,
    InProgress,
    Completed,
}

/// Terminal workflow result used by the aggregate worst-status rollup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiRunConclusion {
    Success,
    Failure,
    Cancelled,
}

/// One workflow run contributing to a pushed head's aggregate CI state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiWorkflowRun {
    pub run_id: u64,
    pub name: String,
    pub status: CiWorkflowStatus,
    pub conclusion: Option<CiRunConclusion>,
    pub started_at_epoch_secs: Option<u64>,
    pub updated_at_epoch_secs: Option<u64>,
}

/// Heads one repository tracks, and one repository root displays, at once.
/// The server's poll windows, its dismissal memory, and the client's stacked
/// bands all bound themselves by this single number so they cannot drift.
pub const MAX_CI_TRACKED_HEADS: usize = 3;

/// Full bounded snapshot for one repository's currently tracked pushed head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRunState {
    /// Trusted GitHub `owner/name`, enough for the owning client to open a run.
    pub repository: String,
    pub head_sha: String,
    pub branch: String,
    pub workflows: Vec<CiWorkflowRun>,
    pub rollup: CiRunStatus,
    /// Server observation clock, independent of GitHub's run timing.
    #[serde(default)]
    pub observed_at_epoch_secs: Option<u64>,
    /// Replaying a stack does not supersede its previously delivered finished heads.
    #[serde(default)]
    pub replay: bool,
    /// The tracker could not refresh an active run; last-known data remains valid.
    pub stale: bool,
}

/// How long a head that passed or was cancelled stays on show: long enough to
/// be seen by whoever pushed it, and no longer.
pub const CI_PASSED_SHOWN_SECS: u64 = 10 * 60;

/// How long a head that failed stays on show, or one whose runs the server
/// lost track of: a failure is still news the next morning.
pub const CI_FAILED_SHOWN_SECS: u64 = 24 * 60 * 60;

impl CiRunState {
    /// When this head stops being shown, in seconds since 1970, or `None`
    /// while its runs are still going. Older servers stored their observation
    /// clock in each workflow's update time.
    #[must_use]
    pub fn shown_until_epoch_secs(&self) -> Option<u64> {
        let kept = match self.rollup {
            CiRunStatus::Success | CiRunStatus::Cancelled => CI_PASSED_SHOWN_SECS,
            CiRunStatus::Failure => CI_FAILED_SHOWN_SECS,
            CiRunStatus::Queued | CiRunStatus::Running if self.stale => CI_FAILED_SHOWN_SECS,
            CiRunStatus::Queued | CiRunStatus::Running => return None,
        };
        let changed = self
            .observed_at_epoch_secs
            .or_else(|| self.workflows.iter().filter_map(|run| run.updated_at_epoch_secs).max())?;
        Some(changed.saturating_add(kept))
    }
}

/// Put `state` among one root's shown heads, newest first, and report whether
/// it is a head not shown before. A head already shown is replaced where it
/// stands. A new one makes way for itself by dropping finished heads but
/// never a run still going, so branches running at once stay side by side.
/// The server and every window apply this one rule, so they show the same.
pub fn show_ci_head(heads: &mut Vec<CiRunState>, mut state: CiRunState) -> bool {
    let replay = std::mem::take(&mut state.replay);
    if let Some(shown) = heads.iter_mut().find(|shown| shown.head_sha == state.head_sha) {
        *shown = state;
        return false;
    }
    if !replay {
        heads.retain(|shown| !shown.rollup.finished());
    }
    heads.insert(0, state);
    heads.truncate(MAX_CI_TRACKED_HEADS);
    true
}

/// Replacement-sized CI updates. A clear names the head it retires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CiRunDelta {
    Set(CiRunState),
    Cleared { head_sha: String },
}

/// One named step inside a workflow job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiJobStep {
    pub name: String,
    pub status: CiWorkflowStatus,
    pub conclusion: Option<CiRunConclusion>,
}

/// One job in the expanded CI trace panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiJob {
    pub job_id: u64,
    pub workflow_run_id: u64,
    pub workflow_name: String,
    pub name: String,
    pub status: CiWorkflowStatus,
    pub conclusion: Option<CiRunConclusion>,
    pub started_at_epoch_secs: Option<u64>,
    pub completed_at_epoch_secs: Option<u64>,
    pub steps: Vec<CiJobStep>,
}

/// Head-qualified job detail sent only to clients with an open trace panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiRunDetails {
    pub head_sha: String,
    pub jobs: Vec<CiJob>,
    /// A permanent error ended this subscription. Reopening retries it.
    #[serde(default)]
    pub unavailable: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ci_head(head: &str, rollup: CiRunStatus, changed: Option<u64>) -> CiRunState {
        CiRunState {
            repository: "acme/scribe".into(),
            head_sha: head.into(),
            branch: "main".into(),
            workflows: vec![
                CiWorkflowRun {
                    run_id: 1,
                    name: "CI".into(),
                    status: CiWorkflowStatus::Completed,
                    conclusion: None,
                    started_at_epoch_secs: Some(10),
                    updated_at_epoch_secs: Some(40),
                },
                CiWorkflowRun {
                    run_id: 2,
                    name: "Mobile".into(),
                    status: CiWorkflowStatus::Completed,
                    conclusion: None,
                    started_at_epoch_secs: Some(10),
                    updated_at_epoch_secs: changed,
                },
            ],
            rollup,
            observed_at_epoch_secs: None,
            replay: false,
            stale: false,
        }
    }

    // @lat: [[test#Test Harness#GitHub CI Tracking#Shown heads and their lifetime]]
    #[test]
    fn a_finished_head_is_shown_for_a_stated_time_and_a_running_one_until_it_ends() {
        let until = |rollup| ci_head("a", rollup, Some(1_000)).shown_until_epoch_secs();
        assert_eq!(until(CiRunStatus::Success), Some(1_000 + CI_PASSED_SHOWN_SECS));
        assert_eq!(until(CiRunStatus::Cancelled), Some(1_000 + CI_PASSED_SHOWN_SECS));
        assert_eq!(until(CiRunStatus::Failure), Some(1_000 + CI_FAILED_SHOWN_SECS));
        assert_eq!(until(CiRunStatus::Running), None);
        assert_eq!(until(CiRunStatus::Queued), None);
        // Counted from the last run to report, not the first.
        let earlier = ci_head("a", CiRunStatus::Success, Some(20)).shown_until_epoch_secs();
        assert_eq!(earlier, Some(40 + CI_PASSED_SHOWN_SECS));
        // A run the server lost track of does not stay for ever either.
        let lost = CiRunState { stale: true, ..ci_head("a", CiRunStatus::Running, Some(1_000)) };
        assert_eq!(lost.shown_until_epoch_secs(), Some(1_000 + CI_FAILED_SHOWN_SECS));
        // With no stamp there is nothing to count from.
        let unstamped =
            CiRunState { workflows: Vec::new(), ..ci_head("a", CiRunStatus::Failure, None) };
        assert_eq!(unstamped.shown_until_epoch_secs(), None);
    }

    // @lat: [[test#Test Harness#GitHub CI Tracking#Shown heads and their lifetime]]
    #[test]
    fn a_new_head_makes_way_for_itself_among_finished_ones_only() {
        let mut heads = Vec::new();
        let shown = |listed: &Vec<CiRunState>| {
            listed.iter().map(|head| (head.head_sha.clone(), head.rollup)).collect::<Vec<_>>()
        };
        assert!(show_ci_head(&mut heads, ci_head("a", CiRunStatus::Running, None)));
        assert!(show_ci_head(&mut heads, ci_head("b", CiRunStatus::Running, None)));
        // A head already shown is replaced where it stands.
        assert!(!show_ci_head(&mut heads, ci_head("a", CiRunStatus::Success, None)));
        assert_eq!(
            shown(&heads),
            [("b".to_owned(), CiRunStatus::Running), ("a".to_owned(), CiRunStatus::Success)]
        );
        assert!(show_ci_head(&mut heads, ci_head("c", CiRunStatus::Queued, None)));
        assert_eq!(
            shown(&heads),
            [("c".to_owned(), CiRunStatus::Queued), ("b".to_owned(), CiRunStatus::Running)]
        );
        for head in ["d", "e"] {
            show_ci_head(&mut heads, ci_head(head, CiRunStatus::Running, None));
        }
        assert_eq!(heads.len(), MAX_CI_TRACKED_HEADS);
        assert_eq!(heads[0].head_sha, "e");
    }
}
