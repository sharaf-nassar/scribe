//! Headless tests for the shared LAN chrome state.
//!
//! Cover the three directions the LAN surface reaches the client from: the
//! owning-side approval hand-off between the IPC reader and the GPUI
//! foreground, actionable environment feedback,
//! and the dialing side's pending → settled transition.

use scribe_common::protocol::{LanPeerInfo, LanRefusal};

use super::{LanChrome, LanDialStatus, LanEnvSummary};
use crate::lan_approval::LanApprovalDialog;
use crate::remote::{LanConnectOutcome, PeerTransport};

fn request(id: u64) -> LanApprovalDialog {
    LanApprovalDialog::new(
        id,
        "colleague-laptop".to_owned(),
        "amber timber pistol".to_owned(),
        "Home".to_owned(),
        false,
    )
}

fn peer(name: &str, online: bool) -> LanPeerInfo {
    LanPeerInfo {
        name: name.to_owned(),
        host: format!("{name}.local"),
        addr: String::from("10.0.0.5"),
        port: 46062,
        protovers: 3,
        online,
    }
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#A withdrawn approval never asks again]]
#[test]
fn a_withdrawn_approval_drops_its_parked_prompt_or_names_the_raised_one() {
    let mut lan = LanChrome::new();
    // Still parked: the prompt is gone before it is ever raised.
    lan.park_approval(request(4));
    lan.dismiss_approval(4);
    assert!(!lan.approval_pending());
    assert_eq!(lan.take_withdrawn_approval(), None);
    // Already raised: the foreground is told which prompt to close, once.
    lan.park_approval(request(5));
    assert_eq!(lan.take_approval().map(|dialog| dialog.request_id()), Some(5));
    lan.dismiss_approval(5);
    assert_eq!(lan.take_withdrawn_approval(), Some(5));
    assert_eq!(lan.take_withdrawn_approval(), None);
    // A withdrawal for another request leaves a parked prompt alone.
    lan.park_approval(request(6));
    lan.dismiss_approval(5);
    assert!(lan.approval_pending());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#Approval hand-off is take-once]]
#[test]
fn parked_approval_is_taken_exactly_once() {
    let mut lan = LanChrome::new();
    assert!(!lan.approval_pending());
    assert!(lan.take_approval().is_none());

    lan.park_approval(request(11));
    assert!(lan.approval_pending());
    assert_eq!(lan.take_approval().map(|d| d.request_id()), Some(11));
    // Taken means gone: the foreground now owns the modal, so a later tick must
    // not raise a second copy of the same prompt.
    assert!(!lan.approval_pending());
    assert!(lan.take_approval().is_none());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#A second request replaces an unraised one]]
#[test]
fn a_second_request_replaces_an_unraised_prompt() {
    let mut lan = LanChrome::new();
    lan.park_approval(request(1));
    lan.park_approval(request(2));
    assert_eq!(lan.take_approval().map(|d| d.request_id()), Some(2));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#Status line reports actionable LAN states]]
#[test]
fn status_line_reports_actionable_lan_states() {
    let mut lan = LanChrome::new();
    // Nothing probed yet: no line at all rather than a misleading "0 peers".
    assert!(lan.status_line().is_none());

    lan.set_env(LanEnvSummary {
        device_id_hex: Some("ab".repeat(32)),
        fingerprint_words: Some("amber timber pistol".to_owned()),
        current_network_addable: false,
        current_network_reason: Some("no default gateway".to_owned()),
    });
    let dormant = lan.status_line().expect("a probed environment always says something");
    assert!(dormant.contains("dormant"), "{dormant}");
    assert!(dormant.contains("no default gateway"), "{dormant}");

    lan.set_env(LanEnvSummary { current_network_addable: true, ..LanEnvSummary::default() });
    lan.set_peers(vec![peer("desk", true), peer("old", false), peer("laptop", true)]);
    assert_eq!(lan.online_peer_count(), 2);
    assert_eq!(lan.peers().len(), 3);
    assert!(lan.status_line().is_none());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#Dial status outranks the environment]]
#[test]
fn dial_status_outranks_the_environment_line() {
    let mut lan = LanChrome::new();
    lan.set_env(LanEnvSummary { current_network_addable: true, ..LanEnvSummary::default() });
    assert_eq!(lan.dial(), LanDialStatus::Idle);

    lan.awaiting_approval();
    assert_eq!(lan.dial(), LanDialStatus::AwaitingApproval);
    assert_eq!(lan.status_line().as_deref(), Some("Waiting for approval on the peer…"));

    lan.settle_dial(LanConnectOutcome::Refused(LanRefusal::Declined));
    assert_eq!(
        lan.dial(),
        LanDialStatus::Settled(LanConnectOutcome::Refused(LanRefusal::Declined))
    );
    let refused = lan.status_line().expect("a refused dial says why");
    assert!(refused.contains("declined"), "{refused}");

    lan.settle_dial(LanConnectOutcome::Accepted);
    assert!(lan.status_line().is_none());
    // No route was named, so the label must not guess.
    assert!(lan.transport_label().is_none());
}

/// Both routes run one dial, so what a window says of it has to name the
/// route: a failed Tailscale dial once read "Local network connection
/// failed". The status bar now identifies either accepted route.
// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#A dial is named for its route]]
#[test]
fn a_dial_is_named_for_the_route_it_took() {
    let mut lan = LanChrome::new();
    lan.begin_dial(PeerTransport::Tailnet);
    lan.settle_dial(LanConnectOutcome::ConnectionFailure);
    assert_eq!(lan.status_line().as_deref(), Some("Tailscale connection failed"));
    // A failed dial is not a transport this window reached anything over.
    assert!(lan.transport_label().is_none());

    lan.settle_dial(LanConnectOutcome::Refused(LanRefusal::Disabled));
    assert_eq!(
        lan.status_line().as_deref(),
        Some("Tailscale connection refused: remote access is off on the peer")
    );
    lan.settle_dial(LanConnectOutcome::Accepted);
    assert_eq!(lan.transport_label(), Some("Tailscale"));

    let mut local = LanChrome::new();
    local.begin_dial(PeerTransport::Lan);
    local.settle_dial(LanConnectOutcome::ConnectionFailure);
    assert_eq!(local.status_line().as_deref(), Some("Local network connection failed"));
    local.settle_dial(LanConnectOutcome::Accepted);
    assert_eq!(local.transport_label(), Some("Local network"));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI LAN chrome#A new dial forgets the last outcome]]
#[test]
fn a_new_dial_forgets_the_outcome_of_the_last_one() {
    let mut lan = LanChrome::new();
    lan.begin_dial(PeerTransport::Tailnet);
    lan.settle_dial(LanConnectOutcome::Accepted);
    assert_eq!(lan.transport_label(), Some("Tailscale"));

    // The redial has not reached its handshake, so it has settled nothing. A
    // failure before then (no route to the host) must not leave the window
    // claiming the route the previous dial was accepted over.
    lan.begin_dial(PeerTransport::Tailnet);
    assert_eq!(lan.dial(), LanDialStatus::Idle);
    assert!(lan.transport_label().is_none());

    // Nor does an old refusal describe the new attempt.
    lan.settle_dial(LanConnectOutcome::Refused(LanRefusal::Declined));
    lan.begin_dial(PeerTransport::Tailnet);
    assert!(lan.status_line().is_none());
}
