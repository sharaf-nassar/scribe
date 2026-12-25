//! Headless tests for the window-sharing surfaces.
//!
//! Verifies the roster a shared window mirrors, the session-scoped hint and
//! prompt for a phone's control of one session, and what the status bar and
//! tabs say about connected devices.

use scribe_common::config::SharingMode;
use scribe_common::ids::{SessionId, WindowId};
use scribe_common::protocol::{ClientMessage, ParticipantInfo, ShareEndReason};

use super::{
    ControlHint, ControlIntent, HINT_DURATION, ShareChrome, ShareKey, ShareKeyOutcome, ShareState,
    device_presence,
};

fn participant(id: u64, device: &str) -> ParticipantInfo {
    ParticipantInfo { participant_id: id, device_name: device.to_owned(), is_local: false }
}

/// A window this machine shares with one remote laptop.
fn shared_state() -> ShareState {
    let mut owner = participant(1, "this machine");
    owner.is_local = true;
    ShareState {
        window_id: WindowId::new(),
        participants: vec![owner, participant(2, "laptop")],
        mode: SharingMode::FreeForAll,
    }
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#Phone control is session scoped]]
#[test]
fn mobile_control_hint_is_session_scoped_and_reclaim_is_explicit() {
    use scribe_common::protocol::SessionInputHolder;
    let controlled = SessionId::new();
    let untouched = SessionId::new();
    let mut chrome = ShareChrome::new();
    chrome.set_session_controls(
        vec![SessionInputHolder { session_id: controlled, device_name: "phone".into() }],
        &[],
        vec![],
    );
    assert!(chrome.session_is_controlled(controlled));
    assert!(!chrome.session_is_controlled(untouched));
    // Only the controlled session's keys are held back; no session at all
    // passes too.
    for free in [Some(untouched), None] {
        assert_eq!(
            chrome.intercept_session_key(free, ShareKey::Other),
            ShareKeyOutcome::Passthrough
        );
    }
    assert_eq!(
        chrome.intercept_session_key(Some(controlled), ShareKey::Enter),
        ShareKeyOutcome::Suppressed
    );
    assert_eq!(
        chrome.intercept_session_key(Some(controlled), ShareKey::Enter),
        ShareKeyOutcome::Emit(ControlIntent::ReclaimSession { session_id: controlled })
    );
    chrome.set_session_controls(vec![], &[], vec![]);
    assert_eq!(
        chrome.intercept_session_key(Some(controlled), ShareKey::Other),
        ShareKeyOutcome::Passthrough
    );
    assert!(
        matches!(ControlIntent::ReclaimSession { session_id: controlled }.into_message(), ClientMessage::ReclaimSession { session_id } if session_id == controlled)
    );
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#Prompt is modal until answered]]
#[test]
fn a_phones_request_is_modal_until_answered_and_follows_the_inventory() {
    let (asked, other) = (SessionId::new(), SessionId::new());
    let request = scribe_common::protocol::SessionControlRequest {
        session_id: asked,
        request_id: 4,
        device_name: "phone".into(),
    };
    let mut chrome = ShareChrome::new();
    chrome.set_session_controls(vec![], std::slice::from_ref(&request), vec![]);
    assert!(chrome.has_prompt());
    // Every other key is swallowed while the decision is open, whichever
    // session it was aimed at.
    assert_eq!(
        chrome.intercept_session_key(Some(other), ShareKey::Other),
        ShareKeyOutcome::Suppressed
    );
    let decided = |accept| {
        ShareKeyOutcome::Emit(ControlIntent::DecideSession {
            session_id: asked,
            request_id: 4,
            accept,
        })
    };
    assert_eq!(chrome.intercept_session_key(Some(other), ShareKey::Enter), decided(true));
    assert!(!chrome.has_prompt());
    chrome.set_session_controls(vec![], std::slice::from_ref(&request), vec![]);
    assert_eq!(chrome.intercept_session_key(None, ShareKey::Escape), decided(false));
    // A request the phone withdrew, or that lapsed, takes its prompt with it.
    chrome.set_session_controls(vec![], std::slice::from_ref(&request), vec![]);
    chrome.set_session_controls(vec![], &[], vec![]);
    assert!(!chrome.has_prompt());
    assert!(matches!(
        ControlIntent::DecideSession { session_id: asked, request_id: 4, accept: true }
            .into_message(),
        ClientMessage::SessionControlDecision { request_id: 4, accept: true, .. }
    ));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing]]
#[test]
fn fresh_hint_is_not_expired_and_keeps_text() {
    let hint = ControlHint::new(String::from("hello"));
    assert_eq!(hint.text(), "hello");
    assert!(!hint.is_expired());
    assert!(hint.expires_at() > std::time::Instant::now());
    assert!(HINT_DURATION >= std::time::Duration::from_secs(1));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#Roster drives the presence surfaces]]
#[test]
fn roster_drives_presence_and_drains_to_solo() {
    let mut chrome = ShareChrome::new();
    assert!(chrome.presence().is_none());

    chrome.apply_roster(shared_state());
    let presence = chrome.presence().expect("a multi-participant roster raises the badge");
    assert_eq!(presence.participant_count, 2);
    // The owner's own entry is already named "this machine" server-side, so
    // the row does not repeat the marker; a differently named local entry
    // gets it. Everyone types in a shared window, so no row claims control.
    assert_eq!(presence.roster, ["this machine", "laptop"]);
    let mut renamed = shared_state();
    renamed.participants[0].device_name = "desktop".to_owned();
    assert_eq!(renamed.roster_rows()[0].text(), "desktop \u{00B7} this machine");
    // Nothing in a shared window holds keys back.
    assert_eq!(
        chrome.intercept_session_key(Some(SessionId::new()), ShareKey::Other),
        ShareKeyOutcome::Passthrough
    );

    // The share drained back to just the owner: no badge.
    let mut solo = shared_state();
    solo.participants.truncate(1);
    chrome.apply_roster(solo.clone());
    assert!(chrome.presence().is_none());
    assert!(chrome.shared_grid());
    solo.mode = SharingMode::SingleController;
    chrome.apply_roster(solo);
    assert!(!chrome.shared_grid());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#A guest is known by its seat]]
#[test]
fn a_guest_is_the_seat_welcome_named_when_another_machine_owns_the_window() {
    let mut chrome = ShareChrome::new();
    // Seated as the owner's own entry: not a guest. Unshared: never one.
    chrome.set_self_id(Some(1));
    assert!(!chrome.is_guest());
    chrome.apply_roster(shared_state());
    assert!(!chrome.is_guest());
    // Seated as the remote laptop in the same roster: a guest.
    chrome.set_self_id(Some(2));
    assert!(!chrome.shared_grid());
    chrome.apply_roster(shared_state());
    assert!(chrome.is_guest());
    let mut remote_only = shared_state();
    remote_only.participants.remove(0);
    chrome.apply_roster(remote_only);
    assert!(!chrome.is_guest());
    chrome.end(ShareEndReason::OwnerClosed);
    assert!(!chrome.is_guest());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#Ended notice]]
#[test]
fn an_ended_share_leaves_a_transient_notice() {
    let mut chrome = ShareChrome::new();
    chrome.apply_roster(shared_state());
    chrome.end(ShareEndReason::OwnerClosed);
    assert!(chrome.presence().is_none());
    // The notice is transient, not sticky, but has not aged out yet.
    assert!(chrome.hint_deadline().is_some());
    assert!(!chrome.expire_hint());
}

/// The owning machine's client can leave a share that goes on without it. The
/// guest who stays is told, since nothing else on this side shows it; the
/// owning machine is not told that about itself, nor a guest about another.
// @lat: [[test#GPUI Client Headless Suites#GPUI window sharing#Owner's view closing is announced]]
#[test]
fn a_guest_is_told_when_the_owning_machine_leaves_a_share_that_goes_on() {
    let left_with = |self_id, stays: u64| {
        let mut chrome = ShareChrome::new();
        chrome.set_self_id(Some(self_id));
        let both = shared_state();
        let mut after = both.clone();
        after.participants.retain(|seat| seat.participant_id == stays);
        chrome.apply_roster(both);
        assert!(chrome.hint_deadline().is_none());
        chrome.apply_roster(after);
        chrome.hint_deadline().is_some()
    };
    assert!(left_with(2, 2), "the guest was not told");
    assert!(!left_with(1, 1), "the owning machine was told it had left");
}

// @lat: [[test#Test Harness#Mobile Presence]]
#[test]
fn connected_devices_are_named_in_the_band_and_listed_on_hover() {
    use scribe_common::protocol::{SessionDevice, SessionDeviceRole};
    let (agent, shell, elsewhere) = (SessionId::new(), SessionId::new(), SessionId::new());
    let title = |session: SessionId| {
        [(agent, "claude"), (shell, "zsh")]
            .into_iter()
            .find_map(|(id, title)| (id == session).then(|| title.to_owned()))
    };
    let device =
        |name: &str, session_id, role| SessionDevice { device_name: name.into(), session_id, role };
    assert_eq!(device_presence(&[], title), None);
    // One device that only looks is named, in the quiet colour.
    let viewing = [device("Pixel", Some(shell), SessionDeviceRole::Viewing)];
    let presence = device_presence(&viewing, title).unwrap();
    assert_eq!(presence.badge, "Pixel connected");
    assert_eq!(presence.lines, ["Pixel is viewing zsh"]);
    assert!(!presence.controlled);
    // Control of one of this window's sessions leads, with how to end it.
    let mixed = [
        device("Tablet", None, SessionDeviceRole::Viewing),
        device("Pixel", Some(agent), SessionDeviceRole::Controlling),
        device("Spare", Some(shell), SessionDeviceRole::Sharing),
        device("Old", Some(shell), SessionDeviceRole::Requesting),
        device("Far", Some(elsewhere), SessionDeviceRole::Controlling),
    ];
    let held = device_presence(&mixed, title).unwrap();
    assert_eq!(held.badge, "Pixel has control \u{00B7} 4 more");
    assert!(held.controlled);
    assert_eq!(
        held.lines,
        [
            "Tablet is connected",
            "Pixel has control of claude",
            "Spare can type in zsh",
            "Old asks for control of zsh",
            "Far has a session open in another window",
            "Press a key in that session, then Enter, to take it back.",
        ]
    );
    // Control of another window's session is not this window's to end.
    let far = device_presence(&mixed[4..], title).unwrap();
    assert_eq!((far.badge.as_str(), far.controlled), ("Far connected", false));
    assert_eq!(device_presence(&mixed[2..4], title).unwrap().badge, "2 devices connected");

    // A tab marks the device that has its session open, the controller first.
    let mut chrome = ShareChrome::new();
    let both = vec![
        device("Spare", Some(agent), SessionDeviceRole::Viewing),
        device("Pixel", Some(agent), SessionDeviceRole::Controlling),
    ];
    chrome.set_session_controls(vec![], &[], both);
    let marked = chrome.tab_device(agent).unwrap();
    assert_eq!((marked.name.as_str(), marked.controls), ("Pixel", true));
    assert_eq!(chrome.tab_device(shell), None);
    // A reconnect forgets devices until the server lists them again.
    chrome.set_self_id(None);
    assert!(chrome.devices().is_empty());
}
