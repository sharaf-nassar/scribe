//! What one reconcile pass found for a remote transport, and when the
//! supervisor looks at that transport again.
//!
//! The supervisor is level-triggered: a transport that is wanted but has no
//! listener is looked at again on a timer, so remote access that was switched
//! on before Tailscale, the network address or the previous server's port was
//! ready comes up by itself. The rules here keep that from costing anything
//! once a transport has settled, and from ever asking the keyring twice.

use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use super::Transport;
use crate::lan::network::DEFAULT_NETWORK_POLL_INTERVAL;

/// First wait after a pass that left a wanted transport without a listener.
const RETRY_FIRST: Duration = Duration::from_secs(1);
/// Longest wait between two such passes. Each one costs a local daemon
/// request or an interface read and at most one bind per address.
const RETRY_CAP: Duration = Duration::from_mins(1);

/// Why a transport that the config wants has no listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetryCause {
    /// The Tailscale daemon could not be asked for this machine's addresses.
    TailnetLookup,
    /// The Tailscale daemon answered, with no address to bind yet.
    NoTailnetAddress,
    /// The trusted network has no physical-LAN address to bind.
    NoLanAddress,
    /// The device identity could not be read or made. Reading it can raise a
    /// keyring unlock prompt and a first run seals a new key, so this is
    /// never tried again on a timer: see [`RetryCause::waits_for_reload`].
    Identity,
    /// Not one address could be bound, for example while the server this one
    /// replaces still holds the port.
    Bind,
}

impl RetryCause {
    /// Whether only an explicit reload (a config change, or a trusted network
    /// added or removed) tries again. True for the identity alone: its keyring
    /// read needs a person at the machine, and a reload is one acting.
    pub(super) const fn waits_for_reload(self) -> bool {
        matches!(self, Self::Identity)
    }
}

/// What a reconcile pass left a transport as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reconcile {
    /// The config does not want this transport.
    Off,
    /// LAN only: wanted, but this network is not a trusted one.
    Dormant,
    /// The listener is up on the wanted port and addresses.
    Converged,
    /// Wanted, and down.
    Retry(RetryCause),
}

/// Why the supervisor woke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wake {
    /// Startup, or [`super::RemoteControl::request_reload`]: reconcile both
    /// transports now, from scratch.
    Reload,
    /// A transport's own recheck came due.
    Timer,
}

/// One transport's recheck: how many passes in a row left it wanted and down,
/// and when it is next looked at without a reload.
#[derive(Debug)]
struct Recheck {
    failures: u32,
    due: Option<Instant>,
}

/// How long after `outcome` a transport is looked at again by itself, `None`
/// for "not until a reload". `failures` counts this and the passes before it
/// that ended in a retry.
fn recheck_after(transport: Transport, outcome: Reconcile, failures: u32) -> Option<Duration> {
    match (outcome, transport) {
        (Reconcile::Off, _) | (Reconcile::Converged, Transport::Tailnet) => None,
        // The LAN listener follows the network: a roam off the trusted network
        // has to take it down, and a roam onto it or a new address bring it up.
        (Reconcile::Dormant | Reconcile::Converged, _) => Some(DEFAULT_NETWORK_POLL_INTERVAL),
        (Reconcile::Retry(cause), _) if cause.waits_for_reload() => None,
        (Reconcile::Retry(_), _) => Some(backoff(failures)),
    }
}

/// [`RETRY_FIRST`] doubled per failed pass after the first, up to
/// [`RETRY_CAP`].
fn backoff(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    RETRY_FIRST.saturating_mul(1 << doublings).min(RETRY_CAP)
}

/// When each transport is next reconciled.
#[derive(Debug)]
pub(super) struct Schedule {
    tailnet: Recheck,
    lan: Recheck,
}

impl Schedule {
    pub(super) const fn new() -> Self {
        Self {
            tailnet: Recheck { failures: 0, due: None },
            lan: Recheck { failures: 0, due: None },
        }
    }

    /// Whether `wake` is a reason to reconcile `transport`: a reload always
    /// is, a timer only for the transport whose recheck has come due. A
    /// settled Tailscale listener is therefore never touched because the LAN
    /// side had something to look at.
    pub(super) fn is_due(&self, transport: Transport, wake: Wake) -> bool {
        let due = match transport {
            Transport::Tailnet => self.tailnet.due,
            Transport::Lan => self.lan.due,
        };
        wake == Wake::Reload || due.is_some_and(|due| due <= Instant::now())
    }

    /// Note what the pass `wake` started left `transport` as. A reload starts
    /// the backoff over: something changed, so the next look is soon again.
    pub(super) fn record(&mut self, transport: Transport, wake: Wake, outcome: Reconcile) {
        let recheck = match transport {
            Transport::Tailnet => &mut self.tailnet,
            Transport::Lan => &mut self.lan,
        };
        recheck.failures = match outcome {
            Reconcile::Retry(_) if wake == Wake::Reload => 1,
            Reconcile::Retry(_) => recheck.failures.saturating_add(1),
            Reconcile::Off | Reconcile::Dormant | Reconcile::Converged => 0,
        };
        recheck.due =
            recheck_after(transport, outcome, recheck.failures).map(|delay| Instant::now() + delay);
    }

    /// Wait for the next reason to reconcile. With no recheck pending this is
    /// the reload poke alone, so a server with both transports off, settled
    /// or waiting on the keyring does nothing at all.
    pub(super) async fn next_wake(&self, reload: &Notify) -> Wake {
        let due = match (self.tailnet.due, self.lan.due) {
            (Some(tailnet), Some(lan)) => Some(tailnet.min(lan)),
            (due, None) | (None, due) => due,
        };
        let Some(due) = due else {
            reload.notified().await;
            return Wake::Reload;
        };
        tokio::select! {
            biased;
            () = reload.notified() => Wake::Reload,
            () = tokio::time::sleep_until(due) => Wake::Timer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY_CAUSE: [RetryCause; 5] = [
        RetryCause::TailnetLookup,
        RetryCause::NoTailnetAddress,
        RetryCause::NoLanAddress,
        RetryCause::Identity,
        RetryCause::Bind,
    ];

    // @lat: [[test#Test Harness#Remote Listener Retry]]
    #[test]
    fn only_a_wanted_transport_without_a_listener_is_retried() {
        for transport in [Transport::Tailnet, Transport::Lan] {
            assert_eq!(recheck_after(transport, Reconcile::Off, 0), None);
            for cause in EVERY_CAUSE {
                let wait = recheck_after(transport, Reconcile::Retry(cause), 1);
                let expected = (cause != RetryCause::Identity).then_some(RETRY_FIRST);
                assert_eq!(wait, expected, "{transport:?} {cause:?}");
            }
        }
        // A settled Tailscale listener is left alone; the LAN one keeps
        // following the network it is on, up or dormant.
        assert_eq!(recheck_after(Transport::Tailnet, Reconcile::Converged, 0), None);
        for outcome in [Reconcile::Converged, Reconcile::Dormant] {
            let wait = recheck_after(Transport::Lan, outcome, 0);
            assert_eq!(wait, Some(DEFAULT_NETWORK_POLL_INTERVAL), "{outcome:?}");
        }
    }

    #[test]
    fn retries_back_off_to_one_a_minute() {
        let waits: Vec<u64> = (1..=9).map(|failures| backoff(failures).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff(u32::MAX), RETRY_CAP);
        assert_eq!(backoff(0), RETRY_FIRST);
    }

    /// The supervisor's loop over a script of outcomes: returns, per pass,
    /// when it ran, why, and which transports it reconciled.
    async fn run(
        schedule: &mut Schedule,
        reload: &Notify,
        script: &[(Reconcile, Reconcile)],
    ) -> Vec<(u64, Wake, bool, bool)> {
        let started = Instant::now();
        let mut passes = Vec::new();
        let mut wake = Wake::Reload;
        let mut outcomes = script.iter().copied().peekable();
        while let Some((tailnet, lan)) = outcomes.next() {
            let lan_due = schedule.is_due(Transport::Lan, wake);
            if lan_due {
                schedule.record(Transport::Lan, wake, lan);
            }
            let tailnet_due = schedule.is_due(Transport::Tailnet, wake);
            if tailnet_due {
                schedule.record(Transport::Tailnet, wake, tailnet);
            }
            passes.push((started.elapsed().as_secs(), wake, tailnet_due, lan_due));
            if outcomes.peek().is_some() {
                wake = schedule.next_wake(reload).await;
            }
        }
        passes
    }

    // @lat: [[test#Test Harness#Remote Listener Retry]]
    #[tokio::test(start_paused = true)]
    async fn a_down_transport_is_retried_alone_until_it_binds() {
        let waiting = Reconcile::Retry(RetryCause::TailnetLookup);
        let script = [
            (waiting, Reconcile::Off),
            (waiting, Reconcile::Off),
            (Reconcile::Retry(RetryCause::Bind), Reconcile::Off),
            (Reconcile::Converged, Reconcile::Off),
        ];
        let mut schedule = Schedule::new();
        let reload = Notify::new();
        let passes = run(&mut schedule, &reload, &script).await;
        assert_eq!(
            passes,
            [
                (0, Wake::Reload, true, true),
                (1, Wake::Timer, true, false),
                (3, Wake::Timer, true, false),
                (7, Wake::Timer, true, false),
            ]
        );
        // Bound: nothing is pending, so a day passes without another look.
        let idle = tokio::time::timeout(Duration::from_hours(24), schedule.next_wake(&reload));
        assert!(idle.await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_identity_waits_for_a_reload_while_the_other_transport_retries() {
        let keyring = Reconcile::Retry(RetryCause::Identity);
        let script = [
            (Reconcile::Retry(RetryCause::NoTailnetAddress), keyring),
            (keyring, keyring),
            (keyring, keyring),
        ];
        let mut schedule = Schedule::new();
        let reload = Notify::new();
        let passes = run(&mut schedule, &reload, &script[..2]).await;
        // The LAN side found no identity at startup and is not asked again
        // when the Tailscale retry comes due a second later.
        assert_eq!(passes, [(0, Wake::Reload, true, true), (1, Wake::Timer, true, false)]);
        let idle = tokio::time::timeout(Duration::from_hours(24), schedule.next_wake(&reload));
        assert!(idle.await.is_err(), "nothing asks the keyring again by itself");
        reload.notify_one();
        assert_eq!(schedule.next_wake(&reload).await, Wake::Reload);
        assert!(schedule.is_due(Transport::Lan, Wake::Reload));
        assert!(schedule.is_due(Transport::Tailnet, Wake::Reload));
    }

    #[tokio::test(start_paused = true)]
    async fn a_reload_is_served_at_once_and_starts_the_backoff_over() {
        let down = Reconcile::Retry(RetryCause::Bind);
        let mut schedule = Schedule::new();
        let reload = Notify::new();
        for _ in 0..5 {
            schedule.record(Transport::Tailnet, Wake::Timer, down);
        }
        let before = Instant::now();
        reload.notify_one();
        assert_eq!(schedule.next_wake(&reload).await, Wake::Reload);
        assert_eq!(before.elapsed(), Duration::ZERO);
        schedule.record(Transport::Tailnet, Wake::Reload, down);
        assert_eq!(schedule.next_wake(&reload).await, Wake::Timer);
        assert_eq!(before.elapsed(), RETRY_FIRST);
    }

    #[tokio::test(start_paused = true)]
    async fn the_lan_listener_follows_the_network_without_touching_tailscale() {
        let script = [
            (Reconcile::Converged, Reconcile::Dormant),
            (Reconcile::Converged, Reconcile::Converged),
            (Reconcile::Converged, Reconcile::Converged),
        ];
        let mut schedule = Schedule::new();
        let reload = Notify::new();
        let passes = run(&mut schedule, &reload, &script).await;
        assert_eq!(
            passes,
            [
                (0, Wake::Reload, true, true),
                (15, Wake::Timer, false, true),
                (30, Wake::Timer, false, true),
            ]
        );
    }
}
