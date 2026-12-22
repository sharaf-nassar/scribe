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

async fn greet(server: &mut DuplexStream, window: WindowId, session: &SessionInfo, initial: bool) {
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
