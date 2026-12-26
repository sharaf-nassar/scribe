use super::*;
use scribe_remote_core::{
    bootstrap::{Hello, Offer, Preamble},
    framing::{self, REQUEST_LIMIT, RESPONSE_LIMIT},
    session::{Refusal, Request, Response},
};
use tokio::io::DuplexStream;

// Test-only fixture pins never enter the production listener configuration.
struct FixturePhones;
impl crate::lan::tls::DevicePins for FixturePhones {
    fn is_pinned(&self, _peer: &crate::lan::tls::DeviceId) -> bool {
        true
    }
}

/// A raw fixture slave captures input without a shell, echo or signal delivery.
fn raw_slave(fixture: &TransferFixture) -> scribe_pty::async_fd::AsyncPtyFd {
    let fd = fixture.slaves.first().unwrap().try_clone().unwrap();
    let mut attributes = rustix::termios::tcgetattr(&fd).unwrap();
    attributes.make_raw();
    rustix::termios::tcsetattr(&fd, rustix::termios::OptionalActions::Now, &attributes).unwrap();
    scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap()
}

/// Seed the fixture session: desktop opt-in, title, two text lines, a green
/// classic image and a blue Unicode-placeholder image. The latter two prove
/// real pixel transport and both placement paint paths on the phone.
async fn seed_device_session(
    fixture: &TransferFixture,
    slave: &mut scribe_pty::async_fd::AsyncPtyFd,
) {
    {
        let mut shares = fixture.server.window_shares.write().await;
        shares
            .get_mut(&fixture.source_window)
            .unwrap()
            .participant_for_writer_mut(&fixture.writer)
            .unwrap()
            .session_controls = SessionControlSupport::Supported;
    }
    let (images, term) = {
        let mut sessions = fixture.server.live_sessions.write().await;
        let session = sessions.get_mut(&fixture.left_session).unwrap();
        session.meta.title = Some("Mobile fixture".into());
        let mut sharing = lock_image_sharing(&session.handles.image_sharing);
        sharing.set_master_enabled(true);
        sharing.latch(TerminalImageCapabilities::V1);
        (Arc::clone(&session.handles.terminal_images), Arc::clone(&session.handles.term))
    };
    {
        let mut terminal = term.lock().await;
        let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
        parser.advance(
            &mut *terminal,
            b"Scribe mobile live fixture\r\nAuthenticated session observation\r\n",
        );
    }
    slave
        .write_all(b"\x1b[3;1H\x1b_Ga=T,f=24,s=2,v=2,i=5,c=4,r=2;AP8AAP8AAP8AAP8A\x1b\\\r\n")
        .await
        .unwrap();
    let placeholder = "\x1b[6;1H\x1b_Ga=T,U=1,f=24,s=2,v=1,i=6,c=2,r=1;AAD/AAD/\x1b\\\x1b[38;5;6m\u{10eeee}\u{0305}\u{0305}\u{10eeee}\u{0305}\u{030d}\x1b[39m\r\n";
    slave.write_all(placeholder.as_bytes()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while images.lock().await.state().placement_count != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// Read one ESC-terminated reply from the application side of the PTY.
async fn read_reply(slave: &mut scribe_pty::async_fd::AsyncPtyFd) -> Vec<u8> {
    let mut reply = Vec::new();
    while !reply.ends_with(b"\x1b\\") {
        let mut byte = [0; 1];
        tokio::io::AsyncReadExt::read_exact(slave, &mut byte).await.unwrap();
        reply.push(byte[0]);
    }
    reply
}

/// Collect every byte the phone connections write until `stopped`, plus a
/// short drain for what the last connection wrote just before it closed.
async fn collect_soak_input(
    slave: &mut scribe_pty::async_fd::AsyncPtyFd,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buffer = [0; 256];
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            read = tokio::io::AsyncReadExt::read(slave, &mut buffer) => {
                collected.extend_from_slice(&buffer[..read.unwrap()]);
            }
        }
    }
    let drain = std::time::Duration::from_millis(500);
    while let Ok(Ok(read)) =
        tokio::time::timeout(drain, tokio::io::AsyncReadExt::read(slave, &mut buffer)).await
    {
        if read == 0 {
            break;
        }
        collected.extend_from_slice(&buffer[..read]);
    }
    collected
}

/// Echo every input byte back as terminal output until `stopped`, so the
/// latency test can time a key stroke to its painted echo. Ctrl+B is answered
/// with a second of scrolling coloured lines for frame timing.
async fn echo_input(
    slave: &mut scribe_pty::async_fd::AsyncPtyFd,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
) {
    let mut buffer = [0; 256];
    loop {
        let read = tokio::select! {
            _ = &mut stopped => return,
            read = tokio::io::AsyncReadExt::read(slave, &mut buffer) => read.unwrap(),
        };
        let Some(bytes) = buffer.get(..read) else { return };
        if !bytes.contains(&2) {
            slave.write_all(bytes).await.unwrap();
            continue;
        }
        for line in 0..200 {
            let text = format!("\x1b[3{}m{line:03} {}\x1b[39m\r\n", line % 8, "scroll ".repeat(10));
            slave.write_all(text.as_bytes()).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
}

/// What the application side of the fixture PTY does with phone input.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceMode {
    /// Answer one exact control exchange.
    Control,
    /// Count one marker per reconnect.
    Soak,
    /// Echo input for latency and frame measurement.
    Echo,
}

/// The application side of the fixture PTY: consume the two Kitty replies the
/// seed owes, then count soak markers, echo input or answer one control exchange.
async fn device_application(
    mut slave: scribe_pty::async_fd::AsyncPtyFd,
    mode: DeviceMode,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> Vec<u8> {
    tokio::time::timeout(std::time::Duration::from_mins(30), async {
        assert_eq!(read_reply(&mut slave).await, b"\x1b_Gi=5;OK\x1b\\");
        assert_eq!(read_reply(&mut slave).await, b"\x1b_Gi=6;OK\x1b\\");
        if mode == DeviceMode::Soak {
            return collect_soak_input(&mut slave, stopped).await;
        }
        if mode == DeviceMode::Echo {
            echo_input(&mut slave, stopped).await;
            return Vec::new();
        }
        // Committed text with Enter, the Ctrl+C key, a latched Ctrl+D, two
        // hardware characters, a hardware arrow and a two-line paste, in order.
        let mut bytes = [0; 20];
        tokio::io::AsyncReadExt::read_exact(&mut slave, &mut bytes).await.unwrap();
        assert_eq!(&bytes, b"phone\r\x03\x04ab\x1b[Aone\ntwo");
        slave.write_all(b"\r\nMobile input accepted\r\n").await.unwrap();
        Vec::new()
    })
    .await
    .unwrap()
}

/// Bind the loopback listener, publish its metadata for the driver, and return
/// the accept context the production remote handler needs.
async fn device_listener(fixture: &TransferFixture) -> (TcpListener, RemoteAccept) {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    let host = scribe_remote_core::client::generate_credential().unwrap();
    let host_id =
        crate::lan::tls::device_id_from_cert(&CertificateDer::from(host.certificate.clone()))
            .unwrap();
    // Loopback unless a run deliberately names an address of this machine,
    // so a phone can be measured over Wi-Fi, or reach the fixture over
    // Tailscale, instead of through an adb tunnel.
    let bind = std::env::var("SCRIBE_MOBILE_BIND").unwrap_or_else(|_| "127.0.0.1".into());
    // Bound to a Tailscale address, the fixture is the Tailscale listener.
    let transport = if bind.parse().is_ok_and(scribe_remote_core::client::is_tailnet_address) {
        Transport::Tailnet
    } else {
        Transport::Lan
    };
    let control = RemoteControl::in_memory();
    control.transport_control(transport).enabled.store(true, Ordering::SeqCst);
    let accept = RemoteAccept {
        transport,
        server: fixture.server.clone(),
        control: Arc::clone(&control),
        networks: Arc::clone(&control.trusted_networks),
        lan_tls: Arc::new(LanTls::new(
            vec![CertificateDer::from(host.certificate)],
            PrivatePkcs8KeyDer::from(host.private_key).into(),
            Arc::new(FixturePhones),
        )),
    };
    let listener = TcpListener::bind((bind.as_str(), 0)).await.unwrap();
    let metadata = serde_json::json!({
        "port": listener.local_addr().unwrap().port(),
        "fingerprint": scribe_remote_core::client::hex_id(&host_id),
        "session_id": fixture.left_session.to_full_string(),
    });
    let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../test-output/mobile-device-peer.json");
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    let temporary = output.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec(&metadata).unwrap()).unwrap();
    std::fs::rename(temporary, &output).unwrap();
    (listener, accept)
}

/// An explicit device-test fixture, never started by the ordinary test suite.
/// Serves only two in-memory PTYs on loopback, with no user shells or trust
/// writes. `SCRIBE_MOBILE_SOAK=N` switches to the reconnect soak: the driver
/// reconnects N times and sends one marker per connection; the fixture counts
/// every byte that actually reached the PTY. `SCRIBE_MOBILE_ECHO` instead echoes
/// input across one extra connection for the latency measurement.
/// `SCRIBE_MOBILE_SHARE` makes the host share its sessions, so the same flows
/// type without a lease.
#[tokio::test]
#[ignore = "requires the Android integration-test driver"]
async fn mobile_device_fixture() {
    let fixture = transfer_fixture([None, None]).await;
    if std::env::var_os("SCRIBE_MOBILE_SHARE").is_some() {
        fixture.server.remote_control.sharing.lock().unwrap().mode =
            scribe_config::SharingMode::FreeForAll;
    }
    let mut slave = raw_slave(&fixture);
    seed_device_session(&fixture, &mut slave).await;
    let soak: Option<usize> =
        std::env::var("SCRIBE_MOBILE_SOAK").ok().and_then(|value| value.parse().ok());
    let mode = if soak.is_some() {
        DeviceMode::Soak
    } else if std::env::var_os("SCRIBE_MOBILE_ECHO").is_some() {
        DeviceMode::Echo
    } else {
        DeviceMode::Control
    };
    let (stop_input, stopped) = tokio::sync::oneshot::channel::<()>();
    let application = tokio::spawn(device_application(slave, mode, stopped));
    let (listener, accept) = device_listener(&fixture).await;
    // First TLS connection discovers the host key and closes; every later one
    // verifies that pin and uses the ordinary authenticated LAN handler.
    let reconnects = if mode == DeviceMode::Echo { 2 } else { soak.unwrap_or(1) };
    for _ in 0..=reconnects {
        // How long the phone has to connect. Where the app is built only
        // once the fixture's address is known, that build comes out of this.
        let minutes = std::env::var("SCRIBE_MOBILE_WAIT_MINUTES")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3);
        let wait = std::time::Duration::from_mins(minutes);
        let (socket, address) =
            tokio::time::timeout(wait, listener.accept()).await.unwrap().unwrap();
        // As the production accept loop does; without it back-to-back replies
        // wait about 40 ms on Nagle and inflate every latency figure.
        socket.set_nodelay(true).unwrap();
        tokio::time::timeout(wait, handle_remote_client(socket, address, accept.clone()))
            .await
            .unwrap();
    }
    drop(stop_input);
    let collected = application.await.unwrap();
    if let Some(count) = soak {
        // Exactly one marker per connection, in order, and nothing else.
        let expected: Vec<u8> =
            (0..count).flat_map(|index| format!("r{index}\r").into_bytes()).collect();
        assert_eq!(String::from_utf8_lossy(&collected), String::from_utf8_lossy(&expected));
    }
    let sessions = fixture.server.live_sessions.read().await;
    assert_eq!(sessions.len(), 2);
    assert!(crate::session_control::permits_legacy(
        &sessions.get(&fixture.left_session).unwrap().handles.input_authority
    ));
    assert_eq!(fixture.server.window_shares.read().await.len(), 1);
}

#[tokio::test]
async fn queued_desktop_input_rechecks_authority_at_the_pty_write_boundary() {
    use std::io::Read as _;
    let fixture = transfer_fixture([None, None]).await;
    let (socket, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    peer.set_nonblocking(true).unwrap();
    let fd: std::os::fd::OwnedFd = socket.into();
    let (_, output) = tokio::io::split(scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap());
    let writer = Arc::new(Mutex::new(output));
    let (authority, handoff) = {
        let mut sessions = fixture.server.live_sessions.write().await;
        let session = sessions.get_mut(&fixture.left_session).unwrap();
        session.handles.pty_write = Arc::clone(&writer);
        session.meta.ai_state = Some(AiProcessState::new(AiState::WaitingForInput));
        (Arc::clone(&session.handles.input_authority), Arc::clone(&session.handles.input_handoff))
    };
    let held = handoff.lock().await;
    let sessions = Arc::clone(&fixture.server.live_sessions);
    let sender = Arc::clone(&fixture.writer);
    let target = fixture.left_session;
    let queued = tokio::spawn(async move {
        handle_key_input(target, (b"stale command\r", None), true, &sessions, &sender).await;
    });
    // Attention dismissal proves the first authorization check already passed.
    let attention_cleared = async {
        while fixture
            .server
            .live_sessions
            .read()
            .await
            .get(&target)
            .unwrap()
            .meta
            .ai_state
            .is_some()
        {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), attention_cleared).await.unwrap();
    {
        let _write = writer.lock().await;
        authority
            .lock()
            .unwrap()
            .claim(
                crate::session_control::ConnectionId(1),
                "phone".into(),
                std::time::Instant::now(),
            )
            .unwrap();
    }
    // A full claim/release cycle must not revive the old queued input either.
    authority.lock().unwrap().revoke();
    drop(held);
    queued.await.unwrap();
    let error = peer.read(&mut [0u8; 32]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    {
        let _handoff = handoff.lock().await;
        let _write = writer.lock().await;
        authority.lock().unwrap().revoke();
    }
    handle_key_input(target, (b"ok", None), false, &fixture.server.live_sessions, &fixture.writer)
        .await;
    let mut bytes = [0u8; 2];
    peer.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"ok");
}

#[tokio::test]
async fn desktop_session_control_opt_in_and_reclaim_are_window_scoped() {
    let mut fixture = transfer_fixture([None, None]).await;
    let (writer, authority) = {
        let sessions = fixture.server.live_sessions.read().await;
        let session = sessions.get(&fixture.left_session).unwrap();
        (Arc::clone(&session.handles.pty_write), Arc::clone(&session.handles.input_authority))
    };
    let phone = crate::session_control::ConnectionId(1);
    let epoch = {
        let _guard = writer.lock().await;
        authority.lock().unwrap().claim(phone, "phone".into(), std::time::Instant::now()).unwrap()
    };
    let mut context = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.writer,
        window_id: fixture.source_window,
        is_remote: false,
    };
    dispatch_message(ClientMessage::SessionControlsReady, &mut context).await;
    let notice: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
    assert!(
        matches!(notice, ServerMessage::SessionControls { holders, .. } if holders.len() == 1 && holders.first().unwrap().session_id == fixture.left_session)
    );
    fixture
        .server
        .workspace_manager
        .write()
        .await
        .assign_session_to_window(WindowId::new(), fixture.left_session);
    dispatch_message(
        ClientMessage::ReclaimSession { session_id: fixture.left_session },
        &mut context,
    )
    .await;
    assert!(authority.lock().unwrap().permits(Some((phone, epoch)), std::time::Instant::now()));
    fixture
        .server
        .workspace_manager
        .write()
        .await
        .assign_session_to_window(fixture.source_window, fixture.left_session);
    dispatch_message(
        ClientMessage::ReclaimSession { session_id: fixture.left_session },
        &mut context,
    )
    .await;
    let cleared: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
    assert!(
        matches!(cleared, ServerMessage::SessionControls { holders, .. } if holders.is_empty())
    );
    assert!(crate::session_control::permits_legacy(&authority));
}

#[tokio::test]
async fn desktop_paste_holds_handoff_barrier_through_the_closing_marker() {
    use std::io::Read as _;
    let fixture = transfer_fixture([None, None]).await;
    let (socket, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    peer.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    let fd: std::os::fd::OwnedFd = socket.into();
    let (_, output) = tokio::io::split(scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap());
    let writer = Arc::new(Mutex::new(output));
    let (handoff, term) = {
        let mut sessions = fixture.server.live_sessions.write().await;
        let session = sessions.get_mut(&fixture.left_session).unwrap();
        session.handles.pty_write = Arc::clone(&writer);
        (Arc::clone(&session.handles.input_handoff), Arc::clone(&session.handles.term))
    };
    {
        let mut terminal = term.lock().await;
        let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
        parser.advance(&mut *terminal, b"\x1b[?2004h");
    }
    let held = writer.lock().await;
    let server = fixture.server.clone();
    let origin = Arc::clone(&fixture.writer);
    let window_id = fixture.source_window;
    let session_id = fixture.left_session;
    let text = "é".repeat(3000);
    let expected = format!("\x1b[200~{text}\x1b[201~").into_bytes();
    let paste = tokio::spawn(async move {
        let mut context =
            ClientDispatchContext { server: &server, writer: &origin, window_id, is_remote: false };
        dispatch_message(
            ClientMessage::PasteInput { session_id, text, generation: None },
            &mut context,
        )
        .await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while handoff.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(handoff.try_lock().is_err(), "handoff cannot cut an admitted paste");
    let received = tokio::task::spawn_blocking(move || {
        let mut bytes = vec![0; expected.len()];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, expected);
    });
    drop(held);
    paste.await.unwrap();
    received.await.unwrap();
    assert!(handoff.try_lock().is_ok(), "closing marker releases the barrier");
}

struct ApprovedPhone(crate::lan::tls::DeviceId);
impl crate::lan::tls::DevicePins for ApprovedPhone {
    fn is_pinned(&self, peer: &crate::lan::tls::DeviceId) -> bool {
        &self.0 == peer
    }
}

/// A phone approved once, attached through the production handler on
/// `transport` with the real client, and the handles a test severs it by.
struct AttachedPhone {
    fixture: TransferFixture,
    control: Arc<RemoteControl>,
    phone_id: crate::lan::tls::DeviceId,
    viewer: scribe_remote_core::client::Observer,
    worker: tokio::task::JoinHandle<()>,
}

async fn attached_phone(transport: Transport) -> AttachedPhone {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use scribe_remote_core::client::{Observer, generate_credential};
    let fixture = transfer_fixture([None, None]).await;
    let host = generate_credential().unwrap();
    let phone = generate_credential().unwrap();
    let host_id =
        crate::lan::tls::device_id_from_cert(&CertificateDer::from(host.certificate.clone()))
            .unwrap();
    let phone_id =
        crate::lan::tls::device_id_from_cert(&CertificateDer::from(phone.certificate.clone()))
            .unwrap();
    let control = RemoteControl::in_memory();
    control.transport_control(transport).enabled.store(true, Ordering::SeqCst);
    let accept = RemoteAccept {
        transport,
        server: fixture.server.clone(),
        control: Arc::clone(&control),
        networks: Arc::clone(&control.trusted_networks),
        lan_tls: Arc::new(LanTls::new(
            vec![CertificateDer::from(host.certificate)],
            PrivatePkcs8KeyDer::from(host.private_key).into(),
            Arc::new(ApprovedPhone(phone_id)),
        )),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let worker = tokio::spawn(async move {
        let (socket, peer) = listener.accept().await.unwrap();
        handle_remote_client(socket, peer, accept).await;
    });
    let mut viewer = Observer::lan(address, phone, Some(host_id), "Pixel 9").await.unwrap();
    assert_eq!(viewer.sessions().await.unwrap().len(), 2);
    viewer.attach(fixture.left_session.to_full_string()).await.unwrap();
    let frame = viewer.frame(0, false).await.unwrap();
    assert_eq!((frame.columns, frame.rows), (80, 24));
    AttachedPhone { fixture, control, phone_id, viewer, worker }
}

impl AttachedPhone {
    /// The connection is gone, the host's sessions are not, and the slot it
    /// held on `transport` is free again.
    async fn assert_severed(mut self, transport: Transport, cap: usize, expected: Refusal) {
        tokio::time::timeout(std::time::Duration::from_secs(3), self.worker)
            .await
            .unwrap()
            .unwrap();
        let result = self.viewer.frame(0, false).await;
        assert!(
            matches!(
                result,
                Err(scribe_remote_core::client::ClientError::Shutdown(reason)) if reason == expected
            ),
            "{result:?}"
        );
        assert_eq!(self.fixture.server.live_sessions.read().await.len(), 2);
        assert_eq!(self.fixture.server.window_shares.read().await.len(), 1);
        let control = self.control.transport_control(transport);
        assert_eq!(control.conn_limit.available_permits(), cap);
    }
}

#[tokio::test]
async fn desktop_tls_delivers_the_last_frame_after_backpressure_without_another_write() {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    let endpoint = || {
        let identity = scribe_remote_core::client::generate_credential().unwrap();
        LanTls::new(
            vec![CertificateDer::from(identity.certificate)],
            PrivatePkcs8KeyDer::from(identity.private_key).into(),
            Arc::new(FixturePhones),
        )
    };
    let (host, guest) = (endpoint(), endpoint());
    let (a, b) = tokio::io::duplex(4096);
    let (accepted, connected) = tokio::join!(host.accept(a), guest.connect(b));
    let (mut server, _) = accepted.unwrap();
    let (mut client, _) = connected.unwrap();
    let msg = ServerMessage::PtyOutput { session_id: SessionId::new(), data: vec![255; 32768] };
    let send = write_server_message(&mut server, &msg, true);
    let recv = read_message::<ServerMessage, _>(&mut client);
    let (write_result, received) = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::join!(biased; send, recv)
    })
    .await
    .expect("the reader must not need another frame to finish this one");
    write_result.unwrap();
    assert!(
        matches!(received.unwrap(), ServerMessage::PtyOutput { data, .. } if data == vec![255; 32768])
    );
}

#[tokio::test]
async fn silent_tcp_peer_cannot_hold_a_tls_handshake_slot() {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    let fixture = transfer_fixture([None, None]).await;
    let host = scribe_remote_core::client::generate_credential().unwrap();
    let control = RemoteControl::in_memory();
    let accept = RemoteAccept {
        transport: Transport::Lan,
        server: fixture.server.clone(),
        control: Arc::clone(&control),
        networks: Arc::clone(&control.trusted_networks),
        lan_tls: Arc::new(LanTls::new(
            vec![CertificateDer::from(host.certificate)],
            PrivatePkcs8KeyDer::from(host.private_key).into(),
            Arc::new(FixturePhones),
        )),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let _silent = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
    let (socket, addr) = listener.accept().await.unwrap();
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    tokio::time::timeout(REMOTE_HANDSHAKE_TIMEOUT * 2, handle_remote_client(socket, addr, accept))
        .await
        .expect("a silent TLS client must time out");
    assert!(started.elapsed() >= REMOTE_HANDSHAKE_TIMEOUT);
}

#[tokio::test]
async fn authenticated_lan_observer_uses_real_client_and_honors_sever() {
    let phone = attached_phone(Transport::Lan).await;
    assert_eq!(phone.control.sever_all_connections(Transport::Lan, Refusal::Disabled).await, 1);
    phone.assert_severed(Transport::Lan, LAN_CONNECTION_CAP, Refusal::Disabled).await;
}

/// A network that is not trusted right now, which is also what an unreadable
/// one looks like, has not ended the phone's approval: it may dial again.
// @lat: [[test#Test Harness#Mobile Session Observer]]
#[tokio::test]
async fn losing_the_trusted_network_is_not_told_to_the_phone_as_a_disable() {
    let phone = attached_phone(Transport::Lan).await;
    let sup = RemoteSupervise {
        networks: &phone.control.trusted_networks,
        server: &phone.fixture.server,
    };
    let target = LanTarget { port: 0, trusted: false, addrs: Vec::new() };
    let mut state = RemoteListenerState::new(Transport::Lan);
    phone.control.bind_lan(&mut state, target, &mut RemoteRuntime::default(), sup).await;
    phone.assert_severed(Transport::Lan, LAN_CONNECTION_CAP, Refusal::NotReady).await;
}

/// Tailscale is a route to the same handler: the phone approved for the local
/// network attaches over it with the same key and no second approval. Turning
/// the local network off leaves it connected, and revoking the device does
/// not, which a revoke that looked only at the local network would not do.
// @lat: [[test#Test Harness#Mobile Session Observer]]
#[tokio::test]
async fn an_approved_phone_attaches_over_tailscale_and_a_revoke_reaches_it() {
    let phone = attached_phone(Transport::Tailnet).await;
    assert_eq!(phone.control.sever_all_connections(Transport::Lan, Refusal::Disabled).await, 0);
    assert_eq!(
        phone.control.sever_device_connections(&phone.phone_id, Refusal::AccessRevoked).await,
        1
    );
    phone.assert_severed(Transport::Tailnet, REMOTE_CONNECTION_CAP, Refusal::AccessRevoked).await;
}

/// A pin the test can withdraw, standing in for the trusted-device store.
/// It counts how often it is asked so the test can tell the host's handshake
/// has classified the phone before the pin goes away.
struct RevocablePhone {
    pinned: std::sync::atomic::AtomicBool,
    asked: std::sync::atomic::AtomicUsize,
}
impl crate::lan::tls::DevicePins for RevocablePhone {
    fn is_pinned(&self, _peer: &crate::lan::tls::DeviceId) -> bool {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.pinned.load(Ordering::SeqCst)
    }
}

/// A device that finished its TLS handshake while pinned and is then revoked
/// before it sends its preamble sits in no sever registry, so the revoke
/// cannot reach it. Admission asks the pin set again: the device is refused
/// and holds no slot afterwards.
// @lat: [[test#Test Harness#Mobile Session Observer]]
#[tokio::test]
async fn a_device_revoked_between_handshake_and_preamble_is_refused_at_admission() {
    use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
    use scribe_remote_core::{bootstrap::PREAMBLE_LIMIT, client::generate_credential};
    let fixture = transfer_fixture([None, None]).await;
    let (host, phone) = (generate_credential().unwrap(), generate_credential().unwrap());
    let phone_id =
        crate::lan::tls::device_id_from_cert(&CertificateDer::from(phone.certificate.clone()))
            .unwrap();
    let pins = Arc::new(RevocablePhone { pinned: true.into(), asked: 0.into() });
    let control = RemoteControl::in_memory();
    control.transport_control(Transport::Lan).enabled.store(true, Ordering::SeqCst);
    let accept = RemoteAccept {
        transport: Transport::Lan,
        server: fixture.server.clone(),
        control: Arc::clone(&control),
        networks: Arc::clone(&control.trusted_networks),
        lan_tls: Arc::new(LanTls::new(
            vec![CertificateDer::from(host.certificate)],
            PrivatePkcs8KeyDer::from(host.private_key).into(),
            Arc::clone(&pins) as Arc<dyn crate::lan::tls::DevicePins>,
        )),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let worker = tokio::spawn(async move {
        let (socket, peer) = listener.accept().await.unwrap();
        handle_remote_client(socket, peer, accept).await;
    });
    let dialer = LanTls::new(
        vec![CertificateDer::from(phone.certificate)],
        PrivatePkcs8KeyDer::from(phone.private_key).into(),
        Arc::new(FixturePhones),
    );
    let (mut stream, _) = dialer.connect(TcpStream::connect(address).await.unwrap()).await.unwrap();
    // The dialer's handshake can finish before the host has read the phone's
    // certificate; wait until the host has classified it as known.
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while pins.asked.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    // The revoke: the pin goes first, then whatever is registered is severed.
    // The parked connection is not registered yet, so nothing is.
    pins.pinned.store(false, Ordering::SeqCst);
    assert_eq!(control.sever_device_connections(&phone_id, Refusal::AccessRevoked).await, 0);

    let hello = Preamble::LanHello {
        device_name: "Scribe mobile".into(),
        remote_protocol_version: 0,
        session_profile: Some(Offer::v1()),
    };
    framing::write(&mut stream, &hello, PREAMBLE_LIMIT).await.unwrap();
    let wait = std::time::Duration::from_secs(3);
    let reply = tokio::time::timeout(wait, read_message::<ServerMessage, _>(&mut stream)).await;
    assert!(matches!(
        reply.unwrap().unwrap(),
        ServerMessage::LanApprovalResult {
            approved: false,
            refusal: Some(LanRefusal::Declined),
            ..
        }
    ));
    tokio::time::timeout(wait, worker).await.unwrap().unwrap();
    assert_eq!(pins.asked.load(Ordering::SeqCst), 2, "once at handshake, once at admission");
    let lan = control.transport_control(Transport::Lan);
    assert_eq!(lan.conn_limit.available_permits(), LAN_CONNECTION_CAP);
    assert_eq!(control.sever_all_connections(Transport::Lan, Refusal::Disabled).await, 0);
}

pub(super) async fn response(stream: &mut DuplexStream) -> Response {
    tokio::time::timeout(std::time::Duration::from_secs(3), framing::read(stream, RESPONSE_LIMIT))
        .await
        .unwrap()
        .unwrap()
}

pub(super) async fn request(stream: &mut DuplexStream, request: &Request) -> Response {
    framing::write(stream, request, REQUEST_LIMIT).await.unwrap();
    response(stream).await
}

/// Decode one preamble's wire bytes into the negotiation view a server builds.
fn negotiated(bytes: &[u8]) -> Hello {
    let Preamble::LanHello { device_name, remote_protocol_version, session_profile } =
        rmp_serde::from_slice(bytes).unwrap();
    Hello { device_name, desktop_version: remote_protocol_version, session_profile }
}

#[test]
fn session_offer_still_refuses_on_a_legacy_server() {
    let offer = rmp_serde::to_vec_named(&Preamble::LanHello {
        device_name: "phone".into(),
        remote_protocol_version: 0,
        session_profile: Some(Offer::v1()),
    })
    .unwrap();
    // An old server decodes the offer through its legacy message type and
    // sees reserved desktop version zero, which it refuses as a mismatch.
    let as_legacy: ClientMessage = rmp_serde::from_slice(&offer).unwrap();
    assert!(matches!(as_legacy, ClientMessage::LanHello { remote_protocol_version: 0, .. }));
    // A new server selects the session profile.
    let session = negotiated(&offer);
    assert!(session.compatible(REMOTE_PROTOCOL_VERSION));
    assert_ne!(session.desktop_version, REMOTE_PROTOCOL_VERSION);
    assert!(session.session_profile.is_some());
    // A desktop client, which sends no offer, keeps exact-match negotiation
    // when decoded through the preamble type.
    let desktop = ClientMessage::LanHello {
        device_name: "laptop".into(),
        remote_protocol_version: REMOTE_PROTOCOL_VERSION,
    };
    let hello = negotiated(&rmp_serde::to_vec_named(&desktop).unwrap());
    assert!(hello.session_profile.is_none());
    assert!(hello.compatible(REMOTE_PROTOCOL_VERSION));
    assert!(!hello.compatible(REMOTE_PROTOCOL_VERSION + 1));
}

// @lat: [[test#Test Harness#Mobile Session Observer]]
#[tokio::test]
async fn session_observer_is_read_only_and_never_claims_a_window() {
    let fixture = transfer_fixture([Some("not-for-mobile"), None]).await;
    let server = fixture.server.clone();
    let before_windows = server.window_shares.read().await.len();
    let before_attached = attached_sessions(&server.live_sessions, &fixture.writer).await;
    let (mut phone, host) = tokio::io::duplex(64 * 1024);
    let (read, write) = tokio::io::split(host);
    let (revoke_handle, severed) = tokio::sync::oneshot::channel();
    let worker_server = server.clone();
    let worker = tokio::spawn(async move {
        session_access::serve(
            read,
            write,
            &worker_server,
            severed,
            session_access::ObserverIdentity {
                connection: crate::session_control::ConnectionId(100),
                label: "phone",
            },
        )
        .await;
    });
    assert!(matches!(
        response(&mut phone).await,
        Response::Welcome { control_available: true, .. }
    ));
    let list = request(&mut phone, &Request::List { request_id: 1 }).await;
    let bytes = rmp_serde::to_vec_named(&list).unwrap();
    assert!(!bytes.windows(14).any(|part| part == b"not-for-mobile"));
    let Response::Sessions { sessions: catalog, .. } = list else { panic!("missing catalog") };
    assert_eq!(catalog.len(), 2);
    let attached = request(
        &mut phone,
        &Request::Attach { request_id: 2, session_id: fixture.left_session.to_full_string() },
    )
    .await;
    let Response::Attached { attachment_id, .. } = attached else { panic!("missing attachment") };
    let viewport = request(
        &mut phone,
        &Request::Read {
            request_id: 3,
            attachment_id: attachment_id.clone(),
            history_offset: 0,
            images: false,
        },
    )
    .await;
    let Response::Frame { frame, .. } = viewport else { panic!("missing viewport") };
    frame.validate().unwrap();
    assert_eq!((frame.columns, frame.rows), (80, 24));
    let forged = request(
        &mut phone,
        &Request::Read {
            request_id: 4,
            attachment_id: "forged".into(),
            history_offset: 0,
            images: false,
        },
    )
    .await;
    assert!(matches!(forged, Response::Refused { reason: Refusal::StaleAttachment, .. }));
    // A legacy mutating frame is never routed to the desktop dispatcher.
    framing::write(
        &mut phone,
        &ClientMessage::CloseWindow { window_id: fixture.source_window },
        REQUEST_LIMIT,
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), worker).await.unwrap().unwrap();
    drop(revoke_handle);
    assert_eq!(server.live_sessions.read().await.len(), 2);
    assert_eq!(server.window_shares.read().await.len(), before_windows);
    assert_eq!(attached_sessions(&server.live_sessions, &fixture.writer).await, before_attached);
    let term = {
        let live = server.live_sessions.read().await;
        Arc::clone(&live.get(&fixture.left_session).unwrap().handles.term)
    };
    let grid = term.lock().await;
    assert_eq!((grid.columns(), grid.screen_lines()), (80, 24));
}

/// A phone connected to the fixture after its one window was rearranged
/// into a single workspace: a tab whose session ended, then the active tab,
/// which stacks both live sessions. Returns the phone and the ended id.
async fn picker_phone(fixture: &TransferFixture) -> (DuplexStream, SessionId) {
    use scribe_common::protocol::{LayoutDirection, PaneTreeNode};
    let server = fixture.server.clone();
    let ended = SessionId::new();
    server.workspace_manager.write().await.set_window_tree(
        fixture.source_window,
        WorkspaceTreeNode::Leaf {
            workspace_id: fixture.left_workspace,
            session_ids: vec![ended, fixture.left_session],
            pane_trees: vec![
                None,
                Some(PaneTreeNode::Split {
                    direction: LayoutDirection::Vertical,
                    ratio: 0.3,
                    first: Box::new(PaneTreeNode::Leaf { session_id: fixture.left_session }),
                    second: Box::new(PaneTreeNode::Leaf { session_id: fixture.right_session }),
                }),
            ],
            active_tab_index: 1,
        },
    );
    (connect_phone(server).await, ended)
}

/// A phone the observer serves until it goes away, past its welcome.
async fn connect_phone(server: IpcServerState) -> DuplexStream {
    let (mut phone, host) = tokio::io::duplex(256 * 1024);
    let (read, write) = tokio::io::split(host);
    let (revoke, severed) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _revoke = revoke;
        session_access::serve(
            read,
            write,
            &server,
            severed,
            session_access::ObserverIdentity {
                connection: crate::session_control::ConnectionId(101),
                label: "phone",
            },
        )
        .await;
    });
    assert!(matches!(
        response(&mut phone).await,
        Response::Welcome { layout: true, project: true, .. }
    ));
    phone
}

// @lat: [[test#Test Harness#Mobile Window Layout]]
#[tokio::test]
async fn the_observer_sees_each_windows_tabs_and_panes() {
    use scribe_remote_core::layout::{Axis, PaneNode, WorkspaceNode};
    let fixture = transfer_fixture([None, None]).await;
    let (mut phone, _ended) = picker_phone(&fixture).await;
    let Response::Layout { windows, .. } =
        request(&mut phone, &Request::Layout { request_id: 1 }).await
    else {
        panic!("missing layout")
    };
    let [window] = windows.as_slice() else { panic!("one window, got {windows:?}") };
    assert_eq!(window.window_id, fixture.source_window.to_full_string());
    assert!(window.valid());
    let WorkspaceNode::Workspace(workspace) = &window.root else { panic!("one workspace") };
    // The ended tab is gone, and the active tab is still the active one.
    assert_eq!((workspace.tabs.len(), workspace.active_tab), (1, 0));
    let PaneNode::Split { axis: Axis::Stacked, ratio, first, second } = &workspace.tabs[0] else {
        panic!("stacked panes, got {:?}", workspace.tabs)
    };
    assert!((ratio - 0.3).abs() < f32::EPSILON);
    let (PaneNode::Pane(top), PaneNode::Pane(bottom)) = (first.as_ref(), second.as_ref()) else {
        panic!("two panes")
    };
    assert_eq!(top.session_id, fixture.left_session.to_full_string());
    assert_eq!(bottom.session_id, fixture.right_session.to_full_string());
    assert_eq!((bottom.columns, bottom.rows), (80, 24));
}

// @lat: [[test#Test Harness#Mobile Window Layout]]
#[tokio::test]
async fn the_observer_previews_screens_without_attaching() {
    let fixture = transfer_fixture([None, None]).await;
    let (mut phone, ended) = picker_phone(&fixture).await;
    // Unknown and ended sessions are left out, and a session asked for twice
    // is answered once.
    let Response::Previews { previews, .. } = request(
        &mut phone,
        &Request::Previews {
            request_id: 1,
            session_ids: vec![
                fixture.right_session.to_full_string(),
                "not-a-session".into(),
                ended.to_full_string(),
                fixture.right_session.to_full_string(),
            ],
        },
    )
    .await
    else {
        panic!("missing previews")
    };
    let [preview] = previews.as_slice() else { panic!("one preview, got {}", previews.len()) };
    assert_eq!(preview.session_id, fixture.right_session.to_full_string());
    preview.frame.validate().unwrap();
    assert_eq!((preview.frame.columns, preview.frame.rows), (80, 24));
    assert!(preview.frame.images.is_none());
    // Looking never attaches: a read still needs its own attachment.
    let read = Request::Read {
        request_id: 2,
        attachment_id: "none".into(),
        history_offset: 0,
        images: false,
    };
    assert!(matches!(
        request(&mut phone, &read).await,
        Response::Refused { reason: Refusal::StaleAttachment, .. }
    ));
}

// @lat: [[test#Test Harness#LAN Approval Withdrawal]]
#[tokio::test]
async fn an_ended_lan_approval_is_withdrawn_only_from_windows_that_can_decode_it() {
    let mut fixture = transfer_fixture([None, None]).await;
    // A window from an older build never advertised the capability: nothing is
    // sent, so the first frame it reads is the later withdrawal.
    push_lan_approval_dismiss(&fixture.server, 7).await;
    fixture.writer.queue().set_capability(Cap::LanApprovalDismiss, true);
    push_lan_approval_dismiss(&fixture.server, 8).await;
    let notice: ServerMessage = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_message(&mut fixture.client_read),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(notice, ServerMessage::LanApprovalDismiss { request_id: 8 }));
}

/// A workflow run as the tracker reports it.
fn workflow_run(
    run_id: u64,
    status: scribe_common::protocol::CiWorkflowStatus,
    conclusion: Option<scribe_common::protocol::CiRunConclusion>,
) -> scribe_common::protocol::CiWorkflowRun {
    scribe_common::protocol::CiWorkflowRun {
        run_id,
        name: format!("workflow {run_id}"),
        status,
        conclusion,
        started_at_epoch_secs: Some(1_000),
        updated_at_epoch_secs: Some(1_060),
    }
}

async fn publish(server: &IpcServerState, repo: &Path, delta: CiRunDelta) {
    publish_ci_run_delta(
        &server.workspace_manager,
        &server.window_shares,
        &server.ci_views,
        repo,
        delta,
    )
    .await;
}

/// Put the fixture's left workspace inside a project that has two pushes
/// showing and a board read. Its right workspace stays outside any project.
async fn seed_project(fixture: &TransferFixture) {
    use scribe_common::protocol::{
        BeadsBoardItem, BeadsBoardSnapshot, CiRunConclusion, CiWorkflowStatus,
    };
    let server = &fixture.server;
    let repo = Path::new("/work/scribe");
    {
        let mut workspaces = server.workspace_manager.write().await;
        workspaces.set_roots(vec![PathBuf::from("/work")]);
        workspaces.on_cwd_changed(fixture.left_session, &repo.join("src"));
    }
    let going = CiRunState {
        rollup: CiRunStatus::Running,
        workflows: vec![
            workflow_run(1, CiWorkflowStatus::InProgress, None),
            workflow_run(2, CiWorkflowStatus::Completed, Some(CiRunConclusion::Failure)),
            workflow_run(3, CiWorkflowStatus::Completed, None),
        ],
        ..ci_state("head-running")
    };
    publish(server, repo, CiRunDelta::Set(going)).await;
    publish(server, repo, CiRunDelta::Set(ci_state("head-queued"))).await;
    publish(server, repo, CiRunDelta::Set(ci_state("head-retired"))).await;
    publish(server, repo, CiRunDelta::Cleared { head_sha: "head-retired".into() }).await;
    let item = |id: &str, blockers: &[&str]| BeadsBoardItem {
        id: id.into(),
        title: format!("Title of {id}"),
        priority: 1,
        blocker_ids: blockers.iter().map(|&blocker| blocker.to_owned()).collect(),
        parent_epic_name: Some("Mobile".into()),
        parent_epic_id: Some("scribe-epic".into()),
        updated_at: "2026-12-20T10:00:00Z".into(),
    };
    let board = BeadsBoardSnapshot {
        refreshed_at_epoch_ms: 77,
        // More issues than the lane carries: the count is the lane's own.
        ready_total: 9,
        ready: vec![item("scribe-1", &[])],
        blocked: vec![item("scribe-2", &["scribe-1"])],
        ..BeadsBoardSnapshot::default()
    };
    server.beads_boards.seed(repo, board).await;
}

/// What the host says of `workspace` to a phone holding revision `known`.
async fn project_of(
    phone: &mut DuplexStream,
    request_id: u64,
    workspace: &str,
    known: Option<u64>,
) -> (u64, Option<scribe_remote_core::project::Project>) {
    let asked = Request::Project { request_id, workspace_id: workspace.to_owned(), known };
    let Response::Project { revision, project, .. } = request(phone, &asked).await else {
        panic!("missing project")
    };
    assert!(project.as_ref().is_none_or(scribe_remote_core::project::Project::valid));
    (revision, project)
}

async fn board_of(
    phone: &mut DuplexStream,
    request_id: u64,
    workspace: &str,
    known: Option<u64>,
) -> (u64, Option<Box<scribe_remote_core::project::Lanes>>) {
    let asked = Request::Board { request_id, workspace_id: workspace.to_owned(), known };
    let Response::Board { revision, lanes, .. } = request(phone, &asked).await else {
        panic!("missing board")
    };
    (revision, lanes)
}

// @lat: [[test#Test Harness#Mobile Project View]]
#[tokio::test]
async fn a_phone_reads_the_ci_runs_and_board_of_a_workspaces_project() {
    use scribe_remote_core::project::RunState;
    let fixture = transfer_fixture([None, None]).await;
    seed_project(&fixture).await;
    let mut phone = connect_phone(fixture.server.clone()).await;
    let workspace = fixture.left_workspace.to_full_string();
    // No session is attached: a project belongs to a workspace.
    let (revision, project) = project_of(&mut phone, 1, &workspace, None).await;
    let project = project.expect("a project");
    assert_eq!(revision, project.revision());
    // Newest first, without the head that was cleared.
    let [queued, running] = project.ci.as_slice() else { panic!("two heads, got {project:?}") };
    assert_eq!((queued.head_sha.as_str(), queued.state), ("head-queued", RunState::Queued));
    assert_eq!((running.repository.as_str(), running.branch.as_str()), ("acme/scribe", "main"));
    assert_eq!(running.state, RunState::Running);
    let states: Vec<_> = running.workflows.iter().map(|run| run.state).collect();
    assert_eq!(states, [RunState::Running, RunState::Failed, RunState::Cancelled]);
    assert_eq!(running.workflows[0].started_at_epoch_secs, Some(1_000));
    let head = project.board.expect("a board");
    assert!(head.problem.is_none());
    assert_eq!((head.totals.ready, head.totals.blocked, head.totals.done), (9, 1, 0));

    let (board, lanes) = board_of(&mut phone, 2, &workspace, None).await;
    let lanes = lanes.expect("lanes");
    assert!(lanes.valid());
    // The totals name the issues they count.
    assert_eq!((board, lanes.ready.total), (head.revision, 9));
    let [blocked] = lanes.blocked.issues.as_slice() else { panic!("one blocked issue") };
    assert_eq!((blocked.id.as_str(), blocked.title.as_str()), ("scribe-2", "Title of scribe-2"));
    assert_eq!(blocked.blocker_ids, ["scribe-1"]);
    assert_eq!(blocked.epic.as_deref(), Some("Mobile"));

    // A phone that names what it holds is told so in place of being sent it.
    assert_eq!(project_of(&mut phone, 3, &workspace, Some(revision)).await, (revision, None));
    assert_eq!(board_of(&mut phone, 4, &workspace, Some(board)).await, (board, None));
    // News is sent whole: the run still going is dismissed on the computer.
    fixture.server.ci_views.write().await.hide(Path::new("/work/scribe"), "head-running");
    let (moved, news) = project_of(&mut phone, 5, &workspace, Some(revision)).await;
    assert_ne!(moved, revision);
    assert_eq!(news.expect("the project again").ci.len(), 1);
}

// @lat: [[test#Test Harness#Mobile Project View]]
#[tokio::test]
async fn a_workspace_outside_any_project_shows_neither_runs_nor_a_board() {
    let fixture = transfer_fixture([None, None]).await;
    seed_project(&fixture).await;
    let mut phone = connect_phone(fixture.server.clone()).await;
    let empty = scribe_remote_core::project::Project::default();
    let outside = fixture.right_workspace.to_full_string();
    for (request_id, workspace) in [(1, outside.as_str()), (3, "not-a-workspace")] {
        let (revision, shown) = project_of(&mut phone, request_id, workspace, None).await;
        assert_eq!((revision, shown.as_ref()), (empty.revision(), Some(&empty)), "{workspace}");
        assert_eq!(board_of(&mut phone, request_id + 1, workspace, Some(5)).await, (0, None));
    }
}

/// Nothing but a newer push or a dismissal used to end a finished head, and
/// a phone can do neither. Its time on show is now part of what the server
/// keeps: passed leaves soon, failed stays a day, and windows are told.
// @lat: [[test#Test Harness#GitHub CI Tracking#Shown heads and their lifetime]]
#[tokio::test]
async fn a_finished_head_is_retired_from_every_view_when_its_time_is_up() {
    use scribe_common::protocol::{
        CI_FAILED_SHOWN_SECS, CI_PASSED_SHOWN_SECS, CiRunConclusion, CiWorkflowStatus,
    };
    let repo = Path::new("/work/scribe");
    let window = WindowId::new();
    let (writer, mut client) = ci_test_writer();
    let shares = new_window_shares();
    shares.write().await.insert(window, ci_share(&writer, true));
    let mut workspaces = WorkspaceManager::new(vec![PathBuf::from("/work")]);
    add_ci_workspace(&mut workspaces, window, &repo.join("src"));
    let manager = Arc::new(RwLock::new(workspaces));
    let views = SharedCiViews::default();
    // The fixture's runs last changed at 1,060 seconds.
    let head = |sha: &str, rollup, conclusion| CiRunState {
        rollup,
        workflows: vec![workflow_run(1, CiWorkflowStatus::Completed, Some(conclusion))],
        ..ci_state(sha)
    };
    let shown = || async {
        let views = views.read().await;
        let heads = views.shown.get(repo).map(Vec::as_slice).unwrap_or_default();
        heads.iter().map(|state| state.head_sha.clone()).collect::<Vec<_>>()
    };
    // Shown directly, since publishing a head this old would be refused.
    views.write().await.shown.insert(
        repo.to_path_buf(),
        vec![
            head("failed", CiRunStatus::Failure, CiRunConclusion::Failure),
            head("passed", CiRunStatus::Success, CiRunConclusion::Success),
            CiRunState { rollup: CiRunStatus::Running, ..ci_state("running") },
        ],
    );

    retire_ci_heads(&manager, &shares, &views, 1_060 + CI_PASSED_SHOWN_SECS - 1).await;
    assert_eq!(shown().await, ["failed", "passed", "running"]);
    retire_ci_heads(&manager, &shares, &views, 1_060 + CI_PASSED_SHOWN_SECS).await;
    assert_eq!(shown().await, ["failed", "running"]);
    assert_eq!(cleared(&mut client, repo).await, "passed");
    retire_ci_heads(&manager, &shares, &views, 1_060 + CI_FAILED_SHOWN_SECS).await;
    // A run still going is never retired by the clock.
    assert_eq!(shown().await, ["running"]);
    assert_eq!(cleared(&mut client, repo).await, "failed");

    // News of a head whose time was already up shows nothing, anywhere.
    let late = head("late", CiRunStatus::Success, CiRunConclusion::Success);
    publish_ci_run_delta(&manager, &shares, &views, repo, CiRunDelta::Set(late)).await;
    assert_eq!(shown().await, ["running"]);
    // When such news is of a head on show, the older copy goes: the server
    // lost track of this run long ago, and nothing else would ever end it.
    let lost = CiRunState {
        rollup: CiRunStatus::Running,
        stale: true,
        workflows: vec![workflow_run(1, CiWorkflowStatus::InProgress, None)],
        ..ci_state("running")
    };
    publish_ci_run_delta(&manager, &shares, &views, repo, CiRunDelta::Set(lost)).await;
    assert_eq!(cleared(&mut client, repo).await, "running");
    assert!(!views.read().await.shown.contains_key(repo), "an emptied root is forgotten");

    // A dismissed head is hidden too, and its later updates stay hidden.
    let going = || CiRunState { rollup: CiRunStatus::Running, ..ci_state("going") };
    publish_ci_run_delta(&manager, &shares, &views, repo, CiRunDelta::Set(going())).await;
    assert_eq!(shown().await, ["going"]);
    let dismissal = CiDismissRequest {
        window_id: window,
        writer: &writer,
        is_remote: false,
        repo_root: repo.to_path_buf(),
        head_sha: "going".into(),
    };
    apply_ci_dismissal(&manager, &shares, &views, dismissal).await;
    publish_ci_run_delta(&manager, &shares, &views, repo, CiRunDelta::Set(going())).await;
    assert!(shown().await.is_empty());
}

/// The head the next message to a window clears.
async fn cleared(client: &mut tokio::net::UnixStream, repo: &Path) -> String {
    let message: ServerMessage = read_message(client).await.unwrap();
    let ServerMessage::CiRunState { repo_root, delta: CiRunDelta::Cleared { head_sha } } = message
    else {
        panic!("expected a head to be cleared, got {message:?}")
    };
    assert_eq!(repo_root, repo);
    head_sha
}

/// No test may read or write the trust files of whoever runs it: the control
/// handle every fixture builds has no file behind either store, so an
/// approval in a test is refused instead of reaching the state directory.
#[tokio::test]
async fn the_fixture_trust_stores_have_no_file_behind_them() {
    let fixture = transfer_fixture([None, None]).await;
    for control in [Arc::clone(&fixture.server.remote_control), RemoteControl::in_memory()] {
        let request = crate::lan::trust::ApprovalRequest {
            device_id: [7; 32],
            cert_der: vec![7; 4],
            device_name: "Phone".to_owned(),
            network_label: String::new(),
            network_id: None,
            name_collision: false,
        };
        let refused = control.trusted_devices.lock().unwrap().approve(&request);
        assert!(
            matches!(refused, Err(crate::lan::trust::TrustedDevicesError::NoStateDir)),
            "{refused:?}"
        );
        assert!(control.list_trusted_devices().is_empty());
        let (networks, current_trusted) = control.trusted_networks_snapshot().await;
        assert!(networks.is_empty() && !current_trusted);
    }
}
