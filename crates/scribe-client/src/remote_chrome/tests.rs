//! Headless tests for the shared tailnet chrome state.
//!
//! Cover the directions the remote surface reaches the client from: the
//! actionable environment feedback, the reason a peer severed the link, the
//! displaced-client freeze a `WindowTakenOver` raises, and the bounded
//! automation queue a `RunAction` lands in.

use scribe_common::protocol::{AutomationAction, LanRefusal, RemotePeerInfo};

use super::{QueuedAction, RemoteChrome, RemoteEnvSummary};
use crate::lost_control::LostControlState;

fn peer(name: &str, online: bool) -> RemotePeerInfo {
    RemotePeerInfo { name: name.to_owned(), addr: format!("100.64.0.{}", name.len()), online }
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote chrome#Status line reports actionable tailnet states]]
#[test]
fn status_line_reports_actionable_tailnet_states() {
    let mut remote = RemoteChrome::new();
    // Nothing probed yet: no line at all rather than a misleading "0 peers".
    assert!(remote.status_line().is_none());

    remote.set_env(RemoteEnvSummary { tailscale_detected: false });
    assert_eq!(remote.status_line().as_deref(), Some("Tailscale not detected"));

    remote.set_env(RemoteEnvSummary { tailscale_detected: true });
    remote.set_peers(vec![peer("desk", true), peer("old", false), peer("laptop", true)]);
    assert_eq!(remote.online_peer_count(), 2);
    assert_eq!(remote.peers().len(), 3);
    assert!(remote.status_line().is_none());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote chrome#Severance outranks the environment]]
#[test]
fn severance_outranks_the_environment_line() {
    let mut remote = RemoteChrome::new();
    remote.set_env(RemoteEnvSummary { tailscale_detected: false });
    assert_eq!(remote.status_line().as_deref(), Some("Tailscale not detected"));

    remote.sever(LanRefusal::Disabled);
    assert_eq!(remote.severed(), Some(LanRefusal::Disabled));
    let severed = remote.status_line().expect("a severed link always says something");
    assert!(severed.contains("remote access is off"), "{severed}");
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote chrome#Displacement freezes and reclaims once]]
#[test]
fn displacement_freezes_and_reclaims_exactly_once() {
    let mut remote = RemoteChrome::new();
    assert!(remote.displaced().is_none());
    // Nothing to reclaim: the key path must not put a claim on the wire for a
    // banner that was never up.
    assert!(!remote.reclaim());

    remote.sever(LanRefusal::Busy);
    remote.displace(LostControlState::new("desk-mini".to_owned()));
    assert_eq!(
        remote.displaced().map(LostControlState::headline).as_deref(),
        Some("Controlled by desk-mini")
    );
    // Displacement has its own banner; the status line keeps the severance reason.
    assert!(remote.status_line().is_some_and(|line| line.contains("connection limit")));

    assert!(remote.reclaim());
    assert!(remote.displaced().is_none());
    assert!(!remote.reclaim());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote chrome#Automation queue is bounded and FIFO]]
#[test]
fn automation_queue_is_bounded_and_fifo() {
    let mut remote = RemoteChrome::new();
    assert!(remote.take_action().is_none());

    remote.queue_action(AutomationAction::NewTab);
    remote.queue_action(AutomationAction::SplitVertical);
    assert!(matches!(
        remote.take_action(),
        Some(QueuedAction { action: AutomationAction::NewTab, correlation_id: None })
    ));
    assert!(matches!(
        remote.take_action(),
        Some(QueuedAction { action: AutomationAction::SplitVertical, correlation_id: None })
    ));
    assert!(remote.take_action().is_none());

    // Overflow drops the OLDEST uncorrelated request: the newest request is the
    // one the user just typed, so a wedged window must not replay stale actions.
    for _ in 0..super::MAX_QUEUED_ACTIONS {
        remote.queue_action(AutomationAction::NewTab);
    }
    remote.queue_action(AutomationAction::CloseTab);
    let drained: Vec<_> = std::iter::from_fn(|| remote.take_action()).collect();
    assert_eq!(drained.len(), super::MAX_QUEUED_ACTIONS);
    assert!(matches!(
        drained.last(),
        Some(QueuedAction { action: AutomationAction::CloseTab, correlation_id: None })
    ));
}

#[test]
fn correlated_action_reserves_capacity_without_dropping_older_work() {
    let mut remote = RemoteChrome::new();
    for correlation_id in 0..super::MAX_QUEUED_ACTIONS as u64 {
        assert!(remote.queue_correlated_action(correlation_id, AutomationAction::NewTab));
    }

    assert!(!remote.queue_correlated_action(99, AutomationAction::CloseTab));
    remote.queue_action(AutomationAction::OpenFind);

    let drained: Vec<_> = std::iter::from_fn(|| remote.take_action()).collect();
    assert_eq!(drained.len(), super::MAX_QUEUED_ACTIONS);
    assert_eq!(
        drained.iter().filter(|action| action.correlation_id.is_some()).count(),
        drained.len()
    );
    assert_eq!(drained.first().and_then(|action| action.correlation_id), Some(0));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote chrome#A retired link keeps what is the window's]]
#[test]
fn a_retired_link_forgets_its_standing_and_keeps_what_is_the_windows() {
    let mut remote = RemoteChrome::new();
    remote.set_env(RemoteEnvSummary { tailscale_detected: true });
    remote.set_peers(vec![peer("desk", true)]);
    assert!(remote.queue_correlated_action(7, AutomationAction::NewTab));
    remote.displace(LostControlState::new("desk-mini".to_owned()));
    remote.sever(LanRefusal::Disabled);

    remote.retire_link();

    // What the old connection said about itself is gone with it.
    assert!(remote.displaced().is_none());
    assert_eq!(remote.severed(), None);
    assert!(remote.status_line().is_none());
    assert!(!remote.reclaim());
    // The machine's peers are not the link's.
    assert_eq!(remote.peers().len(), 1);

    // A remote link that ended takes its undelivered actions with it: the host
    // has already failed them to their callers, so none may run after a redial.
    remote.queue_action(AutomationAction::CloseTab);
    remote.retire_actions();
    assert!(remote.take_action().is_none());
    assert_eq!(remote.peers().len(), 1);
}
