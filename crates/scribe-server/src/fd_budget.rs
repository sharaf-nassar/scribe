//! The file-descriptor budget behind the session cap.
//!
//! [`MAX_SESSIONS`] used to be a bare number: nothing related it to how many
//! descriptors the process may actually open. A fresh session holds about six,
//! so the default soft limits — 1024 under a systemd user unit, 256 under
//! launchd — ran out long before the cap did, and running out does not look
//! like a refused create. It looks like `EMFILE` wherever the next descriptor
//! happened to be needed: an `accept`, a state-dump temp file, a PTY clone.
//!
//! Two steps close that gap at startup:
//!
//! 1. [`raise_nofile_limit_for_sessions`] lifts the soft `RLIMIT_NOFILE` to
//!    what the full cap needs, never past the hard limit.
//! 2. [`session_cap`] sizes the cap from the limit the process ends up with,
//!    so where the hard limit is too low a create past the budget is the
//!    typed `SessionLimitReached` rather than descriptor exhaustion.
//!
//! # The raise is inherited by shells
//!
//! Resource limits pass to children, and the PTY spawner offers no hook to
//! reset them, so every shell Scribe starts sees the raised soft limit. That
//! is why the raise stops at what the cap needs (about 1.8k) instead of
//! going to the hard limit, which is commonly in the hundreds of thousands:
//! a modest soft limit is harmless to programs that size tables or
//! close-loops by it, and a huge one is not.

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use tracing::{info, warn};

use crate::handoff::MAX_HANDOFF_FDS;
use crate::session_manager::MAX_SESSIONS;

/// Descriptors one freshly spawned session holds for its whole life: the
/// `Pty`'s master, the two ends of its SIGCHLD notification pipe, the reader's
/// clone of the master, the resize duplicate, and (on Linux) a pidfd.
/// Handoff-restored sessions hold fewer, so budgeting six is conservative.
pub const FDS_PER_SESSION: u64 = 6;

/// Descriptors kept back for everything that is not a session: listeners,
/// local and remote client connections, the reactor, the log file, helper
/// process pipes, the keystore connection, and the temp files of a state dump.
pub const FD_RESERVE: u64 = 256;

/// The most sessions any limit may admit: the configured maximum, and no more
/// than one handoff can carry, so every admitted session can be upgraded hot.
#[must_use]
pub const fn session_cap_ceiling() -> usize {
    if MAX_SESSIONS < MAX_HANDOFF_FDS { MAX_SESSIONS } else { MAX_HANDOFF_FDS }
}

/// The soft `RLIMIT_NOFILE` that backs `sessions` sessions plus the reserve.
#[must_use]
pub fn wanted_soft_limit(sessions: usize) -> u64 {
    let sessions = u64::try_from(sessions).unwrap_or(u64::MAX);
    FD_RESERVE.saturating_add(sessions.saturating_mul(FDS_PER_SESSION))
}

/// The soft limit to set, or `None` when the current one already suffices or
/// the hard limit leaves no room to raise it. `None` for a limit means
/// unlimited, as `getrlimit` reports it.
///
/// Never lowers the limit and never asks for more than `wanted`.
#[must_use]
pub fn raised_soft_limit(soft: Option<u64>, hard: Option<u64>, wanted: u64) -> Option<u64> {
    let soft = soft?;
    let target = hard.map_or(wanted, |hard| wanted.min(hard));
    (target > soft).then_some(target)
}

/// How many sessions a soft limit of `soft` descriptors can back, at most
/// `ceiling` and at least one.
///
/// The reserve shrinks to a quarter of a small limit, so a process confined
/// to a few hundred descriptors still gets a usable cap instead of none.
#[must_use]
pub fn session_cap_for_limit(soft: Option<u64>, ceiling: usize) -> usize {
    let Some(soft) = soft else { return ceiling.max(1) };
    let reserve = FD_RESERVE.min(soft / 4);
    let affordable = soft.saturating_sub(reserve) / FDS_PER_SESSION;
    usize::try_from(affordable).unwrap_or(usize::MAX).clamp(1, ceiling.max(1))
}

/// Raise this process's soft `RLIMIT_NOFILE` far enough to back the full
/// session cap, and log the budget that results. Call once at startup.
///
/// Failure is not fatal: the limit stays where it was and [`session_cap`]
/// sizes the cap to it.
pub fn raise_nofile_limit_for_sessions() {
    let before = getrlimit(Resource::Nofile);
    let wanted = wanted_soft_limit(session_cap_ceiling());
    if let Some(target) = raised_soft_limit(before.current, before.maximum, wanted)
        && let Err(error) =
            setrlimit(Resource::Nofile, Rlimit { current: Some(target), maximum: before.maximum })
    {
        warn!(%error, target, "could not raise the open-file soft limit");
    }
    let after = getrlimit(Resource::Nofile);
    let cap = session_cap_for_limit(after.current, session_cap_ceiling());
    info!(
        soft_before = ?before.current,
        soft = ?after.current,
        hard = ?after.maximum,
        session_cap = cap,
        "open-file budget"
    );
    if cap < session_cap_ceiling() {
        warn!(
            session_cap = cap,
            configured = session_cap_ceiling(),
            soft = ?after.current,
            "open-file limit is too low for the full session cap; creates past it are refused"
        );
    }
}

/// The session cap the process's current open-file limit can back.
#[must_use]
pub fn session_cap() -> usize {
    session_cap_for_limit(getrlimit(Resource::Nofile).current, session_cap_ceiling())
}

#[cfg(test)]
mod tests {
    use super::{
        FD_RESERVE, FDS_PER_SESSION, raised_soft_limit, session_cap_ceiling, session_cap_for_limit,
        wanted_soft_limit,
    };

    // @lat: [[server#Server#Sessions#Session Creation#Open-file budget]]
    #[test]
    fn the_wanted_limit_covers_the_reserve_and_every_session() {
        assert_eq!(wanted_soft_limit(0), FD_RESERVE);
        assert_eq!(wanted_soft_limit(253), FD_RESERVE + 253 * FDS_PER_SESSION);
        assert_eq!(wanted_soft_limit(usize::MAX), u64::MAX, "an absurd cap must saturate");
    }

    // @lat: [[server#Server#Sessions#Session Creation#Open-file budget]]
    #[test]
    fn the_soft_limit_is_raised_only_upward_and_never_past_the_hard_limit() {
        let wanted = wanted_soft_limit(253);
        // systemd user unit: plenty of headroom under the hard limit.
        assert_eq!(raised_soft_limit(Some(1024), Some(524_288), wanted), Some(wanted));
        // launchd: a low soft limit under an unlimited hard one.
        assert_eq!(raised_soft_limit(Some(256), None, wanted), Some(wanted));
        // A hard limit below what the cap needs: take all of it, no more.
        assert_eq!(raised_soft_limit(Some(256), Some(1024), wanted), Some(1024));
        // Nothing to do: already enough, already at the hard limit, unlimited.
        assert_eq!(raised_soft_limit(Some(wanted), Some(524_288), wanted), None);
        assert_eq!(raised_soft_limit(Some(65_536), Some(524_288), wanted), None);
        assert_eq!(raised_soft_limit(Some(1024), Some(1024), wanted), None);
        assert_eq!(raised_soft_limit(None, None, wanted), None);
    }

    // @lat: [[server#Server#Sessions#Session Creation#Open-file budget]]
    #[test]
    fn the_session_cap_follows_the_limit_the_process_actually_has() {
        let ceiling = session_cap_ceiling();
        // The raised limit, and anything above it, backs the whole cap.
        assert_eq!(session_cap_for_limit(Some(wanted_soft_limit(ceiling)), ceiling), ceiling);
        assert_eq!(session_cap_for_limit(Some(1_048_576), ceiling), ceiling);
        assert_eq!(session_cap_for_limit(None, ceiling), ceiling);
        // One descriptor short of the full cap costs exactly one session.
        assert_eq!(
            session_cap_for_limit(Some(wanted_soft_limit(ceiling) - 1), ceiling),
            ceiling - 1
        );
        // Stuck at the classic defaults: fewer sessions, refused by type.
        assert_eq!(session_cap_for_limit(Some(1024), ceiling), 128);
        assert_eq!(session_cap_for_limit(Some(256), ceiling), 32);
        // Never zero, however small the limit.
        assert_eq!(session_cap_for_limit(Some(8), ceiling), 1);
        assert_eq!(session_cap_for_limit(Some(0), ceiling), 1);
    }

    #[test]
    fn the_cap_ceiling_never_exceeds_what_one_handoff_can_carry() {
        assert!(session_cap_ceiling() <= crate::handoff::MAX_HANDOFF_FDS);
        assert!(session_cap_ceiling() <= crate::session_manager::MAX_SESSIONS);
    }
}
