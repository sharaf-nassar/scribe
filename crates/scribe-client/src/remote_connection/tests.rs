use super::*;
use crate::tests::{listed_session, suspend_test_backend};
use crate::{PeerTransport, ZoomState, outbound_channel};
use scribe_common::framing::{read_message, write_message};
use scribe_common::ids::WindowId;
use scribe_common::protocol::{ClientMessage, ServerMessage, SessionInfo};
use std::sync::{Arc, OnceLock};
use tokio::io::{DuplexStream, duplex};

fn target() -> RemoteTarget {
    RemoteTarget {
        recovery: Recovery::default(),
        peer: OnceLock::new(),
        opening_zoom: ZoomState::default(),
        route: PeerTransport::Lan,
        host: "192.0.2.1".into(),
        port: 46062,
        label: "workstation".into(),
        disconnect: Notify::new(),
    }
}

#[test]
fn remote_retries_are_bounded_and_never_override_policy() {
    let target = target();
    let loss = Failure::Transport("lost".into());
    assert!(settled(&target, &loss, false, 0).is_some());
    assert!(settled(&target, &loss, true, 0).is_none());
    assert!(settled(&target, &loss, true, MAX_RETRIES).is_some());
    assert!(settled(&target, &Failure::Refused(LanRefusal::Busy), true, 1).is_none());
    for reason in [
        LanRefusal::Disabled,
        LanRefusal::Declined,
        LanRefusal::IncompatibleVersion,
        LanRefusal::NotTrustedNetwork,
    ] {
        assert!(settled(&target, &Failure::Refused(reason), true, 1).is_some());
    }
    assert!(settled(&target, &Failure::ChangedPeer, true, 1).is_some());
    assert_eq!(delay(1), Duration::from_millis(500));
    assert_eq!(delay(MAX_RETRIES), Duration::from_secs(15));
}

/// What a table row expects [`next_step`] to decide.
#[derive(Debug, Clone, Copy)]
enum Want {
    Stop,
    Reclaim,
    Retry,
    Cancelled,
    ChangedPeer,
    Refused(LanRefusal),
    Unreachable,
    Local,
}

fn decision(target: &RemoteTarget, want: Want) -> String {
    let peer = || target.label.clone();
    let overlay = match want {
        Want::Stop => return "stop".into(),
        Want::Reclaim => return "reclaim".into(),
        Want::Retry => return "retry".into(),
        Want::Cancelled => ReconnectOverlay::settled_cancelled(peer()),
        Want::ChangedPeer => ReconnectOverlay::changed_peer(peer()),
        Want::Refused(reason) => ReconnectOverlay::settled_refused(peer(), reason),
        Want::Unreachable => ReconnectOverlay::settled_unreachable(peer(), target.route),
        Want::Local => ReconnectOverlay::settled_local(peer()),
    };
    overlay.view().subtitle.unwrap()
}

/// How the attempt ended, the pending reclaim, `established`, the attempt
/// number, and the decision that must follow.
type Row = (Result<LinkEnd, Failure>, Option<bool>, bool, u32, Want);

#[test]
fn the_next_step_follows_from_how_the_attempt_ended() {
    let target = target();
    let lost = || Err(Failure::Transport("lost".into()));
    // `reclaim` is `None` where the request must not even be consulted.
    let rows: Vec<Row> = vec![
        // A closed window ends the supervisor and never spends a reclaim.
        (Ok(LinkEnd::WindowClosed), None, true, 0, Want::Stop),
        (Ok(LinkEnd::SessionsGone), Some(false), true, 0, Want::Stop),
        // A reclaim outranks every ending of a window that still exists.
        (Ok(LinkEnd::SessionsGone), Some(true), true, 0, Want::Reclaim),
        (Ok(LinkEnd::Severed(LanRefusal::Disabled)), Some(true), true, 0, Want::Reclaim),
        (Ok(LinkEnd::RejoinAvailable), Some(true), false, MAX_RETRIES, Want::Reclaim),
        (lost(), Some(true), false, 3, Want::Reclaim),
        (Err(Failure::Cancelled), Some(true), true, 1, Want::Reclaim),
        // A policy sever follows the refusal policy; only a busy host is retried.
        (
            Ok(LinkEnd::Severed(LanRefusal::Disabled)),
            Some(false),
            true,
            0,
            Want::Refused(LanRefusal::Disabled),
        ),
        (Ok(LinkEnd::Severed(LanRefusal::Busy)), Some(false), true, 1, Want::Retry),
        (
            Ok(LinkEnd::Severed(LanRefusal::Busy)),
            Some(false),
            false,
            1,
            Want::Refused(LanRefusal::Busy),
        ),
        (
            Ok(LinkEnd::Severed(LanRefusal::Busy)),
            Some(false),
            true,
            MAX_RETRIES,
            Want::Refused(LanRefusal::Busy),
        ),
        // A released window is rejoined on the retry budget, usable before or not.
        (Ok(LinkEnd::RejoinAvailable), Some(false), true, 0, Want::Retry),
        (Ok(LinkEnd::RejoinAvailable), Some(false), false, 1, Want::Retry),
        (Ok(LinkEnd::RejoinAvailable), Some(false), false, MAX_RETRIES - 1, Want::Retry),
        (Ok(LinkEnd::RejoinAvailable), Some(false), true, MAX_RETRIES, Want::Unreachable),
        (Ok(LinkEnd::RejoinAvailable), Some(false), false, MAX_RETRIES, Want::Unreachable),
        // A lost stream or failed dial retries only for a window that was usable.
        (lost(), Some(false), true, 0, Want::Retry),
        (lost(), Some(false), false, 0, Want::Unreachable),
        (lost(), Some(false), true, MAX_RETRIES, Want::Unreachable),
        // A dial this machine could not start retries like a lost link, and
        // settles on copy that does not blame the peer.
        (Err(Failure::Local("no identity".into())), Some(false), true, 0, Want::Retry),
        (Err(Failure::Local("no identity".into())), Some(false), false, 0, Want::Local),
        (Err(Failure::Local("no identity".into())), Some(false), true, MAX_RETRIES, Want::Local),
        // The user's cancel and a changed host are final whatever came before.
        (Err(Failure::Cancelled), Some(false), true, 1, Want::Cancelled),
        (Err(Failure::ChangedPeer), Some(false), true, 1, Want::ChangedPeer),
        (
            Err(Failure::Refused(LanRefusal::Declined)),
            Some(false),
            true,
            1,
            Want::Refused(LanRefusal::Declined),
        ),
        (Err(Failure::Refused(LanRefusal::Busy)), Some(false), true, 1, Want::Retry),
    ];
    for (result, reclaim, established, attempt, want) in rows {
        let asked = || reclaim.expect("a closed window must not consult the reclaim request");
        let got = match next_step(&target, &result, asked, established, attempt) {
            Step::Stop => "stop".to_owned(),
            Step::Reclaim => "reclaim".to_owned(),
            Step::Retry => "retry".to_owned(),
            Step::Settle(overlay) => overlay.view().subtitle.unwrap(),
        };
        assert_eq!(
            got,
            decision(&target, want),
            "{result:?}, reclaim {reclaim:?}, established {established}, attempt {attempt}"
        );
    }
}

/// The config file that changed is on this machine. Sent over a remote link
/// the announcement only asked the host to re-read its own, and a host now
/// drops it from a peer.
// @lat: [[test#GPUI Client Headless Suites#Config live reload#A remote window keeps its reload to itself]]
#[test]
fn a_remote_window_does_not_announce_its_config_reload_to_the_host() {
    let mut backend = suspend_test_backend();
    crate::announce_config_reload(&backend.shared, &backend.sink);
    assert!(matches!(backend.ipc.out_rx.try_recv(), Some(ClientMessage::ConfigReloaded)));

    backend.shared.remote_target = Some(Arc::new(target()));
    crate::announce_config_reload(&backend.shared, &backend.sink);
    assert!(backend.ipc.out_rx.try_recv().is_none());
}

#[test]
fn a_failed_dial_is_classed_by_whose_failure_it_was() {
    let failure = |kind| Failure::from(LanDialError::new(kind, "why".to_owned()));
    assert!(matches!(failure(LanDialErrorKind::Local), Failure::Local(why) if why == "why"));
    assert!(matches!(failure(LanDialErrorKind::Unreachable), Failure::Transport(_)));
    assert!(matches!(failure(LanDialErrorKind::PeerChanged), Failure::ChangedPeer));
    assert_ne!(decision(&target(), Want::Local), decision(&target(), Want::Unreachable));
}

#[tokio::test]
async fn a_silent_link_times_out_and_a_previous_reply_cannot_rescue_it() {
    let (tx, mut rx) = outbound_channel();
    let sink = IpcSink::new(tx);
    let old = LinkWatch::default();
    old.received_reply();
    let current = LinkWatch::default();
    assert!(current.probe(&sink, Duration::from_millis(1)).await.is_err());
    assert!(matches!(rx.try_recv(), Some(ClientMessage::ListWindows)));
    assert!(rx.try_recv().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_slow_replay_extends_the_probe_but_only_the_reply_releases_it() {
    use tokio::io::AsyncReadExt as _;
    let (tx, _rx) = outbound_channel();
    let sink = IpcSink::new(tx);
    let watch = LinkWatch::default();
    let mut reader = ProgressReader { inner: &[0u8; 8][..], watch: Some(&watch) };
    for reply in [true, false] {
        let probe = watch.probe(&sink, REPLY_TIMEOUT);
        tokio::pin!(probe);
        for _ in 0..if reply { 2 } else { 5 } {
            tokio::select! {
                result = &mut probe => panic!("premature probe completion: {result:?}"),
                () = sleep(Duration::from_secs(15)) => {}
            }
            reader.read_u8().await.unwrap();
        }
        if reply {
            watch.received_reply();
        }
        let result = timeout(Duration::from_secs(6), probe).await.unwrap();
        assert_eq!(result.is_ok(), reply);
    }
}

#[tokio::test]
async fn cancel_during_backoff_prevents_a_late_dial() {
    let mut backend = suspend_test_backend();
    let target = target();
    let dial = async |_: &Shared, _: &RemoteTarget| -> Result<DuplexStream, Failure> {
        panic!("cancelled attempt must not dial")
    };
    let cancel = async {
        while !target.recovery.active() {
            backend.shared.generation.wake.notified().await;
        }
        target.recovery.respond(PickerKey::Escape);
    };
    let (result, ()) = tokio::join!(attempt(&mut backend.ipc, &target, 1, false, &dial), cancel);
    assert!(matches!(result, Err(Failure::Cancelled)));
}

async fn welcome(server: &mut DuplexStream, window: WindowId, initial: bool) {
    let hello = read_message::<ClientMessage, _>(server).await.unwrap();
    assert!(matches!(hello, ClientMessage::Hello { window_id, takeover: false, .. }
        if window_id == (!initial).then_some(window)));
    assert!(matches!(
        read_message::<ClientMessage, _>(server).await.unwrap(),
        ClientMessage::ListSessions
    ));
    write_message(
        server,
        &ServerMessage::Welcome {
            window_id: window,
            other_windows: vec![],
            participant_id: Some(1),
            clipboard_gating: true,
            terminal_images: scribe_common::terminal_images::TerminalImageCapabilities::default(),
            session_controls: false,
            beads_detail: false,
            beads_write: false,
            beads_flow: false,
            pi_provider: false,
            agent_api: false,
            workspace_transfer: false,
            workspace_move: false,
            tab_transfer: false,
        },
    )
    .await
    .unwrap();
}

/// Answer the handshake with one session and read up to the first probe,
/// leaving that probe unanswered.
async fn inventory(
    server: &mut DuplexStream,
    window: WindowId,
    session: &SessionInfo,
    initial: bool,
) {
    welcome(server, window, initial).await;
    write_message(
        server,
        &ServerMessage::SessionList {
            sessions: vec![session.clone()],
            workspaces: vec![],
            workspace_tree: None,
        },
    )
    .await
    .unwrap();
    let mut attached = false;
    loop {
        match read_message::<ClientMessage, _>(server).await.unwrap() {
            ClientMessage::AttachSessions { session_ids, .. } => {
                assert_eq!(session_ids, vec![session.session_id]);
                attached = true;
            }
            ClientMessage::Subscribe { .. } | ClientMessage::Resize { .. } => {}
            ClientMessage::ListWindows => break,
            other => panic!("unexpected frame before recovery: {other:?}"),
        }
    }
    assert!(attached);
}

async fn greet(server: &mut DuplexStream, window: WindowId, session: &SessionInfo, initial: bool) {
    inventory(server, window, session, initial).await;
    write_message(server, &ServerMessage::WindowList { windows: vec![] }).await.unwrap();
}

#[tokio::test]
async fn retry_of_an_unacknowledged_first_shell_uses_the_new_inventory() {
    let mut backend = suspend_test_backend();
    let target = Arc::new(target());
    let window = backend.ipc.window_claim().unwrap();
    backend.ipc.shared.remote_target = Some(Arc::clone(&target));
    backend.ipc.shared.session_list_seen.store(true, Ordering::Release);
    let (client, mut server) = duplex(65536);
    let stream = Mutex::new(Some(client));
    let dial = async |_: &Shared, _: &RemoteTarget| Ok(stream.lock().unwrap().take().unwrap());
    let host = async move {
        welcome(&mut server, window, false).await;
        write_message(
            &mut server,
            &ServerMessage::SessionList {
                sessions: vec![],
                workspaces: vec![],
                workspace_tree: None,
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            read_message::<ClientMessage, _>(&mut server).await.unwrap(),
            ClientMessage::CreateSession { command: None, .. }
        ));
    };
    timeout(Duration::from_secs(2), async {
        let (result, ()) = tokio::join!(attempt(&mut backend.ipc, &target, 0, false, &dial), host);
        assert!(matches!(result, Err(Failure::Transport(_))));
    })
    .await
    .expect("the retry did not launch a shell");
}

async fn stale_owner_released(server: &mut DuplexStream, window: WindowId) {
    welcome(server, window, false).await;
    write_message(
        server,
        &ServerMessage::WindowTakenOver {
            device_name: "workstation".into(),
            login_name: scribe_common::protocol::LegacyLogin,
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        read_message::<ClientMessage, _>(server).await.unwrap(),
        ClientMessage::ListWindows
    ));
    let row = WindowInfo {
        window_id: window,
        session_count: 1,
        connected: false,
        workspace_names: vec![],
        controller: None,
        participants: vec![],
        mode: None,
        participant_count: 0,
    };
    write_message(server, &ServerMessage::WindowList { windows: vec![row] }).await.unwrap();
}

#[tokio::test]
async fn a_dropped_stream_rejoins_the_assigned_window_and_a_sever_stops_retries() {
    let mut backend = suspend_test_backend();
    let target = Arc::new(target());
    backend.ipc.shared.remote_target = Some(Arc::clone(&target));
    backend.ipc.claim = None;
    let (one, mut first) = duplex(65536);
    let (two, mut second) = duplex(65536);
    let (occupied, mut stale) = duplex(65536);
    let streams = Mutex::new([one, occupied, two].into_iter());
    let dial = async |_: &Shared, _: &RemoteTarget| {
        Ok(streams.lock().unwrap().next().expect("unexpected additional dial"))
    };
    let shared = backend.shared;
    let sink = backend.ipc.sink.clone();
    let window = WindowId::new();
    let session = listed_session(scribe_common::ids::SessionId::new(), None);
    let drive = async {
        greet(&mut first, window, &session, true).await;
        while !shared.connected.load(Ordering::Acquire) {
            shared.generation.wake.notified().await;
        }
        shared.clipboard.lock().unwrap().push_job(crate::BridgeJob::Write {
            selection: scribe_common::protocol::ClipboardSelection::Clipboard,
            payload: "old".into(),
        });
        drop(first);
        while !target.recovery.active() {
            shared.generation.wake.notified().await;
        }
        assert!(sink.key_input(session.session_id, b"lost".to_vec(), false).is_err());
        assert!(shared.clipboard.lock().unwrap().drain_jobs().is_empty());
        assert!(!shared.clipboard.lock().unwrap().gating());
        stale_owner_released(&mut stale, window).await;
        greet(&mut second, window, &session, false).await;
        while target.recovery.active() {
            shared.generation.wake.notified().await;
        }
        sink.key_input(session.session_id, b"new".to_vec(), false).unwrap();
        assert!(matches!(read_message::<ClientMessage, _>(&mut second).await.unwrap(),
            ClientMessage::KeyInput { data, .. } if data == b"new"));
        write_message(
            &mut second,
            &ServerMessage::RemoteDisconnect { reason: LanRefusal::Disabled },
        )
        .await
        .unwrap();
        while !target.recovery.active() {
            shared.generation.wake.notified().await;
        }
        assert_eq!(target.recovery.view().unwrap().title, "Disconnected");
        target.recovery.respond(PickerKey::Escape);
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(supervise(&mut backend.ipc, &target, dial), drive);
    })
    .await
    .expect("recovery failed to settle");
}

/// The first link dies after its inventory and before its first probe reply,
/// so the window was never usable. The manual retry is displaced and released
/// on its first window list. That release once travelled as an error string
/// and settled on "Can't reach" for a window that was free.
#[tokio::test]
async fn a_window_released_before_the_link_was_usable_is_rejoined_without_a_second_prompt() {
    let mut backend = suspend_test_backend();
    let target = Arc::new(target());
    backend.ipc.shared.remote_target = Some(Arc::clone(&target));
    let window = backend.ipc.window_claim().unwrap();
    let (one, mut first) = duplex(65536);
    let (occupied, mut stale) = duplex(65536);
    let (two, mut second) = duplex(65536);
    let streams = Mutex::new([one, occupied, two].into_iter());
    let dial = async |_: &Shared, _: &RemoteTarget| {
        Ok(streams.lock().unwrap().next().expect("unexpected additional dial"))
    };
    let shared = backend.shared;
    let session = listed_session(scribe_common::ids::SessionId::new(), None);
    let settled = async || {
        while target.recovery.view().is_none_or(|view| view.title != "Disconnected") {
            shared.generation.wake.notified().await;
        }
    };
    let drive = async {
        inventory(&mut first, window, &session, false).await;
        drop(first);
        settled().await;
        assert!(!shared.connected.load(Ordering::Acquire));
        target.recovery.respond(PickerKey::Enter);
        stale_owner_released(&mut stale, window).await;
        // No second Enter: the supervisor has to dial again on its own.
        greet(&mut second, window, &session, false).await;
        while target.recovery.active() {
            shared.generation.wake.notified().await;
        }
        write_message(
            &mut second,
            &ServerMessage::RemoteDisconnect { reason: LanRefusal::Disabled },
        )
        .await
        .unwrap();
        settled().await;
        target.recovery.respond(PickerKey::Escape);
    };
    timeout(Duration::from_secs(10), async {
        tokio::join!(supervise(&mut backend.ipc, &target, dial), drive);
    })
    .await
    .expect("the released window was not rejoined");
}
