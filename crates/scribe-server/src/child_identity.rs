//! Child-process identity tokens (spec 017 US7-2).
//!
//! A PID on its own does not name a process. Once a child is reaped the kernel
//! is free to hand its number to something unrelated, so a `kill(pid, SIGHUP)`
//! issued from state captured earlier can hang up a stranger's program. This
//! matters for handoff-restored sessions in particular: their children were
//! reparented to init when the old server exited, so `init` reaps them the
//! moment they die and the server never learns the PID went stale.
//!
//! Pairing the PID with the process's start time closes that gap. The kernel
//! never rewrites a live process's start time, so an observed value that
//! differs from the recorded one proves the number was recycled. The pair is
//! only comparable within one boot of one host, which is exactly the handoff
//! case — the successor server inherits children from a process it replaced
//! in place.

// @lat: [[server#Handoff#Defuse Strategy]]

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use scribe_common::ids::SessionId;
use tracing::{info, warn};

/// Per-boot identity token for a live PID.
///
/// Linux: the `starttime` field of `/proc/<pid>/stat`, in clock ticks since
/// boot. macOS: the process start timestamp in microseconds. The value is
/// opaque — only equality against another token read on the same boot means
/// anything.
pub type ChildIdentity = u64;

/// Result of matching a recorded [`ChildIdentity`] against the process that
/// currently holds the PID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityCheck {
    /// Recorded and observed tokens agree: the PID is still our child.
    Match,
    /// Nothing was recorded. Either the handoff sender predates this field or
    /// the platform cannot report a start time; the PID is unproven either
    /// way, so callers must not signal it.
    Unrecorded,
    /// The PID does not resolve to a process we can read. It exited, and
    /// signalling would either fail or reach whoever inherits the number next.
    Gone,
    /// The PID resolves to a process that is not the one we recorded.
    Recycled,
}

impl IdentityCheck {
    /// Whether a signal aimed at this PID is provably aimed at our child.
    pub fn may_signal(self) -> bool {
        matches!(self, Self::Match)
    }
}

/// Read the identity token for `pid`, or `None` when it cannot be determined
/// (process gone, unparsable procfs entry, or an unsupported platform).
pub fn read_child_identity(pid: u32) -> Option<ChildIdentity> {
    platform::read_start_time(pid)
}

/// Most ancestors [`read_ancestors`] records, so an odd process table cannot
/// make the walk long.
const MAX_ANCESTORS: usize = 64;

/// The pid and identity of every process above `pid`, nearest first, as far
/// up as the platform lets this user look.
pub fn read_ancestors(pid: u32) -> Vec<(u32, ChildIdentity)> {
    let mut ancestors = Vec::new();
    let mut child = pid;
    while ancestors.len() < MAX_ANCESTORS
        && let Some(parent) = platform::read_parent(child)
        && let Some(identity) = read_child_identity(parent)
        // Still the parent, so `identity` was not read from a recycled pid.
        && platform::read_parent(child) == Some(parent)
    {
        ancestors.push((parent, identity));
        child = parent;
    }
    ancestors
}

/// Compare `recorded` against the process currently holding `pid`.
///
/// The observed token is read at call time, so this narrows the reuse window
/// to the gap between this read and the caller's signal rather than closing
/// it outright. Closing it outright would need a pidfd held since the child
/// was forked, and handoff-inherited sessions never have one —
/// [`crate::child_watch`] leaves their `child_pidfd` at `None` because a
/// different process spawned them. Everything the PID-reuse bug actually
/// looked like in practice — a child that died minutes ago and a number since
/// handed out — is rejected here.
pub fn check_child_identity(pid: u32, recorded: Option<ChildIdentity>) -> IdentityCheck {
    classify(recorded, read_child_identity(pid))
}

/// Send `SIGHUP` to a child this process inherited through a handoff, but only
/// once `pid` is proven to still name that child.
///
/// Anything short of an identity match logs and signals nothing: a recycled
/// PID, a child that already exited, or a payload from a sender that predates
/// the identity field.
pub fn hang_up_inherited_child(session_id: SessionId, pid: u32, recorded: Option<ChildIdentity>) {
    let raw_pid = pid.cast_signed();
    let identity = check_child_identity(pid, recorded);
    if !identity.may_signal() {
        if identity == IdentityCheck::Recycled {
            warn!(%session_id, pid = raw_pid, "skipping SIGHUP: PID now names a different process");
        } else {
            info!(%session_id, pid = raw_pid, ?identity, "skipping SIGHUP: child identity unproven");
        }
        return;
    }
    info!(%session_id, pid = raw_pid, "sending SIGHUP to handoff-restored session");
    if let Err(err) = kill(Pid::from_raw(raw_pid), Signal::SIGHUP) {
        warn!(%session_id, pid = raw_pid, %err, "failed to send SIGHUP to child");
    }
}

fn classify(recorded: Option<ChildIdentity>, observed: Option<ChildIdentity>) -> IdentityCheck {
    match (recorded, observed) {
        (None, _) => IdentityCheck::Unrecorded,
        (Some(_), None) => IdentityCheck::Gone,
        (Some(recorded), Some(observed)) => {
            if recorded == observed {
                IdentityCheck::Match
            } else {
                IdentityCheck::Recycled
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    /// `starttime` is field 22 of `/proc/<pid>/stat`, and the whitespace split
    /// used here starts at field 3 (`state`) because everything before it is
    /// consumed with `comm`.
    const STARTTIME_INDEX_AFTER_COMM: usize = 22 - 3;

    /// `ppid` is field 4, counted the same way.
    const PPID_INDEX_AFTER_COMM: usize = 4 - 3;

    pub fn read_start_time(pid: u32) -> Option<u64> {
        parse_start_time(&read_stat(pid)?)
    }

    pub fn read_parent(pid: u32) -> Option<u32> {
        parse_field(&read_stat(pid)?, PPID_INDEX_AFTER_COMM)
    }

    fn read_stat(pid: u32) -> Option<String> {
        // The kernel cuts `comm` at 15 bytes, which can split a character.
        let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
        Some(String::from_utf8_lossy(&stat).into_owned())
    }

    /// Parse `starttime` out of a `/proc/<pid>/stat` line.
    pub(super) fn parse_start_time(stat: &str) -> Option<u64> {
        parse_field(stat, STARTTIME_INDEX_AFTER_COMM)
    }

    /// Parse one numeric field out of a `/proc/<pid>/stat` line.
    ///
    /// `comm` is the raw executable name wrapped in parentheses and may itself
    /// contain spaces and parentheses, so the fixed-position fields only begin
    /// after its final `)`.
    fn parse_field<T: std::str::FromStr>(stat: &str, index_after_comm: usize) -> Option<T> {
        let (_, after_comm) = stat.rsplit_once(')')?;
        after_comm.split_ascii_whitespace().nth(index_after_comm)?.parse().ok()
    }
}

#[cfg(target_os = "macos")]
mod platform {
    pub fn read_start_time(pid: u32) -> Option<u64> {
        let pid = i32::try_from(pid).ok()?;
        let (secs, micros) = crate::macos_proc::macos_proc_start_time(pid)?;
        Some(secs.saturating_mul(1_000_000).saturating_add(micros))
    }

    pub fn read_parent(pid: u32) -> Option<u32> {
        crate::macos_proc::macos_proc_parent(i32::try_from(pid).ok()?)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    pub fn read_start_time(_pid: u32) -> Option<u64> {
        None
    }

    pub fn read_parent(_pid: u32) -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{
        IdentityCheck, check_child_identity, classify, read_ancestors, read_child_identity,
    };

    #[test]
    fn identity_classification_table() {
        for (recorded, live, expected, may_signal) in [
            (None, Some(42), IdentityCheck::Unrecorded, false),
            (None, None, IdentityCheck::Unrecorded, false),
            (Some(42), None, IdentityCheck::Gone, false),
            (Some(42), Some(43), IdentityCheck::Recycled, false),
            (Some(42), Some(42), IdentityCheck::Match, true),
        ] {
            assert_eq!(classify(recorded, live), expected);
            assert_eq!(expected.may_signal(), may_signal);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn own_pid_reads_a_stable_identity() {
        let pid = std::process::id();
        let first = read_child_identity(pid);
        assert!(first.is_some(), "expected a start time for our own pid");
        assert_eq!(first, read_child_identity(pid));
        assert_eq!(check_child_identity(pid, first), IdentityCheck::Match);
    }

    // @lat: [[test#Test Harness#Program Resume#Records follow their owner]]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn ancestors_are_read_nearest_first_with_their_identity() {
        let own = std::process::id();
        let parent = std::os::unix::process::parent_id();
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let ancestors = read_ancestors(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        let expected = [own, parent].map(|pid| (pid, read_child_identity(pid).unwrap()));
        assert_eq!(ancestors[..2], expected);
    }

    // @lat: [[test#Test Harness#Program Resume#Records follow their owner]]
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_name_cut_inside_a_character_is_still_read() {
        let dir = std::env::temp_dir().join(format!("scribe-comm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let shell = dir.join("aaaaaaaaaaaaaa\u{e9}");
        std::os::unix::fs::symlink("/bin/sh", &shell).unwrap();
        let mut child = std::process::Command::new(&shell)
            .args(["-c", "read _"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // `spawn` can return just before the kernel has renamed the process.
        let comm = format!("/proc/{}/comm", child.id());
        let cut = || String::from_utf8(std::fs::read(&comm).unwrap()).is_err();
        let mut waits = 0;
        while !cut() && waits < 500 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            waits += 1;
        }
        let was_cut = cut();
        let ancestors = read_ancestors(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(was_cut, "the name was not cut");
        assert_eq!(ancestors.first().map(|parent| parent.0), Some(std::process::id()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unknown_pid_yields_no_identity() {
        // PID 0 is the kernel's "no process" sentinel and never has a
        // `/proc/0/stat`, so it stands in for a number nobody holds.
        assert_eq!(read_child_identity(0), None);
        assert_eq!(check_child_identity(0, Some(1)), IdentityCheck::Gone);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_comm_with_spaces_and_parens_is_skipped() {
        // `S` is field 3; every later field holds its own field number, so a
        // correct parse of field 22 (`starttime`) returns 22.
        let fields: Vec<String> = (4u64..=52).map(|n| n.to_string()).collect();
        let stat = format!("1234 (we (are) not) S {}\n", fields.join(" "));
        assert_eq!(super::platform::parse_start_time(&stat), Some(22));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn truncated_proc_stat_yields_no_identity() {
        assert_eq!(super::platform::parse_start_time("1234 (sh) S 1 2 3"), None);
        assert_eq!(super::platform::parse_start_time("garbage"), None);
    }
}
