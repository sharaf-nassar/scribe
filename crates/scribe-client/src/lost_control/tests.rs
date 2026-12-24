//! Headless tests for the ported displaced-client "lost control" state.
//!
//! Verifies the banner headline copy and the Enter-only reclaim gate that keeps
//! every other key suppressed while the frozen frame is shown.

use scribe_common::protocol::ShareEndReason;

use super::{LostControlState, ReclaimKey};

// @lat: [[test#GPUI Client Headless Suites#GPUI lost control banner]]
#[test]
fn headline_names_the_controller() {
    let state = LostControlState::new("workstation".to_owned());
    assert_eq!(state.headline(), "Controlled by workstation");
    assert!(!state.hint().is_empty());
}

/// Nobody controls a window its owner closed or left, so the banner must not
/// name a controller, and what Enter does depends on whether there is still a
/// window to come back to.
// @lat: [[test#GPUI Client Headless Suites#GPUI lost control banner]]
#[test]
fn a_window_lost_with_its_share_says_why_and_what_enter_does() {
    let lost = |reason| LostControlState::after_share("workstation".to_owned(), Some(reason));

    let left = lost(ShareEndReason::OwnerClosed);
    assert!(left.headline().contains("the owner closed the window"), "{}", left.headline());
    assert!(left.hint().contains("still running") && !left.window_is_gone());

    let gone = lost(ShareEndReason::WindowClosed);
    assert!(gone.headline().contains("closed on workstation"), "{}", gone.headline());
    // The host moved its last workspace elsewhere or killed it, and does not
    // say which: nothing may be claimed about its sessions.
    assert!(gone.hint().contains("close it here") && !gone.hint().contains("session"));
    assert!(gone.window_is_gone());

    // The owner took sole control: it is there, and can be taken back from.
    let taken = lost(ShareEndReason::ModeChangedToSingleController);
    assert_eq!(taken.headline(), "Controlled by workstation");
    assert_eq!(taken.hint(), LostControlState::new("x".to_owned()).hint());
    assert!(!taken.window_is_gone());
}

// @lat: [[test#GPUI Client Headless Suites#GPUI lost control banner]]
#[test]
fn only_enter_reclaims_control() {
    assert!(LostControlState::reclaim_requested(ReclaimKey::Enter));
    assert!(!LostControlState::reclaim_requested(ReclaimKey::Other));
    // The live key path lowers a GPUI keystroke name here, so the same
    // Enter-only rule has to survive that translation.
    assert_eq!(ReclaimKey::from_keystroke("enter"), ReclaimKey::Enter);
    assert_eq!(ReclaimKey::from_keystroke("escape"), ReclaimKey::Other);
    assert_eq!(ReclaimKey::from_keystroke("q"), ReclaimKey::Other);
}
