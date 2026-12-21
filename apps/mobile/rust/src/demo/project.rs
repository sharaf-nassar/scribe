//! What the demo computer's project shows beside its sessions: a CI run that
//! finishes a few minutes after the app opens, and a small issue board. All
//! of it is made up here; nothing is fetched from anywhere.

use std::time::Duration;

use scribe_remote_core::project::{
    BoardHead, CiHead, Issue, Lane, Lanes, Project, RunState, Totals, Workflow,
};

/// The workspace whose sessions sit in the demo's one project.
const PROJECT: &str = "project";

/// The board never changes, so neither does the revision that names it.
pub(super) const BOARD: u64 = 1;

/// The runs of the demo's last push, `elapsed` after the computer started at
/// `started` seconds since 1970: tests pass after a minute and a half, the
/// package builds for a minute more, and then the push has passed.
pub(super) fn ci(elapsed: Duration, started: u64) -> CiHead {
    let seconds = elapsed.as_secs();
    let run = |run_id, name: &str, state, from: Option<u64>, to: Option<u64>| Workflow {
        run_id,
        name: name.into(),
        state,
        started_at_epoch_secs: from,
        updated_at_epoch_secs: to,
    };
    let tested = started + 90;
    let packaged = started + 150;
    let tests = if seconds < 90 {
        run(2, "Tests", RunState::Running, Some(started.saturating_sub(40)), None)
    } else {
        run(2, "Tests", RunState::Passed, Some(started.saturating_sub(40)), Some(tested))
    };
    let package = match seconds {
        0..90 => run(3, "Package", RunState::Queued, None, None),
        90..150 => run(3, "Package", RunState::Running, Some(tested), None),
        _ => run(3, "Package", RunState::Passed, Some(tested), Some(packaged)),
    };
    CiHead {
        repository: "scribe-demo/project".into(),
        branch: "main".into(),
        head_sha: "4f2a9c1d8e07b3a5c6d9e0f1a2b3c4d5e6f70812".into(),
        state: if seconds < 150 { RunState::Running } else { RunState::Passed },
        stale: false,
        workflows: vec![
            run(
                1,
                "Lint",
                RunState::Passed,
                Some(started.saturating_sub(102)),
                Some(started.saturating_sub(40)),
            ),
            tests,
            package,
        ],
    }
}

/// What `workspace` shows beside its terminals.
pub(super) fn project(workspace: &str, elapsed: Duration, started: u64) -> Project {
    let Some(lanes) = lanes(workspace) else { return Project::default() };
    let count = |lane: &Lane| lane.total;
    Project {
        ci: vec![ci(elapsed, started)],
        board: Some(BoardHead {
            revision: BOARD,
            totals: Totals {
                backlog: count(&lanes.backlog),
                ready: count(&lanes.ready),
                in_progress: count(&lanes.in_progress),
                blocked: count(&lanes.blocked),
                done: count(&lanes.done),
            },
            problem: None,
        }),
    }
}

/// The project's issues, or `None` for a workspace outside it.
pub(super) fn lanes(workspace: &str) -> Option<Lanes> {
    const RELEASE: Option<&str> = Some("0.4 release");
    let issue = |id: &str, title: &str, priority, blockers: &[&str], epic: Option<&str>| Issue {
        id: id.into(),
        title: title.into(),
        priority,
        blocker_ids: blockers.iter().map(|&blocker| blocker.to_owned()).collect(),
        epic: epic.map(str::to_owned),
        updated_at: String::new(),
    };
    let lane = |issues: Vec<Issue>| Lane {
        total: u32::try_from(issues.len()).unwrap_or(u32::MAX),
        issues,
    };
    (workspace == PROJECT).then(|| Lanes {
        backlog: lane(vec![
            issue("demo-18", "Dark theme for the docs site", 3, &[], None),
            issue("demo-19", "Installer for Windows", 4, &[], None),
        ]),
        ready: lane(vec![
            issue("demo-14", "Cache the dependency build in CI", 2, &[], RELEASE),
            issue("demo-15", "Add a --json flag to the status command", 2, &[], None),
        ]),
        // The agent session beside the shell is working on this one.
        in_progress: lane(vec![issue("demo-12", "Fix the flaky retry test", 1, &[], RELEASE)]),
        blocked: lane(vec![issue("demo-16", "Publish the 0.4 release", 1, &["demo-12"], RELEASE)]),
        done: lane(vec![
            issue("demo-9", "Set up the dev server", 2, &[], None),
            issue("demo-11", "Write the getting-started guide", 3, &[], None),
        ]),
    })
}
