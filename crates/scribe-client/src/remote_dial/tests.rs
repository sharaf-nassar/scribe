//! Dial-target tests for the dial hooks.
//!
//! The parser tests cover the `SCRIBE_REMOTE_DIAL` / `SCRIBE_LAN_DIAL` /
//! `SCRIBE_REMOTE_WINDOW` plumbing-hook grammar without mutating process env.

use scribe_common::ids::WindowId;

use super::{flag_is_set, parse_dial_target, parse_window_target};

// @lat: [[test#GPUI Client Headless Suites#GPUI remote handshake]]
#[test]
fn dial_target_grammar() {
    assert_eq!(parse_dial_target("  ", 46061), None);
    assert_eq!(parse_dial_target("host", 46061), Some(("host".to_owned(), 46061)));
    assert_eq!(parse_dial_target("host:1234", 46061), Some(("host".to_owned(), 1234)));
    // Bad port falls back to the default.
    assert_eq!(parse_dial_target("host:bad", 46061), Some(("host".to_owned(), 46061)));
    // Bare IPv6 literal keeps its colons and dials on the default port.
    assert_eq!(parse_dial_target("::1", 46061), Some(("::1".to_owned(), 46061)));
}

// @lat: [[test#GPUI Client Headless Suites#GPUI remote handshake]]
#[test]
fn window_target_and_takeover_flag_grammar() {
    assert_eq!(parse_window_target("  "), None);
    assert_eq!(parse_window_target("not-a-uuid"), None);
    let id = WindowId::new();
    assert_eq!(parse_window_target(&id.to_full_string()), Some(id));

    assert!(flag_is_set("1"));
    assert!(flag_is_set(" true "));
    assert!(flag_is_set("TRUE"));
    assert!(!flag_is_set("0"));
    assert!(!flag_is_set(""));
}
