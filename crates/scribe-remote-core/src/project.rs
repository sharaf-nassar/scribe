//! What a workspace's project shows beside its terminals: its CI runs and
//! its issue board. Read-only: nothing here can change a run or an issue.
//!
//! A reply names what it carries with a revision, a number that stays the
//! same for as long as the content does. A request names the revision its
//! sender already holds, and is answered with the content only when that is
//! not the current one.

use std::hash::{Hash, Hasher as _};

use serde::{Deserialize, Serialize};

/// Bounds a hostile or corrupt reply cannot exceed before it is used.
pub const MAX_CI_HEADS: usize = 8;
/// As many as a host tracks for one commit.
pub const MAX_CI_WORKFLOWS: usize = 100;
pub const MAX_LANE_ISSUES: usize = 200;
pub const MAX_BLOCKERS: usize = 16;
/// Most bytes any one string here may carry.
pub const MAX_TEXT_BYTES: usize = 4096;

fn short(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES
}

/// Where a run stands, or a commit's runs taken together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued,
    Running,
    Passed,
    Failed,
    Cancelled,
    /// A state newer than this build, so that a phone older than its host
    /// still reads everything else in the reply.
    #[serde(other)]
    Unknown,
}

/// One workflow run of a pushed commit. Its times are the host's clock, in
/// seconds since 1970; the reply that carries it says what that clock read.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Workflow {
    pub run_id: u64,
    pub name: String,
    pub state: RunState,
    pub started_at_epoch_secs: Option<u64>,
    pub updated_at_epoch_secs: Option<u64>,
}

/// One pushed commit and the runs it started.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CiHead {
    /// GitHub `owner/name`.
    pub repository: String,
    pub branch: String,
    pub head_sha: String,
    pub state: RunState,
    /// The host could not refresh a run still going; this is the last it knew.
    pub stale: bool,
    pub workflows: Vec<Workflow>,
}

impl CiHead {
    fn valid(&self) -> bool {
        self.workflows.len() <= MAX_CI_WORKFLOWS
            && [&self.repository, &self.branch, &self.head_sha].into_iter().all(|text| short(text))
            && self.workflows.iter().all(|workflow| short(&workflow.name))
    }
}

/// How many issues each lane of a board holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Totals {
    pub backlog: u32,
    pub ready: u32,
    pub in_progress: u32,
    pub blocked: u32,
    pub done: u32,
}

/// A project's issue board, without its issues. A board is described once
/// the host has read it and never before.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BoardHead {
    /// Names the issues these totals count: the revision [`Lanes`] fetched
    /// now would carry.
    pub revision: u64,
    pub totals: Totals,
    /// Why the host's last read failed, when it did and this is an earlier one.
    #[serde(default)]
    pub problem: Option<String>,
}

/// What a workspace's project shows beside its terminals.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Project {
    /// The commits whose runs the host is showing, newest first.
    #[serde(default)]
    pub ci: Vec<CiHead>,
    /// `None` where the project has no issue board the host has read.
    #[serde(default)]
    pub board: Option<BoardHead>,
}

impl Project {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.ci.len() <= MAX_CI_HEADS
            && self.ci.iter().all(CiHead::valid)
            && self.board.as_ref().and_then(|board| board.problem.as_deref()).is_none_or(short)
    }

    /// The revision a host names this content by. It is only ever compared
    /// with one the same host gave, so it need not outlive the host.
    #[must_use]
    pub fn revision(&self) -> u64 {
        let mut hasher = std::hash::DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

/// One issue as a board row shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub id: String,
    pub title: String,
    /// `0` is the most urgent and `4` the least.
    pub priority: u8,
    #[serde(default)]
    pub blocker_ids: Vec<String>,
    /// The title of the epic this issue belongs to.
    #[serde(default)]
    pub epic: Option<String>,
    /// ISO-8601, as the host's tracker wrote it.
    #[serde(default)]
    pub updated_at: String,
}

impl Issue {
    fn valid(&self) -> bool {
        self.blocker_ids.len() <= MAX_BLOCKERS
            && [&self.id, &self.title, &self.updated_at].into_iter().all(|text| short(text))
            && self.blocker_ids.iter().all(|id| short(id))
            && self.epic.as_deref().is_none_or(short)
    }
}

/// One lane of a board. `total` counts every issue in it; `issues` holds at
/// most [`MAX_LANE_ISSUES`] of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lane {
    pub total: u32,
    pub issues: Vec<Issue>,
}

/// The issues of a board, each in exactly one lane.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lanes {
    pub backlog: Lane,
    pub ready: Lane,
    pub in_progress: Lane,
    pub blocked: Lane,
    pub done: Lane,
}

impl Lanes {
    /// The lanes in the order a board lays them out.
    #[must_use]
    pub const fn all(&self) -> [&Lane; 5] {
        [&self.backlog, &self.ready, &self.in_progress, &self.blocked, &self.done]
    }

    #[must_use]
    pub fn valid(&self) -> bool {
        self.all().into_iter().all(|lane| {
            lane.issues.len() <= MAX_LANE_ISSUES && lane.issues.iter().all(Issue::valid)
        })
    }
}

/// What a host said of a project, and what its own clock read as it did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAnswer {
    pub revision: u64,
    /// Seconds since 1970 on the host, to read a run's times against.
    pub now_epoch_secs: u64,
    /// `None` when `revision` is the one the request named.
    pub project: Option<Project>,
}

/// What a host said of a board's issues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAnswer {
    /// Zero where the host has no read of a board to show.
    pub revision: u64,
    /// `None` when `revision` is the one the request named, and where
    /// there is no board.
    pub lanes: Option<Lanes>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(blockers: usize) -> Issue {
        Issue {
            id: "scribe-1".into(),
            title: "Fix the retry test".into(),
            priority: 1,
            blocker_ids: vec!["scribe-0".into(); blockers],
            epic: None,
            updated_at: "2026-12-20T10:00:00Z".into(),
        }
    }

    /// A host newer than the phone may name a state the phone has no word
    /// for. The reply must still decode, or the phone drops the connection.
    #[test]
    fn a_run_state_this_build_predates_reads_as_unknown() {
        let sent = rmp_serde::to_vec_named(&("passed", "superseded")).unwrap();
        let read: (RunState, RunState) = rmp_serde::from_slice(&sent).unwrap();
        assert_eq!(read, (RunState::Passed, RunState::Unknown));
        let back = rmp_serde::to_vec_named(&RunState::Passed).unwrap();
        assert_eq!(rmp_serde::from_slice::<String>(&back).unwrap(), "passed");
    }

    /// Fields added later are absent from an older host's reply.
    #[test]
    fn a_reply_with_nothing_in_it_is_an_empty_project() {
        let empty: std::collections::BTreeMap<String, u8> = std::collections::BTreeMap::new();
        let sent = rmp_serde::to_vec_named(&empty).unwrap();
        assert_eq!(rmp_serde::from_slice::<Project>(&sent).unwrap(), Project::default());
    }

    /// The revision is what lets a host answer "nothing changed" in a few
    /// bytes, so it must not move unless something a phone shows did.
    #[test]
    fn a_revision_names_the_content_and_nothing_else() {
        let head = |state| CiHead {
            repository: "owner/name".into(),
            branch: "main".into(),
            head_sha: "abc1234".into(),
            state,
            stale: false,
            workflows: Vec::new(),
        };
        let running = Project { ci: vec![head(RunState::Running)], board: None };
        assert_eq!(running.revision(), running.clone().revision());
        let passed = Project { ci: vec![head(RunState::Passed)], board: None };
        assert_ne!(running.revision(), passed.revision());
        assert_ne!(running.revision(), Project::default().revision());
    }

    #[test]
    fn replies_past_their_bounds_are_refused() {
        let head = |workflows: usize| CiHead {
            repository: "owner/name".into(),
            branch: "main".into(),
            head_sha: "abc1234".into(),
            state: RunState::Running,
            stale: false,
            workflows: vec![
                Workflow {
                    run_id: 1,
                    name: "CI".into(),
                    state: RunState::Running,
                    started_at_epoch_secs: None,
                    updated_at_epoch_secs: None,
                };
                workflows
            ],
        };
        let project = |ci| Project { ci, board: None };
        assert!(project(vec![head(MAX_CI_WORKFLOWS); MAX_CI_HEADS]).valid());
        assert!(!project(vec![head(1); MAX_CI_HEADS + 1]).valid());
        assert!(!project(vec![head(MAX_CI_WORKFLOWS + 1)]).valid());
        let totals = Totals { backlog: 0, ready: 0, in_progress: 0, blocked: 0, done: 0 };
        let wordy =
            BoardHead { revision: 1, totals, problem: Some("x".repeat(MAX_TEXT_BYTES + 1)) };
        assert!(!Project { ci: Vec::new(), board: Some(wordy) }.valid());

        let lanes = |issues| Lanes { ready: Lane { total: 0, issues }, ..Lanes::default() };
        assert!(lanes(vec![issue(MAX_BLOCKERS); MAX_LANE_ISSUES]).valid());
        assert!(!lanes(vec![issue(0); MAX_LANE_ISSUES + 1]).valid());
        assert!(!lanes(vec![issue(MAX_BLOCKERS + 1)]).valid());
        let mut long = issue(0);
        long.title = "x".repeat(MAX_TEXT_BYTES + 1);
        assert!(!lanes(vec![long]).valid());
    }
}
