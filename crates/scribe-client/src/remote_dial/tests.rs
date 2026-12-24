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

// @lat: [[test#GPUI Client Headless Suites#Remote windows reopen after an update]]
#[test]
fn reopen_env_keeps_only_a_remote_windows_dial_variables() {
    let id = "00000000-0000-0000-0000-000000000001";
    let window = format!("SCRIBE_REMOTE_WINDOW={id}");
    assert_eq!(
        super::reopen_env([
            "PATH=/usr/bin",
            "SCRIBE_LAN_DIAL=host:46062",
            window.as_str(),
            "SCRIBE_REMOTE_TAKEOVER=1",
            "LD_PRELOAD=/tmp/evil.so",
        ]),
        Some(vec![
            ("SCRIBE_LAN_DIAL".to_owned(), "host:46062".to_owned()),
            ("SCRIBE_REMOTE_WINDOW".to_owned(), id.to_owned()),
        ])
    );
    // A local client has no dial target, so it is never reopened as remote.
    assert_eq!(super::reopen_env(["PATH=/usr/bin", window.as_str(), "SCRIBE_REMOTE_ZOOM=2"]), None);
}

// @lat: [[test#GPUI Client Headless Suites#Remote windows reopen after an update]]
#[test]
fn a_postinst_record_reopens_the_window_it_names() {
    // The same file tests/install/postinst-regressions.sh requires `postinst`
    // to write for a process launched with these variables.
    let record = include_str!("../../../../tests/install/fixtures/remote-reopen-record");
    assert_eq!(
        super::reopen_env(record.lines()),
        Some(vec![
            ("SCRIBE_LAN_DIAL".to_owned(), "peer:46062".to_owned()),
            ("SCRIBE_REMOTE_NAME".to_owned(), "desk".to_owned()),
            ("SCRIBE_REMOTE_WINDOW".to_owned(), "00000000-0000-0000-0000-000000000001".to_owned()),
        ])
    );
}

// @lat: [[test#GPUI Client Headless Suites#Remote windows reopen after an update]]
#[test]
fn reopen_records_are_claimed_once() {
    let dir = std::env::temp_dir().join(format!("scribe-remote-reopen-{}", std::process::id()));
    let windows = vec![
        vec![("SCRIBE_REMOTE_DIAL".to_owned(), "peer.ts.net".to_owned())],
        vec![
            ("SCRIBE_LAN_DIAL".to_owned(), "10.0.0.2:46062".to_owned()),
            ("SCRIBE_REMOTE_NAME".to_owned(), "desk".to_owned()),
        ],
    ];
    super::save_reopen_records(&dir, &windows).expect("records are written");
    // The Debian postinst writes the same shape, plus files for local clients.
    std::fs::write(dir.join("local"), "SCRIBE_REMOTE_ZOOM=1\n").expect("fixture is written");

    let mut claimed = super::take_reopen_records(&dir);
    claimed.sort();
    assert_eq!(claimed, {
        let mut expected = windows;
        expected.sort();
        expected
    });
    assert!(super::take_reopen_records(&dir).is_empty(), "a second launch reopens nothing");
}
