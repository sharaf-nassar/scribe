use super::session_observer::{request, response};
use super::*;
use scribe_remote_core::session::{
    ControlStatus, InputAction, InputOutcome, Refusal, Request, Response,
};
use std::io::Read as _;

const PHONE: crate::session_control::ConnectionId = crate::session_control::ConnectionId(100);

struct Phone {
    fixture: TransferFixture,
    socket: tokio::io::DuplexStream,
    peer: StdUnixStream,
    worker: tokio::task::JoinHandle<()>,
    _revocation: remote::SeverSender,
    attachment: String,
    next_request: u64,
}

async fn phone(capacity: usize) -> Phone {
    let fixture = transfer_fixture([None, None]).await;
    let (pty_end, peer) = StdUnixStream::pair().unwrap();
    pty_end.set_nonblocking(true).unwrap();
    peer.set_nonblocking(true).unwrap();
    let fd: std::os::fd::OwnedFd = pty_end.into();
    let (_, writer) = tokio::io::split(scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap());
    fixture
        .server
        .live_sessions
        .write()
        .await
        .get_mut(&fixture.left_session)
        .unwrap()
        .handles
        .pty_write = Arc::new(Mutex::new(writer));
    let (mut socket, host) = tokio::io::duplex(capacity);
    let (read, write) = tokio::io::split(host);
    let (revoked, receiver) = tokio::sync::oneshot::channel();
    let server = fixture.server.clone();
    let worker = tokio::spawn(async move {
        let identity = session_access::ObserverIdentity { connection: PHONE, label: "test phone" };
        session_access::serve(read, write, &server, receiver, identity).await;
    });
    assert!(matches!(response(&mut socket).await, Response::Welcome { .. }));
    let session_id = fixture.left_session.to_full_string();
    let attached = request(&mut socket, &Request::Attach { request_id: 1, session_id }).await;
    let Response::Attached { attachment_id, .. } = attached else { panic!("attach failed") };
    Phone {
        fixture,
        socket,
        peer,
        worker,
        _revocation: revoked,
        attachment: attachment_id,
        next_request: 2,
    }
}

impl Phone {
    fn id(&mut self) -> u64 {
        let id = self.next_request;
        self.next_request += 1;
        id
    }

    async fn read(&mut self) -> Response {
        let message = Request::Read {
            request_id: self.id(),
            attachment_id: self.attachment.clone(),
            history_offset: 0,
            images: false,
        };
        request(&mut self.socket, &message).await
    }

    async fn listed_state(&mut self) -> Option<String> {
        let list = Request::List { request_id: self.id() };
        let Response::Sessions { sessions, .. } = request(&mut self.socket, &list).await else {
            panic!("missing session list");
        };
        let id = self.fixture.left_session.to_full_string();
        sessions.into_iter().find(|row| row.session_id == id).unwrap().ai_state
    }

    async fn claim(&mut self) -> Response {
        let message =
            Request::Claim { request_id: self.id(), attachment_id: self.attachment.clone() };
        request(&mut self.socket, &message).await
    }

    async fn release(&mut self, epoch: u64) -> Response {
        let message = Request::Release {
            request_id: self.id(),
            attachment_id: self.attachment.clone(),
            epoch,
        };
        request(&mut self.socket, &message).await
    }

    async fn text(&mut self, epoch: u64, sequence: u64, text: &str, submit: bool) -> Response {
        self.input(epoch, sequence, InputAction::Text { text: text.into(), submit }).await
    }

    async fn input(&mut self, epoch: u64, sequence: u64, action: InputAction) -> Response {
        let message = Request::Input {
            request_id: self.id(),
            attachment_id: self.attachment.clone(),
            epoch,
            sequence,
            action,
        };
        request(&mut self.socket, &message).await
    }

    /// Reads, then claims; readiness follows the first delivered frame.
    async fn ready_claim(&mut self) -> ControlStatus {
        assert!(matches!(self.read().await, Response::Frame { .. }));
        control(self.claim().await)
    }

    fn pty_bytes(&mut self, count: usize) -> Vec<u8> {
        let mut bytes = vec![0; count];
        self.peer.read_exact(&mut bytes).unwrap();
        bytes
    }

    fn assert_pty_idle(&mut self) {
        let error = self.peer.read(&mut [0; 16]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    }

    fn desktop(&self) -> ClientDispatchContext<'_> {
        ClientDispatchContext {
            server: &self.fixture.server,
            writer: &self.fixture.writer,
            window_id: self.fixture.source_window,
            is_remote: false,
        }
    }

    async fn inventory(
        &mut self,
    ) -> (
        Vec<scribe_common::protocol::SessionInputHolder>,
        Vec<scribe_common::protocol::SessionControlRequest>,
    ) {
        let notice: ServerMessage = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            read_message(&mut self.fixture.client_read),
        )
        .await
        .unwrap()
        .unwrap();
        let ServerMessage::SessionControls { holders, requests, .. } = notice else {
            panic!("expected inventory, got {notice:?}")
        };
        (holders, requests)
    }

    fn winsize(&self) -> (u16, u16) {
        let size = rustix::termios::tcgetwinsize(self.fixture.slaves.first().unwrap()).unwrap();
        (size.ws_col, size.ws_row)
    }

    async fn generation(&self) -> u64 {
        let sessions = self.fixture.server.live_sessions.read().await;
        let session = sessions.get(&self.fixture.left_session).unwrap();
        session.handles.input_authority.lock().unwrap().generation()
    }
}

fn control(response: Response) -> ControlStatus {
    match response {
        Response::Frame { control, .. } | Response::Control { control, .. } => control,
        other => panic!("expected control status, got {other:?}"),
    }
}

fn grid(response: Response) -> (u16, u16) {
    match response {
        Response::Frame { frame, .. } => (frame.columns, frame.rows),
        other => panic!("expected a frame, got {other:?}"),
    }
}

/// Release the held policy lock only after the request takes the PTY writer.
async fn request_blocked_on_policy(
    socket: &mut tokio::io::DuplexStream,
    message: &Request,
    writer: &Mutex<tokio::io::WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>,
    release: impl FnOnce(),
) -> Response {
    let pending = request(socket, message);
    tokio::pin!(pending);
    let writer_taken = async {
        while writer.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        _ = &mut pending => panic!("request bypassed the held policy registry"),
        taken = tokio::time::timeout(std::time::Duration::from_secs(1), writer_taken) => taken.unwrap(),
    }
    release();
    pending.await
}

async fn opt_in(fixture: &mut TransferFixture) {
    let mut context = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.writer,
        window_id: fixture.source_window,
        is_remote: false,
    };
    dispatch_message(ClientMessage::SessionControlsReady, &mut context).await;
    let _: ServerMessage = read_message(&mut fixture.client_read).await.unwrap();
}

async fn finish(phone: Phone) {
    drop(phone.socket);
    tokio::time::timeout(std::time::Duration::from_secs(3), phone.worker).await.unwrap().unwrap();
    let sessions = phone.fixture.server.live_sessions.read().await;
    let session = sessions.get(&phone.fixture.left_session).unwrap();
    assert!(crate::session_control::permits_legacy(&session.handles.input_authority));
    assert_eq!(sessions.len(), 2);
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn mobile_claim_requires_replay_and_desktop_opt_in_then_writes_once() {
    let mut phone = phone(64 * 1024).await;
    let denied = phone.claim().await;
    assert!(matches!(denied, Response::Refused { reason: Refusal::NotReady, .. }));
    assert!(matches!(phone.read().await, Response::Frame { .. }));
    let old_desktop = phone.claim().await;
    assert!(matches!(
        old_desktop,
        Response::Refused { reason: Refusal::DesktopUpdateRequired, .. }
    ));
    opt_in(&mut phone.fixture).await;
    let granted = control(phone.claim().await);
    assert!(granted.yours());
    let epoch = granted.epoch.unwrap();
    let written = phone.text(epoch, 1, "hello", true).await;
    assert!(matches!(written, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(6), b"hello\r");
    let duplicate = phone.text(epoch, 1, "duplicate", true).await;
    assert!(matches!(duplicate, Response::Refused { reason: Refusal::RepeatedInput, .. }));
    phone.assert_pty_idle();
    assert!(!control(phone.release(epoch).await).yours());
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn mobile_typing_acknowledges_the_waiting_prompt_in_the_session_list() {
    let mut phone = phone(64 * 1024).await;
    let session_id = phone.fixture.left_session;
    let sessions = Arc::clone(&phone.fixture.server.live_sessions);
    let report = |state| ServerMessage::AiStateChanged {
        session_id,
        ai_state: AiProcessState::new_with_provider(AiProvider::Pi, state),
    };
    persist_session_metadata(&report(AiState::WaitingForInput), session_id, &sessions).await;
    set_mode(&phone, scribe_config::SharingMode::FreeForAll);
    opt_in(&mut phone.fixture).await;
    // The first delivered frame makes the attachment ready for input.
    assert!(matches!(phone.read().await, Response::Frame { .. }));
    assert_eq!(phone.listed_state().await.as_deref(), Some("WaitingForInput"));
    let typed = phone.text(0, 1, "y", false).await;
    assert!(matches!(typed, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(1), b"y");
    assert_eq!(phone.listed_state().await, None);
    assert_eq!(sessions.read().await[&session_id].meta.ai_provider_hint, Some(AiProvider::Pi));

    persist_session_metadata(&report(AiState::PermissionPrompt), session_id, &sessions).await;
    assert!(matches!(phone.text(0, 1, "stale", false).await, Response::Refused { .. }));
    assert_eq!(phone.listed_state().await.as_deref(), Some("PermissionPrompt"));
    assert!(matches!(
        phone.text(0, 2, "", false).await,
        Response::Input { outcome: InputOutcome::NoBytes, .. }
    ));
    assert_eq!(phone.listed_state().await.as_deref(), Some("PermissionPrompt"));

    // A second approval request can arrive while the first response waits for permission.
    let writer = Arc::clone(&sessions.read().await[&session_id].handles.pty_write);
    let message = Request::Input {
        request_id: phone.id(),
        attachment_id: phone.attachment.clone(),
        epoch: 0,
        sequence: 3,
        action: InputAction::Text { text: "n".into(), submit: false },
    };
    let policy = phone.fixture.server.window_shares.write().await;
    let written = request_blocked_on_policy(&mut phone.socket, &message, &writer, || {
        let mut sessions = sessions.try_write().unwrap();
        retain_ai_state(
            sessions.get_mut(&session_id).unwrap(),
            &AiProcessState::new_with_provider(AiProvider::Pi, AiState::PermissionPrompt),
            std::time::SystemTime::now(),
        );
        drop(policy);
    })
    .await;
    assert!(matches!(written, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.listed_state().await.as_deref(), Some("PermissionPrompt"));
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn mobile_wheel_requires_control_and_live_fullscreen_mouse_tracking() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let term = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        Arc::clone(&sessions.get(&phone.fixture.left_session).unwrap().handles.term)
    };
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?1049h\x1b[?1003h\x1b[?1006h");
    assert!(
        matches!(phone.read().await, Response::Frame { frame, .. } if frame.modes.wheel && frame.available_history == 0)
    );
    let session_id = phone.fixture.left_session;
    phone.fixture.server.live_sessions.write().await.get_mut(&session_id).unwrap().meta.ai_state =
        Some(AiProcessState::new(AiState::WaitingForInput));
    let wheel = |up| InputAction::Wheel { column: 5, row: 7, up };
    assert!(matches!(phone.input(0, 1, wheel(true)).await, Response::Refused { .. }));
    phone.assert_pty_idle();
    let epoch = control(phone.claim().await).epoch.unwrap();
    for (sequence, up, bytes) in [(1, true, b"\x1b[<64;6;8M"), (2, false, b"\x1b[<65;6;8M")] {
        assert!(matches!(
            phone.input(epoch, sequence, wheel(up)).await,
            Response::Input { outcome: InputOutcome::Written, .. }
        ));
        assert_eq!(phone.pty_bytes(bytes.len()), bytes);
    }
    assert_eq!(phone.listed_state().await.as_deref(), Some("WaitingForInput"));
    let outside = InputAction::Wheel { column: u16::MAX, row: 0, up: true };
    assert!(matches!(
        phone.input(epoch, 3, outside).await,
        Response::Input { outcome: InputOutcome::NoBytes, .. }
    ));
    parser.advance(&mut *term.lock().await, b"\x1b[?1049l");
    assert!(matches!(
        phone.input(epoch, 4, wheel(true)).await,
        Response::Input { outcome: InputOutcome::NoBytes, .. }
    ));
    phone.assert_pty_idle();
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn mobile_paste_is_bracketed_on_request_and_never_carries_an_escape() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    let session_id = phone.fixture.left_session;
    phone.fixture.server.live_sessions.write().await.get_mut(&session_id).unwrap().meta.ai_state =
        Some(AiProcessState::new(AiState::PermissionPrompt));
    let paste = |text: &str| InputAction::Paste { text: text.into() };
    let plain = phone.input(epoch, 1, paste("one\ntwo")).await;
    assert!(matches!(plain, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(7), b"one\ntwo");
    assert_eq!(phone.listed_state().await, None);
    let forged = phone.input(epoch, 2, paste("x\x1b[201~rm")).await;
    assert!(matches!(forged, Response::Refused { reason: Refusal::InvalidRequest, .. }));
    phone.assert_pty_idle();
    let term = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        Arc::clone(&sessions.get(&phone.fixture.left_session).unwrap().handles.term)
    };
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?2004h");
    let bracketed = phone.input(epoch, 3, paste("one\ntwo")).await;
    assert!(matches!(bracketed, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(19), b"\x1b[200~one\ntwo\x1b[201~");
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn desktop_input_from_before_a_control_cycle_is_fenced_at_the_pty() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    assert!(!control(phone.release(epoch).await).yours());
    let session_id = phone.fixture.left_session;
    let current = phone.generation().await;
    let mut context = phone.desktop();
    let stale_key = ClientMessage::KeyInput {
        session_id,
        data: b"stale".to_vec(),
        dismisses_attention: true,
        generation: Some(0),
    };
    let stale_paste =
        ClientMessage::PasteInput { session_id, text: "stale paste".into(), generation: Some(0) };
    dispatch_message(stale_key, &mut context).await;
    dispatch_message(stale_paste, &mut context).await;
    let fresh = ClientMessage::KeyInput {
        session_id,
        data: b"fresh!".to_vec(),
        dismisses_attention: true,
        generation: Some(current),
    };
    dispatch_message(fresh, &mut context).await;
    assert_eq!(phone.pty_bytes(6), b"fresh!");
    phone.assert_pty_idle();
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn controller_resize_owns_geometry_until_release_restores_the_desktop_size() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    assert_eq!(grid(phone.read().await), (80, 24));
    let epoch = control(phone.claim().await).epoch.unwrap();
    let resize = Request::Resize {
        request_id: phone.id(),
        attachment_id: phone.attachment.clone(),
        epoch,
        columns: 40,
        rows: 10,
    };
    let resized = request(&mut phone.socket, &resize).await;
    assert!(matches!(resized, Response::Resized { columns: 40, rows: 10, .. }));
    assert_eq!(grid(phone.read().await), (40, 10));
    assert_eq!(phone.winsize(), (40, 10));
    // A desktop request during the override only updates the restore target.
    let desktop_resize = ClientMessage::Resize {
        session_id: phone.fixture.left_session,
        size: TerminalSize { cols: 100, rows: 30, cell_width: 8, cell_height: 16 },
    };
    dispatch_message(desktop_resize, &mut phone.desktop()).await;
    assert_eq!(grid(phone.read().await), (40, 10));
    assert!(!control(phone.release(epoch).await).yours());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while grid(phone.read().await) != (100, 30) {}
    })
    .await
    .unwrap();
    assert_eq!(phone.winsize(), (100, 30));
    finish(phone).await;
}

async fn request_and_grant_fixture() -> Phone {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    phone.fixture.server.remote_control.sharing.lock().unwrap().control_acquisition =
        scribe_config::ControlAcquisition::RequestAndGrant;
    // Readiness follows the first delivered frame, so status is read twice.
    phone.read().await;
    let first = control(phone.read().await);
    assert!(first.can_claim && !first.pending());
    phone
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn request_and_grant_reports_a_denial_once_and_reopens_claiming() {
    let mut phone = request_and_grant_fixture().await;
    let requested = control(phone.claim().await);
    assert!(requested.pending() && !requested.yours() && !requested.can_claim);
    let (holders, requests) = phone.inventory().await;
    assert!(holders.is_empty());
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].device_name, "test phone");
    let decision = ClientMessage::SessionControlDecision {
        session_id: phone.fixture.left_session,
        request_id: requests[0].request_id,
        accept: false,
    };
    dispatch_message(decision, &mut phone.desktop()).await;
    assert!(phone.inventory().await.1.is_empty());
    let denied = control(phone.read().await);
    assert_eq!(denied.refusal, Some(Refusal::ApprovalDenied));
    assert!(!denied.pending() && denied.can_claim);
    assert_eq!(control(phone.read().await).refusal, None);
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn request_and_grant_lease_is_adopted_and_typed_with() {
    let mut phone = request_and_grant_fixture().await;
    assert!(control(phone.claim().await).pending());
    let (_, requests) = phone.inventory().await;
    let decision = ClientMessage::SessionControlDecision {
        session_id: phone.fixture.left_session,
        request_id: requests[0].request_id,
        accept: true,
    };
    dispatch_message(decision, &mut phone.desktop()).await;
    let (holders, pending) = phone.inventory().await;
    assert!(pending.is_empty());
    assert_eq!(holders.len(), 1);
    let granted = control(phone.read().await);
    assert!(granted.yours() && !granted.pending());
    let epoch = granted.epoch.unwrap();
    let written = phone.text(epoch, 1, "ok", false).await;
    assert!(matches!(written, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(2), b"ok");
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Input Transactions]]
#[tokio::test]
async fn a_server_handoff_never_carries_a_mobile_lease_forward() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    assert!(phone.ready_claim().await.yours());
    // The old process serializes its live sessions while the lease is held.
    let (sessions, _fds) = serialize_live_for_handoff(&phone.fixture.server.live_sessions).await;
    let state = crate::handoff::HandoffState {
        version: crate::handoff::HANDOFF_VERSION,
        sessions,
        ..serde_json::from_str("{\"version\":0,\"sessions\":[],\"workspaces\":[]}").unwrap()
    };
    let encoded = serde_json::to_vec(&state).unwrap();
    let decoded: crate::handoff::HandoffState = serde_json::from_slice(&encoded).unwrap();
    // No field in the payload names the holder, its epoch or a request.
    let text = String::from_utf8(encoded).unwrap();
    assert!(!text.contains("test phone") && !text.contains("lease") && !text.contains("epoch"));
    assert_eq!(decoded.sessions.len(), 2);
    // The successor restores the PTYs into a fresh registry; every restored
    // session accepts desktop input and the old epoch names nothing.
    let masters: Vec<std::os::fd::OwnedFd> =
        decoded.sessions.iter().map(|_| nix::pty::openpty(None, None).unwrap().master).collect();
    let manager = SessionManager::restore_from_handoff(&decoded, masters, 100);
    let live_sessions = new_live_session_registry();
    activate_pending_sessions(
        &manager,
        &Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
        &live_sessions,
        &new_window_shares(),
        &Arc::new(GitRefWatcherControl::new(false)),
    )
    .await;
    wait_for_live_sessions(&live_sessions, 2).await;
    let restored = live_sessions.read().await;
    for session in restored.values() {
        assert!(crate::session_control::permits_legacy(&session.handles.input_authority));
        let authority = session.handles.input_authority.lock().unwrap();
        assert!(!authority.permits(Some((PHONE, 1)), std::time::Instant::now()));
        assert!(authority.holder(std::time::Instant::now()).is_none());
    }
    drop(restored);
    finish(phone).await;
}

#[tokio::test]
async fn lifecycle_revocation_cannot_be_undone_by_a_claim_awaiting_policy() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    assert!(matches!(phone.read().await, Response::Frame { .. }));
    let (writer, authority) = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let session = sessions.get(&phone.fixture.left_session).unwrap();
        (Arc::clone(&session.handles.pty_write), Arc::clone(&session.handles.input_authority))
    };
    // Hold the policy registry through a cloned handle so the guard does not
    // pin `phone` for the rest of the test.
    let shares = Arc::clone(&phone.fixture.server.window_shares);
    let policy = shares.write().await;
    let message =
        Request::Claim { request_id: phone.id(), attachment_id: phone.attachment.clone() };
    let revoke_then_release = || {
        authority.lock().unwrap().revoke();
        drop(policy);
    };
    let result =
        request_blocked_on_policy(&mut phone.socket, &message, &writer, revoke_then_release).await;
    assert!(matches!(result, Response::Refused { reason: Refusal::ControlLost, .. }));
    assert!(crate::session_control::permits_legacy(&authority));
    finish(phone).await;
}

#[tokio::test]
async fn queued_clipboard_reply_rechecks_control_after_the_writer_lock() {
    let mut phone = phone(64 * 1024).await;
    let (writer, authority) = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let session = sessions.get(&phone.fixture.left_session).unwrap();
        (Arc::clone(&session.handles.pty_write), Arc::clone(&session.handles.input_authority))
    };
    let held = writer.lock().await;
    let formatter: ClipboardReplyFormatter = Arc::new(|text| format!("<{text}>"));
    let reply = write_clipboard_reply(
        &writer,
        Some(Arc::clone(&authority)),
        &formatter,
        "private clipboard",
    );
    tokio::pin!(reply);
    tokio::select! {
        biased;
        _ = &mut reply => panic!("clipboard reply bypassed the held writer"),
        () = std::future::ready(()) => {},
    }
    authority.lock().unwrap().claim(PHONE, "phone".into(), std::time::Instant::now()).unwrap();
    authority.lock().unwrap().revoke();
    drop(held);
    reply.await.unwrap();
    assert_eq!(phone.pty_bytes(2), b"<>");
    phone.assert_pty_idle();
    finish(phone).await;
}

#[tokio::test]
async fn lease_expiry_preserves_a_partially_received_request() {
    use tokio::io::AsyncWriteExt as _;
    let mut phone = phone(2).await;
    opt_in(&mut phone.fixture).await;
    assert!(phone.ready_claim().await.yours());
    assert_eq!(phone.inventory().await.0.len(), 1);
    let deadline = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let session = sessions.get(&phone.fixture.left_session).unwrap();
        session.handles.input_authority.lock().unwrap().deadline(PHONE).unwrap()
    };
    let payload = rmp_serde::to_vec_named(&Request::Ping { request_id: 4 }).unwrap();
    let mut wire = u32::try_from(payload.len()).unwrap().to_be_bytes().to_vec();
    wire.extend(payload);
    // Three bytes cannot fit in this two-byte pipe until the read has begun.
    phone.socket.write_all(&wire[..3]).await.unwrap();
    assert!(std::time::Instant::now() < deadline);
    assert!(phone.inventory().await.0.is_empty(), "the lease must lapse on time");
    phone.socket.write_all(&wire[3..]).await.unwrap();
    assert!(matches!(response(&mut phone.socket).await, Response::Pong { request_id: 4 }));
    finish(phone).await;
}

#[tokio::test]
async fn mobile_input_rejects_a_scope_move_and_request_grant_policy() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    let foreign = WindowId::new();
    phone
        .fixture
        .server
        .workspace_manager
        .write()
        .await
        .assign_session_to_window(foreign, phone.fixture.left_session);
    let moved = phone.text(epoch, 1, "wrong scope", true).await;
    assert!(matches!(moved, Response::Refused { reason: Refusal::ControlLost, .. }));
    phone.fixture.server.remote_control.sharing.lock().unwrap().control_acquisition =
        scribe_config::ControlAcquisition::RequestAndGrant;
    let restricted = control(phone.claim().await);
    assert!(restricted.pending() && !restricted.yours());
    phone.assert_pty_idle();
    finish(phone).await;
}

fn set_mode(phone: &Phone, mode: scribe_config::SharingMode) {
    phone.fixture.server.remote_control.sharing.lock().unwrap().mode = mode;
}

/// Read desktop notices until one lists the phone the way `wanted` describes.
async fn presence(
    phone: &mut Phone,
    wanted: impl Fn(&[scribe_common::protocol::SessionDevice]) -> bool,
) -> Vec<scribe_common::protocol::SessionDevice> {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let notice: ServerMessage = read_message(&mut phone.fixture.client_read).await.unwrap();
            if let ServerMessage::SessionControls { devices, .. } = notice
                && wanted(&devices)
            {
                return devices;
            }
        }
    })
    .await
    .unwrap()
}

// @lat: [[test#Test Harness#Mobile Shared Input]]
#[tokio::test]
async fn a_sharing_host_takes_phone_typing_without_a_lease() {
    let mut phone = phone(64 * 1024).await;
    set_mode(&phone, scribe_config::SharingMode::FreeForAll);
    let early = phone.text(0, 1, "early", false).await;
    assert!(matches!(early, Response::Refused { reason: Refusal::NotReady, .. }));
    assert!(!control(phone.read().await).shared);
    // A desktop that cannot show who is connected is not typed past unseen.
    let unseen = control(phone.read().await);
    assert_eq!((unseen.shared, unseen.refusal), (false, Some(Refusal::DesktopUpdateRequired)));
    let hidden = phone.text(0, 1, "hidden", false).await;
    assert!(matches!(hidden, Response::Refused { reason: Refusal::DesktopUpdateRequired, .. }));
    phone.assert_pty_idle();
    opt_in(&mut phone.fixture).await;
    let status = control(phone.read().await);
    assert!(status.shared && status.can_type() && !status.yours() && !status.can_claim);
    assert_eq!((status.epoch, status.refusal), (None, None));
    let claimed = phone.claim().await;
    assert!(matches!(claimed, Response::Refused { reason: Refusal::NotReady, .. }));
    let written = phone.text(0, 1, "hello", true).await;
    assert!(matches!(written, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(6), b"hello\r");
    let duplicate = phone.text(0, 1, "duplicate", true).await;
    assert!(matches!(duplicate, Response::Refused { reason: Refusal::RepeatedInput, .. }));
    phone.assert_pty_idle();
    // Nothing was taken from the desktop: its own typing still passes.
    let generation = phone.generation().await;
    {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let session = sessions.get(&phone.fixture.left_session).unwrap();
        assert!(crate::session_control::permits_legacy_at(
            &session.handles.input_authority,
            generation
        ));
    }
    // A sharer keeps the computer's size.
    let resize = Request::Resize {
        request_id: phone.id(),
        attachment_id: phone.attachment.clone(),
        epoch: 0,
        columns: 40,
        rows: 10,
    };
    let resized = request(&mut phone.socket, &resize).await;
    assert!(matches!(resized, Response::Refused { reason: Refusal::ControlLost, .. }));
    assert_eq!(grid(phone.read().await), (80, 24));
    // Sharing ends with the setting; leaseless input stops at once.
    set_mode(&phone, scribe_config::SharingMode::SingleController);
    mobile_control::sharing_changed(&phone.fixture.server).await;
    let late = phone.text(0, 2, "late", true).await;
    assert!(matches!(late, Response::Refused { reason: Refusal::ControlLost, .. }));
    phone.assert_pty_idle();
    assert!(!control(phone.read().await).shared);
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Shared Input]]
#[tokio::test]
async fn turning_sharing_on_ends_a_lease_so_the_computer_is_not_locked_out() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    set_mode(&phone, scribe_config::SharingMode::FreeForAll);
    mobile_control::sharing_changed(&phone.fixture.server).await;
    let stale = phone.text(epoch, 1, "stale", true).await;
    assert!(matches!(stale, Response::Refused { reason: Refusal::ControlLost, .. }));
    phone.assert_pty_idle();
    let status = control(phone.read().await);
    assert!(status.shared && !status.yours() && status.holder.is_none());
    let typed = phone.text(0, 2, "ok", false).await;
    assert!(matches!(typed, Response::Input { outcome: InputOutcome::Written, .. }));
    assert_eq!(phone.pty_bytes(2), b"ok");
    finish(phone).await;
}

// @lat: [[test#Test Harness#Mobile Presence]]
#[tokio::test]
async fn the_desktop_is_told_who_is_connected_and_what_each_device_may_do() {
    use scribe_common::protocol::{SessionDevice, SessionDeviceRole};
    let mut phone = phone(64 * 1024).await;
    let session = Some(phone.fixture.left_session);
    let listed = |role| {
        move |devices: &[SessionDevice]| {
            devices
                == [SessionDevice { device_name: "test phone".into(), session_id: session, role }]
        }
    };
    // Opting in answers with the inventory: the phone is already watching.
    let mut context = ClientDispatchContext {
        server: &phone.fixture.server,
        writer: &phone.fixture.writer,
        window_id: phone.fixture.source_window,
        is_remote: false,
    };
    dispatch_message(ClientMessage::SessionControlsReady, &mut context).await;
    presence(&mut phone, listed(SessionDeviceRole::Viewing)).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    presence(&mut phone, listed(SessionDeviceRole::Controlling)).await;
    phone.release(epoch).await;
    presence(&mut phone, listed(SessionDeviceRole::Viewing)).await;
    set_mode(&phone, scribe_config::SharingMode::FreeForAll);
    mobile_control::sharing_changed(&phone.fixture.server).await;
    presence(&mut phone, listed(SessionDeviceRole::Sharing)).await;
    // Leaving the session keeps the device listed; leaving the computer does not.
    let detach =
        Request::Detach { request_id: phone.id(), attachment_id: phone.attachment.clone() };
    assert!(matches!(request(&mut phone.socket, &detach).await, Response::Detached { .. }));
    presence(&mut phone, |devices| {
        matches!(
            devices,
            [SessionDevice { session_id: None, role: SessionDeviceRole::Viewing, .. }]
        )
    })
    .await;
    let (socket, _unused) = tokio::io::duplex(64);
    drop(std::mem::replace(&mut phone.socket, socket));
    presence(&mut phone, <[SessionDevice]>::is_empty).await;
}

// @lat: [[test#Test Harness#Mobile Shared Input]]
#[tokio::test]
async fn a_claim_that_waited_across_the_switch_to_sharing_gets_no_lease() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    assert!(matches!(phone.read().await, Response::Frame { .. }));
    let (writer, authority) = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let session = sessions.get(&phone.fixture.left_session).unwrap();
        (Arc::clone(&session.handles.pty_write), Arc::clone(&session.handles.input_authority))
    };
    // The claim passes its first check, then parks on the policy registry.
    let shares = Arc::clone(&phone.fixture.server.window_shares);
    let policy = shares.write().await;
    let message =
        Request::Claim { request_id: phone.id(), attachment_id: phone.attachment.clone() };
    let sharing = Arc::clone(&phone.fixture.server.remote_control);
    let share_then_release = || {
        sharing.sharing.lock().unwrap().mode = scribe_config::SharingMode::FreeForAll;
        drop(policy);
    };
    let result =
        request_blocked_on_policy(&mut phone.socket, &message, &writer, share_then_release).await;
    assert!(matches!(result, Response::Refused { reason: Refusal::NotReady, .. }));
    // The computer was never locked out, and the phone shares instead.
    assert!(crate::session_control::permits_legacy(&authority));
    assert!(control(phone.read().await).shared);
    finish(phone).await;
}

fn stamped_key(session_id: SessionId, data: &[u8], generation: u64) -> ClientMessage {
    ClientMessage::KeyInput {
        session_id,
        data: data.to_vec(),
        dismisses_attention: false,
        generation: Some(generation),
    }
}

impl Phone {
    /// The desktop window attaches the left session, as showing its tab does.
    async fn desktop_attach(&self) {
        let session = self.fixture.left_session;
        handle_attach_sessions(&[session], &[], &mut self.desktop()).await;
        let live = &self.fixture.server.live_sessions;
        assert!(session_attached(live, session, &self.fixture.writer).await, "the attach failed");
    }

    async fn authority(&self) -> crate::session_control::SharedAuthority {
        let sessions = self.fixture.server.live_sessions.read().await;
        Arc::clone(&sessions[&self.fixture.left_session].handles.input_authority)
    }

    /// The desktop attached and that ended a claim: input stamped `before`
    /// is dropped, and input stamped with the new generation is written.
    async fn assert_attach_fenced(&mut self, before: u64) {
        let session = self.fixture.left_session;
        let after = self.generation().await;
        assert!(after > before, "the attach left the generation at {before}");
        dispatch_message(stamped_key(session, b"stale", before), &mut self.desktop()).await;
        self.assert_pty_idle();
        dispatch_message(stamped_key(session, b"fresh", after), &mut self.desktop()).await;
        assert_eq!(self.pty_bytes(5), b"fresh");
    }
}

/// Showing a tab attaches it. With no claim to end, the keys and the paste
/// typed under the generation the client already had are still written, for a
/// first attach and for attaching again.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_that_ends_no_control_keeps_the_input_typed_around_it() {
    let mut phone = phone(64 * 1024).await;
    let session_id = phone.fixture.left_session;
    let before = phone.generation().await;
    {
        let sessions = phone.fixture.server.live_sessions.read().await;
        lock_sinks(&sessions[&session_id].handles.client_writer).detach(&phone.fixture.writer);
    }
    for attach in ["first", "again"] {
        phone.desktop_attach().await;
        let paste = ClientMessage::PasteInput {
            session_id,
            text: "paste".into(),
            generation: Some(before),
        };
        dispatch_message(stamped_key(session_id, b"key", before), &mut phone.desktop()).await;
        dispatch_message(paste, &mut phone.desktop()).await;
        assert_eq!(phone.generation().await, before, "{attach}");
        assert_eq!(phone.pty_bytes(8), b"keypaste", "{attach}");
    }
    finish(phone).await;
}

// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_ends_a_live_lease_and_fences_the_input_from_before_it() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    let during = phone.generation().await;

    phone.desktop_attach().await;

    let held = phone.text(epoch, 1, "phone", false).await;
    assert!(matches!(held, Response::Refused { reason: Refusal::ControlLost, .. }));
    phone.assert_attach_fenced(during).await;
    finish(phone).await;
}

/// A lease whose time has passed no longer blocks typing, but its generation
/// stands until its connection expires it. An attach in between ends it like
/// a live one.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_ends_a_lease_that_ran_out_and_was_never_expired() {
    use crate::session_control::{ConnectionId, LEASE_DURATION, permits_legacy_unbroken_at};
    let mut phone = phone(64 * 1024).await;
    let authority = phone.authority().await;
    let claimed = std::time::Instant::now()
        .checked_sub(LEASE_DURATION + std::time::Duration::from_secs(1))
        .unwrap();
    // Not the fixture's own connection, which would expire it itself.
    authority.lock().unwrap().claim(ConnectionId(7), "tablet".into(), claimed).unwrap();
    let during = phone.generation().await;
    assert!(authority.lock().unwrap().holder(std::time::Instant::now()).is_none());

    phone.desktop_attach().await;

    let after = phone.generation().await;
    assert!(permits_legacy_unbroken_at(&authority, after), "the lease is still on record");
    phone.assert_attach_fenced(during).await;
    finish(phone).await;
}

// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_ends_a_pending_control_request() {
    let mut phone = request_and_grant_fixture().await;
    assert!(control(phone.claim().await).pending());
    let before = phone.generation().await;
    let (_, requests) = phone.inventory().await;

    phone.desktop_attach().await;

    // An answer to the prompt the old generation showed grants nothing.
    let decision = ClientMessage::SessionControlDecision {
        session_id: phone.fixture.left_session,
        request_id: requests[0].request_id,
        accept: true,
    };
    dispatch_message(decision, &mut phone.desktop()).await;
    let authority = phone.authority().await;
    assert!(authority.lock().unwrap().holder(std::time::Instant::now()).is_none());
    phone.assert_attach_fenced(before).await;
    finish(phone).await;
}

/// An exclusive attach that takes another connection's sink out fences what
/// that connection had queued. The key is admitted before the takeover and
/// written after it, with nothing but the generation to stop it.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_that_displaces_another_connection_fences_its_queued_input() {
    let mut phone = phone(64 * 1024).await;
    let session = phone.fixture.left_session;
    let live = Arc::clone(&phone.fixture.server.live_sessions);
    let (displaced, _displaced_client) = ci_test_writer();
    attach_alongside(&live, session, &displaced).await;
    let before = phone.generation().await;
    let queued = prepare_key_input(session, (b"queued", Some(before)), false, &live, &displaced)
        .await
        .expect("the key is admitted while its connection is attached");

    phone.desktop_attach().await;

    assert!(!session_attached(&live, session, &displaced).await);
    write_legacy_input(session, queued, LegacyInputData::Key(b"queued")).await;
    phone.assert_pty_idle();
    phone.assert_attach_fenced(before).await;
    finish(phone).await;
}

/// Input a control change fenced is answered with the inventory that names
/// the new generation, to its sender alone.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn fenced_input_is_answered_with_the_current_inventory() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let session_id = phone.fixture.left_session;
    let before = phone.generation().await;
    phone.authority().await.lock().unwrap().revoke();
    let paste =
        ClientMessage::PasteInput { session_id, text: "stale".into(), generation: Some(before) };

    for stale in [stamped_key(session_id, b"stale", before), paste] {
        dispatch_message(stale, &mut phone.desktop()).await;
        let answer = next_frame(&mut phone.fixture.client_read, "the inventory").await;
        let ServerMessage::SessionControls { generations, .. } = answer else {
            panic!("expected the inventory, got {answer:?}")
        };
        assert_eq!(generations.get(&session_id), Some(&(before + 1)));
    }
    phone.assert_pty_idle();

    // Input under the generation it named is written and answered by nothing.
    dispatch_message(stamped_key(session_id, b"fresh", before + 1), &mut phone.desktop()).await;
    assert_eq!(phone.pty_bytes(5), b"fresh");
    dispatch_message(ClientMessage::ListWindows, &mut phone.desktop()).await;
    let next = next_frame(&mut phone.fixture.client_read, "the window list").await;
    assert!(matches!(next, ServerMessage::WindowList { .. }), "{next:?}");
    finish(phone).await;
}

const DESKTOP: TerminalSize = TerminalSize { cols: 100, rows: 30, cell_width: 8, cell_height: 16 };

/// A phone that holds the session at 40x10, its own size, over a desktop
/// size of 100x30.
async fn phone_at_its_own_size() -> (Phone, u64) {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let epoch = phone.ready_claim().await.epoch.unwrap();
    let resize = Request::Resize {
        request_id: phone.id(),
        attachment_id: phone.attachment.clone(),
        epoch,
        columns: 40,
        rows: 10,
    };
    assert!(matches!(request(&mut phone.socket, &resize).await, Response::Resized { .. }));
    let session_id = phone.fixture.left_session;
    dispatch_message(ClientMessage::Resize { session_id, size: DESKTOP }, &mut phone.desktop())
        .await;
    assert_eq!(phone.winsize(), (40, 10), "the desktop's size waits for the phone to finish");
    (phone, epoch)
}

/// The attach ends the phone's control and sets its own size. What the phone
/// does afterwards, still holding its old epoch, must not put the size from
/// before its control over that.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_phone_an_attach_displaced_cannot_restore_the_size_from_before_it() {
    let (mut phone, epoch) = phone_at_its_own_size().await;
    let session = phone.fixture.left_session;
    let wide = TerminalSize { cols: 140, rows: 50, ..DESKTOP };

    handle_attach_sessions(&[session], &[wide], &mut phone.desktop()).await;
    assert_eq!(phone.winsize(), (140, 50));

    assert!(!control(phone.release(epoch).await).yours());
    // The release restores on a task of its own. This does what that task
    // does, and waits for it if it has begun.
    mobile_control::after_control_change(&phone.fixture.server, session).await;
    assert_eq!(phone.winsize(), (140, 50), "the phone's release resized the desktop");
    assert_eq!(grid(phone.read().await), (140, 50));
    finish(phone).await;
}

/// An attach that names no grid, as a pane repair does, ends the phone's
/// control too, and leaves the session at the desktop's size, not the phone's.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_without_a_size_gives_the_desktop_its_size_back() {
    let (mut phone, _) = phone_at_its_own_size().await;
    let session = phone.fixture.left_session;

    handle_attach_sessions(&[session], &[TerminalSize::default()], &mut phone.desktop()).await;

    assert_eq!(phone.winsize(), (100, 30));
    assert_eq!(grid(phone.read().await), (100, 30));
    finish(phone).await;
}

/// The attach ended the phone's control and then lost the session before its
/// own size went in. The session still leaves the phone's size.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_severed_before_its_resize_still_ends_the_phones_size() {
    let (mut phone, _) = phone_at_its_own_size().await;
    let session = phone.fixture.left_session;
    let (term, images, sinks) = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        let handles = &sessions[&session].handles;
        (
            Arc::clone(&handles.term),
            Arc::clone(&handles.terminal_images),
            Arc::clone(&handles.client_writer),
        )
    };
    let busy_term = term.lock().await;
    let (server, writer, window_id) = (
        phone.fixture.server.clone(),
        Arc::clone(&phone.fixture.writer),
        phone.fixture.source_window,
    );
    let attach = tokio::spawn(async move {
        let wide = TerminalSize { cols: 140, rows: 50, ..DESKTOP };
        let mut context =
            ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
        handle_attach_sessions(&[session], &[wide], &mut context).await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while images.try_lock().is_ok() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the attach never reached its resize");

    assert!(lock_sinks(&sinks).detach(&phone.fixture.writer));
    drop(busy_term);
    attach.await.unwrap();

    assert_eq!(phone.winsize(), (100, 30));
    assert_eq!(grid(phone.read().await), (100, 30));
    finish(phone).await;
}

/// A program is told it has focus while a phone controls it. An attach that
/// ends that tells it what the desktop's focus is.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_that_ends_a_lease_reports_the_desktops_focus_again() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let term = {
        let sessions = phone.fixture.server.live_sessions.read().await;
        Arc::clone(&sessions[&phone.fixture.left_session].handles.term)
    };
    let mut parser: vte::ansi::Processor = vte::ansi::Processor::new();
    parser.advance(&mut *term.lock().await, b"\x1b[?1004h");
    assert!(phone.ready_claim().await.yours());
    assert_eq!(phone.pty_bytes(3), b"\x1b[I");

    phone.desktop_attach().await;

    phone.peer.set_nonblocking(false).unwrap();
    phone.peer.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
    let mut peer = phone.peer.try_clone().unwrap();
    let told = tokio::task::spawn_blocking(move || {
        let mut told = [0; 3];
        peer.read_exact(&mut told).map(|()| told)
    });
    assert_eq!(&told.await.unwrap().expect("no focus report"), b"\x1b[O");
    finish(phone).await;
}

/// Two inventories may not pass each other on the way to a client: the one it
/// is left with must be the newest. Each is read and queued as one step, so
/// one that has to wait is read after the wait.
#[tokio::test]
async fn an_inventory_is_read_in_the_same_turn_it_is_sent() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let session = phone.fixture.left_session;
    let before = phone.generation().await;
    let server = phone.fixture.server.clone();
    let earlier = server.remote_control.inventory_order.lock().await;

    let writer = Arc::clone(&phone.fixture.writer);
    let window_id = phone.fixture.source_window;
    let mut desktop =
        ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
    let notice = session_access::notify_desktop_window(&server, window_id);
    let answer = dispatch_message(stamped_key(session, b"stale", before + 7), &mut desktop);
    tokio::pin!(notice, answer);
    assert!(futures_util::poll!(&mut notice).is_pending());
    assert!(futures_util::poll!(&mut answer).is_pending());
    phone.authority().await.lock().unwrap().revoke();
    drop(earlier);
    tokio::join!(notice, answer);

    for sent in ["the notice", "the answer to a fenced key"] {
        let frame = next_frame(&mut phone.fixture.client_read, sent).await;
        let ServerMessage::SessionControls { generations, .. } = frame else {
            panic!("expected {sent}, got {frame:?}")
        };
        assert_eq!(generations.get(&session), Some(&(before + 1)), "{sent} is out of date");
    }
    finish(phone).await;
}

/// An exclusive `Hello` moves the generation of every session of its window,
/// and the attach that follows it does not move it again.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_new_connections_hello_fences_what_came_before_it() {
    let mut phone = phone(64 * 1024).await;
    let server = phone.fixture.server.clone();
    let (window, session) = (phone.fixture.source_window, phone.fixture.left_session);
    let sessions = [session, phone.fixture.right_session];
    let generations = async || {
        let live = server.live_sessions.read().await;
        sessions.map(|id| live[&id].handles.input_authority.lock().unwrap().generation())
    };
    let before = generations().await;
    detach_client_window(window, &server, &phone.fixture.writer, false).await;

    let (writer, _client) = ci_test_writer();
    let conn = ConnState { server: &server, writer: &writer };
    let hello = ClientMessage::bare_hello(Some(window));
    let assigned = claim_hello_window(hello, conn, &ControllerIdentity::Local, None).await;
    assert_eq!(assigned, Some(window));
    assert_eq!(generations().await, before.map(|generation| generation + 1));

    phone.fixture.writer = writer;
    phone.desktop_attach().await;
    phone.assert_attach_fenced(before[0]).await;
    assert_eq!(generations().await, before.map(|generation| generation + 1));
    finish(phone).await;
}

/// A phone's claim that was allowed before the desktop arrived, and is granted
/// only after, is refused.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_claim_checked_before_a_desktops_hello_is_refused_after_it() {
    use futures_util::FutureExt as _;
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    assert!(matches!(phone.read().await, Response::Frame { .. }));
    let authority = phone.authority().await;
    let server = phone.fixture.server.clone();
    let window = phone.fixture.source_window;
    let writer = Arc::clone(
        &server.live_sessions.read().await[&phone.fixture.left_session].handles.pty_write,
    );
    let policy = server.window_shares.write().await;
    let message =
        Request::Claim { request_id: phone.id(), attachment_id: phone.attachment.clone() };
    let hello_then_release = || {
        // It fences first, and then waits for the held policy to say so.
        let fenced = mobile_control::desktop_attached(&server, window).now_or_never();
        assert!(fenced.is_none());
        drop(policy);
    };
    let result =
        request_blocked_on_policy(&mut phone.socket, &message, &writer, hello_then_release).await;
    assert!(matches!(result, Response::Refused { reason: Refusal::ControlLost, .. }));
    assert!(authority.lock().unwrap().holder(std::time::Instant::now()).is_none());
    finish(phone).await;
}

/// The answer to fenced input goes to whoever sent it and to nobody else, and
/// only to a connection of the window that opted in.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn only_the_opted_in_sender_of_fenced_input_is_answered() {
    async fn is_told<R: tokio::io::AsyncRead + Unpin>(reader: &mut R) -> bool {
        let quiet = std::time::Duration::from_millis(200);
        tokio::time::timeout(quiet, read_message::<ServerMessage, _>(reader)).await.is_ok()
    }
    let mut phone = phone(64 * 1024).await;
    let session = phone.fixture.left_session;
    let window_id = phone.fixture.source_window;
    let server = phone.fixture.server.clone();
    let mut other = add_transfer_viewer(&phone.fixture).await;
    let stale = || stamped_key(session, b"stale", 99);

    // Not opted in.
    dispatch_message(stale(), &mut phone.desktop()).await;
    assert!(!is_told(&mut phone.fixture.client_read).await, "a client that never opted in");

    {
        let mut shares = server.window_shares.write().await;
        for participant in shares.get_mut(&window_id).unwrap().participants.values_mut() {
            participant.session_controls = SessionControlSupport::Supported;
        }
    }
    dispatch_message(stale(), &mut phone.desktop()).await;
    assert!(is_told(&mut phone.fixture.client_read).await, "the sender");
    assert!(!is_told(&mut other.client_read).await, "another participant");

    // Displaced: out of the share, its sink still in place for a moment.
    let gone = Arc::clone(&other.writer);
    server
        .window_shares
        .write()
        .await
        .get_mut(&window_id)
        .unwrap()
        .remove_participant_by_writer(&gone);
    let mut displaced =
        ClientDispatchContext { server: &server, writer: &gone, window_id, is_remote: true };
    dispatch_message(stale(), &mut displaced).await;
    assert!(!is_told(&mut other.client_read).await, "a displaced connection");
    assert!(!is_told(&mut phone.fixture.client_read).await, "the window it lost");
    phone.assert_pty_idle();
    finish(phone).await;
}

/// The phone lets go while the program is not reading, so the restore waits
/// to report focus first. The desktop resizes meanwhile and has its new size;
/// neither the late restore nor an attach that names no grid may then bring
/// back the one from before it.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_late_restore_does_not_undo_a_newer_desktop_resize() {
    for attaches in [false, true] {
        let (mut phone, _) = phone_at_its_own_size().await;
        let server = phone.fixture.server.clone();
        let session_id = phone.fixture.left_session;
        let writer = Arc::clone(&server.live_sessions.read().await[&session_id].handles.pty_write);
        let busy = writer.lock().await;
        phone.authority().await.lock().unwrap().revoke();
        let restore = mobile_control::after_control_change(&server, session_id);
        tokio::pin!(restore);
        assert!(futures_util::poll!(&mut restore).is_pending());

        let size = TerminalSize { cols: 120, rows: 40, ..DESKTOP };
        dispatch_message(ClientMessage::Resize { session_id, size }, &mut phone.desktop()).await;
        await_winsize(&phone, (120, 40)).await;
        if attaches {
            let no_grid = TerminalSize::default();
            handle_attach_sessions(&[session_id], &[no_grid], &mut phone.desktop()).await;
        }
        drop(busy);
        restore.await;

        assert_eq!(phone.winsize(), (120, 40), "attaches={attaches}");
        assert_eq!(grid(phone.read().await), (120, 40), "attaches={attaches}");
        finish(phone).await;
    }
}

/// Wait out the resize pacer: the PTY reaches `size`.
async fn await_winsize(phone: &Phone, size: (u16, u16)) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while phone.winsize() != size {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the resize was never applied");
}

/// A tablet takes control of a session a phone had at 40x10, and keeps the
/// size.
fn tablet_takes_the_size(authority: &crate::session_control::SharedAuthority) {
    let (now, tablet) = (std::time::Instant::now(), crate::session_control::ConnectionId(7));
    let mut input = authority.lock().unwrap();
    let epoch = input.claim(tablet, "tablet".into(), now).unwrap();
    let current = TerminalSize { cols: 40, rows: 10, ..DESKTOP };
    input.begin_geometry_override(tablet, epoch, current, now).unwrap();
}

/// An attach ends a phone's control and then waits for the terminal. Another
/// device takes control and the size before it gets there. The attach's size
/// waits for that to end, with or without a grid of its own: without one it is
/// the desktop size the phone had first replaced.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn an_attach_does_not_resize_under_a_phone_that_took_control_again() {
    let wide = TerminalSize { cols: 140, rows: 50, ..DESKTOP };
    for (asked, restored) in [(wide, (140, 50)), (TerminalSize::default(), (100, 30))] {
        let (phone, _) = phone_at_its_own_size().await;
        let session = phone.fixture.left_session;
        let (server, authority) = (phone.fixture.server.clone(), phone.authority().await);
        let images = {
            let sessions = server.live_sessions.read().await;
            Arc::clone(&sessions[&session].handles.terminal_images)
        };
        let during = phone.generation().await;
        let busy = images.lock().await;
        let (host, writer) = (server.clone(), Arc::clone(&phone.fixture.writer));
        let window_id = phone.fixture.source_window;
        let attach = tokio::spawn(async move {
            let mut desktop = ClientDispatchContext {
                server: &host,
                writer: &writer,
                window_id,
                is_remote: false,
            };
            handle_attach_sessions(&[session], &[asked], &mut desktop).await;
        });
        while phone.generation().await == during {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        tablet_takes_the_size(&authority);
        drop(busy);
        attach.await.unwrap();

        let live = &server.live_sessions;
        assert!(session_attached(live, session, &phone.fixture.writer).await);
        assert_eq!(phone.winsize(), (40, 10), "the attach resized under the phone");

        authority.lock().unwrap().revoke();
        mobile_control::after_control_change(&server, session).await;
        assert_eq!(phone.winsize(), restored);
        finish(phone).await;
    }
}

/// Taking the size to restore and applying it are one turn in the session's
/// replay order, which an attach holds while it resizes. The attach here is
/// the test holding the order: the restore must not have started, and what
/// the attach leaves stands.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_restore_waits_for_an_attach_that_is_under_way() {
    let (phone, _) = phone_at_its_own_size().await;
    let server = phone.fixture.server.clone();
    let session = phone.fixture.left_session;
    let authority = phone.authority().await;
    let order = {
        let sessions = server.live_sessions.read().await;
        Arc::clone(&lock_sinks(&sessions[&session].handles.client_writer).replay_order)
    };
    let attaching = order.lock().await;
    authority.lock().unwrap().revoke();
    let restore = mobile_control::after_control_change(&server, session);
    tokio::pin!(restore);
    let early = tokio::time::timeout(std::time::Duration::from_millis(100), &mut restore).await;
    assert!(early.is_err(), "the restore did not wait");
    assert_eq!(phone.winsize(), (40, 10));

    let now = std::time::Instant::now();
    assert!(authority.lock().unwrap().take_geometry_restore(now).is_some(), "already taken");
    let wide = TerminalSize { cols: 140, rows: 50, ..DESKTOP };
    apply_session_resize(session, wide, &server.live_sessions).await;
    drop(attaching);
    restore.await;

    assert_eq!(phone.winsize(), (140, 50));
    finish(phone).await;
}

/// A connection displaced while the answer to its fenced key waits its turn
/// is not told who controls the window it lost.
// @lat: [[server#Server#Sessions#Detach and Reattach#An attach moves the input generation only to end control]]
#[tokio::test]
async fn a_connection_displaced_while_its_answer_waits_is_told_nothing() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    let server = phone.fixture.server.clone();
    let (session, window_id) = (phone.fixture.left_session, phone.fixture.source_window);
    let writer = Arc::clone(&phone.fixture.writer);
    let mut desktop =
        ClientDispatchContext { server: &server, writer: &writer, window_id, is_remote: false };
    let earlier = server.remote_control.inventory_order.lock().await;
    let answer = dispatch_message(stamped_key(session, b"stale", 99), &mut desktop);
    tokio::pin!(answer);
    assert!(futures_util::poll!(&mut answer).is_pending());

    server.window_shares.write().await.remove(&window_id);
    drop(earlier);
    answer.await;

    let told = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        read_message::<ServerMessage, _>(&mut phone.fixture.client_read),
    );
    assert!(told.await.is_err(), "a displaced connection was sent the inventory");
    finish(phone).await;
}

#[tokio::test]
async fn displacement_during_inventory_collection_suppresses_the_reply() {
    let mut phone = phone(64 * 1024).await;
    opt_in(&mut phone.fixture).await;
    {
        let desktop = phone.desktop();
        let busy = desktop.server.workspace_manager.write().await;
        let answer = session_access::send_inventory(&desktop);
        tokio::pin!(answer);
        assert!(futures_util::poll!(&mut answer).is_pending());
        desktop.server.window_shares.write().await.remove(&desktop.window_id);
        drop(busy);
        answer.await;
    }
    let told = tokio::time::timeout(
        std::time::Duration::from_millis(200),
        read_message::<ServerMessage, _>(&mut phone.fixture.client_read),
    );
    assert!(told.await.is_err(), "the old connection received control details");
    finish(phone).await;
}
