//! Program Resume Protocol (OSC 7577), terminal side.
//!
//! A program tells the terminal which command brings it back after a restart.
//! A report is believed only when its `mac` proves the sender knows the token
//! this server put in the pane's environment, so text that merely passes
//! through the terminal (`cat`, a log, `ssh`) cannot register a command.
//!
//! This module verifies reports and keeps one session's records. Whether a
//! saved command is ever *run* is a separate decision, made at launch against
//! `terminal.program_resume.trust`.
//!
//! Spec: <https://www.superlogical.com/rex/docs/build/program-resume>

// @lat: [[server#Server#Program Resume]]

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use scribe_common::protocol::ResumeProgram;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::child_identity::ChildIdentity;

/// The variable a pane's first process finds its token in.
pub const TOKEN_ENV: &str = "OSC7577_TOKEN";

/// How far a report's `time` may sit from this machine's clock.
const TIME_WINDOW_SECS: u64 = 60;

/// Most `argv` elements one report may carry (the protocol's floor is 64).
const MAX_ARGV_ELEMENTS: usize = 256;

/// How long an owner must be gone before its record is dropped. At logout a
/// program can exit a moment before the server does, and that record is the
/// one the next start needs.
const OWNER_EXIT_GRACE: Duration = Duration::from_secs(2);

/// Every key this implementation understands, for the `need` check.
const KNOWN_KEYS: [&str; 7] = ["pid", "time", "mac", "argv", "cwd", "clear", "need"];

/// A fresh token: two random UUIDs, 244 random bits in 64 characters.
#[must_use]
pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// What a verified report asks for.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    Set { argv: Vec<String>, cwd: Option<PathBuf> },
    Clear,
}

/// The outcome of checking one report body against a token.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Not provably from a token holder, or outside the time window. It has
    /// no effect at all.
    Ignored,
    /// Verified, but not acceptable. The owner's command has still changed, so
    /// its records go.
    Rejected {
        pid: Option<u32>,
    },
    Accepted {
        pid: u32,
        time: u64,
        request: Request,
    },
}

/// A decimal with no leading zero, as `pid` and `time` are written.
fn parse_positive<T: std::str::FromStr>(value: &str) -> Option<T> {
    if value.starts_with('0') || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Decode one base64 element into text the protocol can carry.
fn decode_text(value: &str) -> Option<String> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    // Padding is optional, but an element that has any must have all of it.
    let engine = if value.contains('=') { &STANDARD } else { &STANDARD_NO_PAD };
    let text = String::from_utf8(engine.decode(value).ok()?).ok()?;
    // `char::is_control` is exactly Cc: U+0000..=U+001F and U+007F..=U+009F.
    (!text.chars().any(char::is_control)).then_some(text)
}

/// A bare command name or an absolute path; never a relative path or a flag.
fn is_program(program: &str) -> bool {
    let bare = !program.is_empty() && !program.starts_with('-') && !program.contains(['/', '\\']);
    bare || program.starts_with('/')
}

fn decode_argv(value: &str) -> Option<Vec<String>> {
    let argv: Vec<String> = value.split(',').map(decode_text).collect::<Option<_>>()?;
    (argv.len() <= MAX_ARGV_ELEMENTS && argv.first().is_some_and(|program| is_program(program)))
        .then_some(argv)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf])
        .filter_map(|nibble| char::from_digit(u32::from(nibble), 16))
        .collect()
}

/// Check `body` against `token` at `now` (seconds since the Unix epoch).
///
/// The `mac` and the `time` are checked before anything else: until both hold
/// nobody is known to have sent the report, so it must change nothing.
fn verify(body: &str, token: &str, now: u64) -> Verdict {
    let Some((signed, mac)) = body.rsplit_once(":mac=") else { return Verdict::Ignored };
    if sha256_hex(format!("{signed}:{token}").as_bytes()) != mac {
        return Verdict::Ignored;
    }

    let mut pairs: HashMap<&str, &str> = HashMap::new();
    let mut well_formed = true;
    for pair in signed.split(':') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        well_formed &= pair.contains('=')
            && !key.is_empty()
            && key.bytes().all(|byte| byte.is_ascii_lowercase())
            && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte))
            && pairs.insert(key, value).is_none();
    }

    let Some(time) = pairs.get("time").and_then(|time| parse_positive::<u64>(time)) else {
        return Verdict::Ignored;
    };
    if now.abs_diff(time) > TIME_WINDOW_SECS {
        return Verdict::Ignored;
    }

    let pid = pairs.get("pid").and_then(|pid| parse_positive::<u32>(pid));
    let rejected = Verdict::Rejected { pid };
    let Some(pid) = pid else { return rejected };
    let needs_unknown_key =
        pairs.get("need").is_some_and(|need| need.split(',').any(|key| !KNOWN_KEYS.contains(&key)));
    if !well_formed || needs_unknown_key {
        return rejected;
    }

    let request = match (pairs.get("argv"), pairs.get("clear")) {
        (None, Some(&"1")) => Request::Clear,
        (Some(argv), None) => {
            let Some(argv) = decode_argv(argv) else { return rejected };
            let cwd = match pairs.get("cwd").map(|cwd| decode_text(cwd).map(PathBuf::from)) {
                None => None,
                Some(Some(cwd)) if cwd.is_absolute() => Some(cwd),
                Some(_) => return rejected,
            };
            Request::Set { argv, cwd }
        }
        _ => return rejected,
    };
    Verdict::Accepted { pid, time, request }
}

/// What the operating system says about a process a report names as owner.
pub struct Owner {
    /// Start-time token, so a recycled pid is not mistaken for the owner.
    pub identity: ChildIdentity,
    /// The processes above the owner, by pid and start-time token.
    pub ancestors: Vec<(u32, ChildIdentity)>,
    /// The owner's directory, used when the report carries no `cwd`.
    pub cwd: Option<PathBuf>,
}

/// One accepted report.
#[derive(Clone, Serialize, Deserialize)]
struct Record {
    pid: u32,
    identity: ChildIdentity,
    /// [`Owner::ancestors`] as they were at the report, because a process whose
    /// parent exits is moved elsewhere. Absent from an older handoff sender.
    #[serde(default)]
    ancestors: Vec<(u32, ChildIdentity)>,
    program: ResumeProgram,
    /// When the owner was first found gone; see [`OWNER_EXIT_GRACE`].
    #[serde(skip)]
    gone_since: Option<Instant>,
}

/// One session's token and the resume commands reported with it.
///
/// Boxed because it rides on every session through the launch and attach
/// futures, whose size is budgeted. Deliberately not `Debug`: the token must
/// never reach a log.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProgramResumeState(Box<State>);

#[derive(Clone, Default, Serialize, Deserialize)]
struct State {
    /// The token in the pane's environment, or `None` when the pane was given
    /// none and every report is therefore ignored.
    token: Option<String>,
    /// The command this session was itself resumed with. It stands until any
    /// program in the pane reports for itself.
    launched: Option<ResumeProgram>,
    /// Accepted records, oldest first, at most one per owner.
    records: Vec<Record>,
    /// The newest accepted `time` per owner, so a replayed older report
    /// cannot undo a newer one inside the window.
    #[serde(skip)]
    last_times: HashMap<u32, u64>,
}

impl ProgramResumeState {
    /// The state of a freshly spawned pane.
    #[must_use]
    pub fn new(token: Option<String>, launched: Option<ResumeProgram>) -> Self {
        Self(Box::new(State { token, launched, ..State::default() }))
    }

    /// The token to put in the pane's environment.
    #[must_use]
    pub fn token(&self) -> Option<&str> {
        self.0.token.as_deref()
    }

    /// The command that would bring this session's program back: the newest
    /// record whose owner does not descend from another record's owner. A
    /// program is expected to bring back what it started.
    #[must_use]
    pub fn current(&self) -> Option<&ResumeProgram> {
        let records = &self.0.records;
        let descends = |record: &Record| {
            records.iter().any(|other| record.ancestors.contains(&(other.pid, other.identity)))
        };
        records
            .iter()
            .rfind(|record| !descends(record))
            .map(|record| &record.program)
            .or(self.0.launched.as_ref())
    }

    /// Apply one report body received at `now`. `owner` looks the reported
    /// pid up and answers `None` for a process that is gone or not ours.
    /// Returns whether [`Self::current`] changed.
    pub fn report(
        &mut self,
        body: &str,
        now: u64,
        owner: impl FnOnce(u32) -> Option<Owner>,
    ) -> bool {
        let Some(token) = self.0.token.as_deref() else { return false };
        let verdict = verify(body, token, now);
        let before = self.current().cloned();
        match verdict {
            Verdict::Ignored => return false,
            Verdict::Rejected { pid } => self.forget(pid),
            Verdict::Accepted { pid, time, request } => {
                if self.0.last_times.get(&pid).is_some_and(|last| time < *last) {
                    return false;
                }
                self.0.last_times.retain(|_, last| now.abs_diff(*last) <= TIME_WINDOW_SECS);
                self.0.last_times.insert(pid, time);
                let earlier = self.0.records.iter().find(|record| record.pid == pid).cloned();
                self.forget(Some(pid));
                if let Request::Set { argv, cwd } = request
                    && let Some(owner) = owner(pid)
                {
                    // A process between the two may have exited since the last
                    // report, which cuts the chain that can be read now.
                    let ancestors = earlier
                        .filter(|record| record.identity == owner.identity)
                        .map(|record| record.ancestors)
                        .filter(|known| known.len() > owner.ancestors.len())
                        .unwrap_or(owner.ancestors);
                    let program = ResumeProgram { argv, cwd: cwd.or(owner.cwd) };
                    self.0.records.push(Record {
                        pid,
                        identity: owner.identity,
                        ancestors,
                        program,
                        gone_since: None,
                    });
                }
            }
        }
        self.current() != before.as_ref()
    }

    /// Drop an owner's records. Any verified report also retires the command
    /// the session was launched with: a program in the pane now speaks for
    /// itself.
    fn forget(&mut self, pid: Option<u32>) {
        self.0.launched = None;
        self.0.records.retain(|record| Some(record.pid) != pid);
    }

    /// Every record's owner, for the liveness sweep.
    pub fn owners(&self) -> impl Iterator<Item = (u32, ChildIdentity)> + '_ {
        self.0.records.iter().map(|record| (record.pid, record.identity))
    }

    /// Drop the records of owners that have been gone for the grace period.
    /// `alive` answers whether a pid still names the process that reported.
    /// Returns whether [`Self::current`] changed.
    pub fn sweep(&mut self, now: Instant, alive: impl Fn(u32, ChildIdentity) -> bool) -> bool {
        let before = self.current().cloned();
        self.0.records.retain_mut(|record| {
            if alive(record.pid, record.identity) {
                record.gone_since = None;
                return true;
            }
            now.duration_since(*record.gone_since.get_or_insert(now)) < OWNER_EXIT_GRACE
        });
        self.current() != before.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The spec's examples are signed with this token at this time.
    const TOKEN: &str = "dummy-token-replace-me";
    const NOW: u64 = 1_795_543_200;
    const NVIM: &str = "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b";
    const NVIM_CLEAR: &str = "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93";
    const LAZYGIT: &str = "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1";

    fn signed(keys: &str) -> String {
        format!("{keys}:mac={}", sha256_hex(format!("{keys}:{TOKEN}").as_bytes()))
    }

    /// A live owner of ours, whatever pid is asked about.
    fn owner(pid: u32) -> Option<Owner> {
        (pid != 0).then(|| Owner {
            identity: 1,
            ancestors: Vec::new(),
            cwd: Some(PathBuf::from("/owner/cwd")),
        })
    }

    fn state() -> ProgramResumeState {
        ProgramResumeState::new(Some(TOKEN.to_owned()), None)
    }

    // @lat: [[test#Test Harness#Program Resume#Reports are verified before they are believed]]
    #[test]
    fn spec_examples_verify_with_their_published_macs() {
        assert_eq!(
            verify(NVIM, TOKEN, NOW),
            Verdict::Accepted {
                pid: 74877,
                time: NOW,
                request: Request::Set {
                    argv: ["nvim", "-S", "/home/user/.local/state/nvim/sessions/8f2c1d.vim"]
                        .map(String::from)
                        .to_vec(),
                    cwd: None,
                },
            }
        );
        assert_eq!(
            verify(NVIM_CLEAR, TOKEN, NOW),
            Verdict::Accepted { pid: 74877, time: NOW, request: Request::Clear }
        );
        assert_eq!(
            verify(LAZYGIT, TOKEN, NOW),
            Verdict::Accepted {
                pid: 74877,
                time: NOW,
                request: Request::Set {
                    argv: vec!["lazygit".to_owned()],
                    cwd: Some(PathBuf::from("/home/user/src/project")),
                },
            }
        );
    }

    // @lat: [[test#Test Harness#Program Resume#Reports are verified before they are believed]]
    #[test]
    fn reports_from_pi_s_own_encoder_verify() {
        // Produced by `formatProgramResume` and `formatProgramResumeClear` of
        // Pi 1.11.0 (`@earendil-works/pi-tui`), for pid 4242 at `NOW`.
        let set = "pid=4242:time=1795543200:argv=cGk=,LS1zZXNzaW9u,MDE5OWMyZjQtNmMxZS03YjBhLTlkM2UtNWY2YTdiOGM5ZDBl,LXQ=,cmVhZCxncmVw:cwd=L2hvbWUvdXNlci9zcmMvbXkgcHJvamVjdA==:mac=ba5810d28a983e2c4dbcd298d9aeb74229913ba8f25ccce48fb03712d00ae0f6";
        let clear = "pid=4242:time=1795543200:clear=1:mac=11b8fcf395025bd7190bd2fb713c13f3843897ae4707fc03a5d61e136955c8ea";
        assert_eq!(
            verify(set, TOKEN, NOW),
            Verdict::Accepted {
                pid: 4242,
                time: NOW,
                request: Request::Set {
                    argv: [
                        "pi",
                        "--session",
                        "0199c2f4-6c1e-7b0a-9d3e-5f6a7b8c9d0e",
                        "-t",
                        "read,grep"
                    ]
                    .map(String::from)
                    .to_vec(),
                    cwd: Some(PathBuf::from("/home/user/src/my project")),
                },
            }
        );
        assert_eq!(
            verify(clear, TOKEN, NOW),
            Verdict::Accepted { pid: 4242, time: NOW, request: Request::Clear }
        );
    }

    // @lat: [[test#Test Harness#Program Resume#Reports are verified before they are believed]]
    #[test]
    fn unverifiable_reports_are_ignored_and_verified_bad_ones_rejected() {
        let ignored = [
            // Wrong mac, no mac, mac not last, another pane's token.
            format!("pid=74877:time={NOW}:argv=bnZpbQ==:mac={}", "0".repeat(64)),
            format!("pid=74877:time={NOW}:argv=bnZpbQ=="),
            format!("mac={}:pid=74877:time={NOW}:argv=bnZpbQ==", "0".repeat(64)),
            // Outside the window, and no time to check at all.
            signed("pid=74877:time=1000000000:argv=bnZpbQ=="),
            signed("pid=74877:argv=bnZpbQ=="),
        ];
        for body in &ignored {
            assert_eq!(verify(body, TOKEN, NOW), Verdict::Ignored, "{body}");
        }
        assert_eq!(verify(NVIM, "another-pane-token-000000", NOW), Verdict::Ignored);
        // The window is inclusive on both sides.
        assert!(matches!(verify(NVIM, TOKEN, NOW + 60), Verdict::Accepted { .. }));
        assert_eq!(verify(NVIM, TOKEN, NOW + 61), Verdict::Ignored);
        assert_eq!(verify(NVIM, TOKEN, NOW - 61), Verdict::Ignored);

        let rejected = [
            // `./run.sh`: a relative program.
            format!("pid=74877:time={NOW}:argv=Li9ydW4uc2g="),
            // Both argv and clear, and neither.
            format!("pid=74877:time={NOW}:argv=bnZpbQ==:clear=1"),
            format!("pid=74877:time={NOW}"),
            // `project`: a relative cwd.
            format!("pid=74877:time={NOW}:argv=bnZpbQ==:cwd=cHJvamVjdA=="),
            // A key this terminal would have to implement and does not.
            format!("pid=74877:time={NOW}:argv=bnZpbQ==:need=later"),
            // A repeated key, an empty program, a flag as program (`-S`).
            format!("pid=74877:time={NOW}:argv=bnZpbQ==:argv=bnZpbQ=="),
            format!("pid=74877:time={NOW}:argv="),
            format!("pid=74877:time={NOW}:argv=LVM="),
            // Bad base64, wrong padding, and a newline inside an argument.
            format!("pid=74877:time={NOW}:argv=bnZpbQ==,!!!"),
            format!("pid=74877:time={NOW}:argv=bnZpbQ="),
            format!("pid=74877:time={NOW}:argv=bnZpbQ==,YQpi"),
        ];
        for keys in &rejected {
            assert_eq!(
                verify(&signed(keys), TOKEN, NOW),
                Verdict::Rejected { pid: Some(74877) },
                "{keys}"
            );
        }
        // No usable pid: verified, but there is no owner whose records to drop.
        assert_eq!(
            verify(&signed(&format!("pid=0:time={NOW}:argv=bnZpbQ==")), TOKEN, NOW),
            Verdict::Rejected { pid: None }
        );
        // An unknown key is ignored unless `need` names it, and padding is optional.
        assert!(matches!(
            verify(&signed(&format!("pid=1:time={NOW}:argv=bnZpbQ:later=x:need=cwd")), TOKEN, NOW),
            Verdict::Accepted { pid: 1, .. }
        ));
    }

    // @lat: [[test#Test Harness#Program Resume#Records follow their owner]]
    #[test]
    fn records_follow_reports_owners_and_the_launched_command() {
        let launched = ResumeProgram { argv: vec!["pi".to_owned()], cwd: None };
        let mut state = ProgramResumeState::new(Some(TOKEN.to_owned()), Some(launched.clone()));
        assert_eq!(state.current(), Some(&launched));

        // A report that proves nothing leaves even the launched command alone.
        assert!(!state.report("pid=1:time=1:clear=1:mac=00", NOW, owner));
        assert_eq!(state.current(), Some(&launched));

        // The owner's directory stands in for a report without `cwd`.
        assert!(state.report(NVIM, NOW, owner));
        assert_eq!(
            state.current().and_then(|program| program.cwd.as_deref()),
            Some("/owner/cwd".as_ref())
        );
        // The report's own `cwd` wins, and the same owner keeps one record.
        assert!(state.report(LAZYGIT, NOW, owner));
        assert_eq!(
            state.current().map(|program| program.argv.as_slice()),
            Some(&["lazygit".to_owned()][..])
        );
        assert_eq!(state.0.records.len(), 1);

        // An older report inside the window cannot replace a newer one.
        let newer = signed(&format!("pid=74877:time={}:argv=bnZpbQ==", NOW + 5));
        assert!(state.report(&newer, NOW + 5, owner));
        assert!(!state.report(LAZYGIT, NOW + 5, owner));

        // A rejected report still means the owner's command changed.
        let relative = signed(&format!("pid=74877:time={}:argv=Li9ydW4uc2g=", NOW + 6));
        assert!(state.report(&relative, NOW + 6, owner));
        assert_eq!(state.current(), None);

        // A report naming a process that is gone or not ours is not kept.
        assert!(!state.report(
            &signed(&format!("pid=9:time={}:argv=bnZpbQ==", NOW + 7)),
            NOW + 7,
            |_| None
        ));
        assert_eq!(state.current(), None);

        // Without a token nothing is ever believed.
        assert!(!ProgramResumeState::default().report(NVIM, NOW, owner));
    }

    // @lat: [[test#Test Harness#Program Resume#Records follow their owner]]
    #[test]
    fn a_record_outlives_its_owner_only_for_the_grace_period() {
        let mut state = state();
        assert!(state.report(NVIM, NOW, owner));
        assert!(state.report(NVIM_CLEAR, NOW, owner));
        assert_eq!(state.current(), None);
        assert!(state.report(NVIM, NOW, owner));

        let start = Instant::now();
        assert!(!state.sweep(start, |_, _| true));
        // Gone, but a program can exit just before the terminal does.
        assert!(!state.sweep(start, |_, _| false));
        assert!(!state.sweep(start + Duration::from_secs(1), |_, _| false));
        // Seen alive again: the clock restarts.
        assert!(!state.sweep(start + Duration::from_secs(3), |_, _| true));
        assert!(!state.sweep(start + Duration::from_secs(4), |_, _| false));
        assert!(state.sweep(start + Duration::from_secs(6), |_, _| false));
        assert_eq!(state.current(), None);
    }

    // @lat: [[test#Test Harness#Program Resume#Records follow their owner]]
    #[test]
    fn a_descendant_s_record_waits_for_its_ancestor_s() {
        const PARENT: u32 = 10;
        const CHILD: u32 = 20;
        // The child runs under a shell (15) that the parent started.
        let family = |pid| {
            let ancestors = if pid == CHILD { vec![(15, 1), (PARENT, 1)] } else { vec![(5, 1)] };
            Some(Owner { identity: 1, ancestors, cwd: None })
        };
        let body = |pid: u32, keys: &str| signed(&format!("pid={pid}:time={NOW}:{keys}"));
        let set_parent = body(PARENT, "argv=bnZpbQ==");
        let set_child = body(CHILD, "argv=bGF6eWdpdA==");
        let program = |state: &ProgramResumeState| state.current().map(|p| p.argv[0].clone());

        for order in [[&set_parent, &set_child], [&set_child, &set_parent]] {
            let mut state = state();
            assert!(state.report(order[0], NOW, family));
            // Clients are told only if the ancestor's record is the new one.
            assert_eq!(state.report(order[1], NOW, family), order[1] == &set_parent);
            assert_eq!(program(&state).as_deref(), Some("nvim"));

            // The shell between them exits: a later report cannot see the
            // parent any more, but the child still descends from it.
            assert!(!state.report(&set_child, NOW, |_| Some(Owner {
                identity: 1,
                ancestors: vec![(1, 1)],
                cwd: None
            })));

            // Each way the ancestor's record goes frees the child's.
            for gone in ["clear=1", "argv=Li9ydW4uc2g="] {
                assert!(state.report(&body(PARENT, gone), NOW, family), "{gone}");
                assert_eq!(program(&state).as_deref(), Some("lazygit"), "{gone}");
                assert!(state.report(&set_parent, NOW, family));
            }
            let start = Instant::now();
            assert!(!state.sweep(start, |pid, _| pid != PARENT));
            assert!(state.sweep(start + OWNER_EXIT_GRACE, |pid, _| pid != PARENT));
            assert_eq!(program(&state).as_deref(), Some("lazygit"));

            // A recycled pid is not the ancestor, and unrelated owners are
            // still chosen by age.
            let recycled = |_| Some(Owner { identity: 2, ancestors: Vec::new(), cwd: None });
            assert!(state.report(&set_parent, NOW, recycled));
            assert!(state.report(&set_child, NOW, family));
            assert_eq!(program(&state).as_deref(), Some("lazygit"));
        }
    }

    // @lat: [[test#Test Harness#Program Resume#A handoff keeps the token and the command]]
    #[test]
    fn a_record_s_ancestors_are_additive_on_the_handoff_wire() {
        #[derive(Serialize, Deserialize)]
        struct PriorRecord {
            pid: u32,
            identity: ChildIdentity,
            program: ResumeProgram,
        }

        let program = ResumeProgram { argv: vec!["pi".to_owned()], cwd: None };
        let record = Record {
            pid: 20,
            identity: 1,
            ancestors: vec![(10, 1)],
            program: program.clone(),
            gone_since: None,
        };
        let bytes = rmp_serde::to_vec_named(&record).unwrap();
        assert_eq!(rmp_serde::from_slice::<Record>(&bytes).unwrap().ancestors, [(10, 1)]);
        let older: PriorRecord = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!((older.pid, older.identity, &older.program), (20, 1, &program));
        let from_older: Record =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&older).unwrap()).unwrap();
        assert_eq!(from_older.program, program);
        assert!(from_older.ancestors.is_empty());
    }

    #[test]
    fn tokens_are_fresh_and_fit_the_protocol() {
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|byte| byte.is_ascii_alphanumeric()));
        assert_ne!(token, new_token());
    }
}
