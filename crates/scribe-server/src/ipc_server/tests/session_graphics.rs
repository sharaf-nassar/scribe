use super::session_observer::{request, response};
use super::*;
use scribe_remote_core::session::{Refusal, Request, Response};

/// The live-session handles one graphics scenario reaches for, cloned once.
struct Handles {
    writer: Arc<Mutex<tokio::io::WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>,
    term: Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    images: SessionImageState,
    commit: SessionCommit,
    gate: Arc<crate::session_exit::SessionExitGate>,
}

async fn graphics_fixture() -> (TransferFixture, scribe_pty::async_fd::AsyncPtyFd, Handles) {
    let fixture = transfer_fixture([None, None]).await;
    let handles = {
        let sessions = fixture.server.live_sessions.read().await;
        let session = sessions.get(&fixture.left_session).unwrap();
        let mut sharing = lock_image_sharing(&session.handles.image_sharing);
        sharing.set_master_enabled(true);
        sharing.latch(TerminalImageCapabilities::V1);
        Handles {
            writer: Arc::clone(&session.handles.pty_write),
            term: Arc::clone(&session.handles.term),
            images: Arc::clone(&session.handles.terminal_images),
            commit: Arc::clone(&session.handles.term_commit),
            gate: Arc::clone(&session.handles.exit_gate),
        }
    };
    let fd = fixture.slaves.first().unwrap().try_clone().unwrap();
    let mut attributes = rustix::termios::tcgetattr(&fd).unwrap();
    attributes.make_raw();
    rustix::termios::tcsetattr(&fd, rustix::termios::OptionalActions::Now, &attributes).unwrap();
    let slave = scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap();
    (fixture, slave, handles)
}

/// Poll until `done` holds, bounded so a regression fails instead of hanging.
async fn wait_until<F: Future<Output = bool>>(mut done: impl FnMut() -> F) {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while !done().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

async fn wait_for_placements(images: &SessionImageState, count: usize) {
    wait_until(|| async { images.lock().await.state().placement_count == count }).await;
}

/// Send `message`, require that it does not complete on its own within
/// 200 ms, run `release`, then return the eventual response.
async fn blocked_read(
    socket: &mut tokio::io::DuplexStream,
    message: &Request,
    release: impl FnOnce(),
) -> Response {
    let reading = request(socket, message);
    tokio::pin!(reading);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), &mut reading).await.is_err(),
        "a partially flushed synchronized update must not become a mobile frame"
    );
    release();
    reading.await
}

fn frame_text(frame: &scribe_remote_core::frame::Frame) -> String {
    frame.lines.iter().flatten().map(|run| run.cell.text.as_str()).collect()
}

/// One attached session-profile connection over an in-memory duplex.
struct Phone {
    socket: tokio::io::DuplexStream,
    worker: tokio::task::JoinHandle<()>,
    attachment: String,
    /// Held so the server side sees a live revocation channel until `finish`.
    _revocation: remote::SeverSender,
}

impl Phone {
    async fn attach(fixture: &TransferFixture, connection: u64) -> Self {
        let (mut socket, host) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(host);
        let (revocation, severed) = tokio::sync::oneshot::channel();
        let server = fixture.server.clone();
        let worker = tokio::spawn(async move {
            let identity = session_access::ObserverIdentity {
                connection: crate::session_control::ConnectionId(connection),
                label: "phone",
            };
            session_access::serve(read, write, &server, severed, identity).await;
        });
        assert!(matches!(response(&mut socket).await, Response::Welcome { .. }));
        let session_id = fixture.left_session.to_full_string();
        let attached = request(&mut socket, &Request::Attach { request_id: 1, session_id }).await;
        let Response::Attached { attachment_id, .. } = attached else { panic!("attach failed") };
        Self { socket, worker, attachment: attachment_id, _revocation: revocation }
    }

    fn read(&self, request_id: u64, images: bool) -> Request {
        Request::Read {
            request_id,
            attachment_id: self.attachment.clone(),
            history_offset: 0,
            images,
        }
    }

    async fn read_frame(&mut self, request_id: u64, images: bool) -> Response {
        let message = self.read(request_id, images);
        request(&mut self.socket, &message).await
    }

    async fn finish(self) {
        drop(self.socket);
        self.worker.await.unwrap();
    }
}

// @lat: [[test#Test Harness#Mobile Image Commit Boundary]]
#[tokio::test]
async fn blocked_image_reply_never_exposes_new_text_with_old_images() {
    let (_fixture, mut slave, handles) = graphics_fixture().await;
    let held_reply = handles.writer.lock().await;
    let before = handles.commit.get();
    slave.write_all(b"\x1b_Ga=T,f=24,s=1,v=1,i=7;AQID\x1b\\marker").await.unwrap();
    wait_until(|| async { handles.commit.get() != before }).await;

    // Match the observer's lock order. A PTY reply cannot delay publication
    // while leaving a reader free to capture text from a newer image state.
    let images = tokio::time::timeout(std::time::Duration::from_secs(1), handles.images.lock())
        .await
        .unwrap();
    let terminal = handles.term.lock().await;
    let frame = crate::session_frame::capture(&terminal, 0).unwrap();
    assert!(frame_text(&frame).contains("marker"));
    assert_eq!(images.state().definition_count, 1, "text and image state must commit together");
    drop(terminal);
    drop(images);
    drop(held_reply);
}

/// How a blocked checkpoint read is unblocked.
#[derive(Clone, Copy)]
enum Unblock {
    /// Drop the held PTY writer so the sync timeout can flush the frame.
    ReleaseWriter,
    /// Cancel the session so the read ends with a typed refusal.
    CancelSession,
}

/// Start a synchronized update whose graphics query flushes a partial Term,
/// attach a phone, and return the read that must stay blocked until `unblock`.
async fn read_during_checkpoint(unblock: Unblock) -> Response {
    let (fixture, mut slave, handles) = graphics_fixture().await;
    let mut held_reply = Some(handles.writer.lock().await);
    let before = handles.commit.get();
    // A query cuts the synchronized stream and flushes a partial Term for
    // graphics observation, but creates no definition to trigger image refusal.
    slave.write_all(b"\x1b[?2026hpartial\x1b_Ga=q,f=24,s=1,v=1,i=7;AQID\x1b\\").await.unwrap();
    wait_until(|| async { handles.commit.get() != before }).await;
    assert_eq!(handles.images.lock().await.state().definition_count, 0);
    let mut phone = Phone::attach(&fixture, 88).await;
    let message = phone.read(2, false);
    let release = || match unblock {
        Unblock::ReleaseWriter => drop(held_reply.take()),
        Unblock::CancelSession => handles.gate.cancel(),
    };
    let result = blocked_read(&mut phone.socket, &message, release).await;
    drop(held_reply.take());
    phone.finish().await;
    result
}

// @lat: [[test#Test Harness#Mobile Image Commit Boundary]]
#[tokio::test]
async fn mobile_view_waits_for_a_graphics_checkpoint_sync_interval_to_finish() {
    let result = read_during_checkpoint(Unblock::ReleaseWriter).await;
    let Response::Frame { frame, .. } = result else { panic!("unexpected read result {result:?}") };
    assert!(frame_text(&frame).contains("partial"));
}

// @lat: [[test#Test Harness#Mobile Image Commit Boundary]]
#[tokio::test]
async fn cancelled_session_ends_a_blocked_mobile_read() {
    let result = read_during_checkpoint(Unblock::CancelSession).await;
    assert!(matches!(result, Response::Refused { reason: Refusal::SessionNotFound, .. }));
}

#[tokio::test]
async fn image_frames_and_pixel_pulls_are_scene_scoped_and_bounded() {
    let (fixture, mut slave, handles) = graphics_fixture().await;
    // One 2x1 opaque RGB image: AQIDBAUG is base64 for pixels (1,2,3),(4,5,6).
    slave.write_all(b"\x1b_Ga=T,f=24,s=2,v=1,i=9;AQIDBAUG\x1b\\after").await.unwrap();
    wait_for_placements(&handles.images, 1).await;
    let mut phone = Phone::attach(&fixture, 89).await;
    let text_only = phone.read_frame(2, false).await;
    assert!(matches!(text_only, Response::Refused { reason: Refusal::ImagesUnavailable, .. }));
    let Response::Frame { frame, .. } = phone.read_frame(3, true).await else {
        panic!("missing image frame")
    };
    let scene = frame.images.as_ref().expect("scene travels with the text");
    assert_eq!((scene.definitions.len(), scene.placements.len()), (1, 1));
    assert!(scene.within_budget);
    let definition = &scene.definitions[0];
    let attachment = phone.attachment.clone();
    let pull = |request_id, offset, length| Request::Pixels {
        request_id,
        attachment_id: attachment.clone(),
        revision: scene.revision,
        image_id: definition.id.0,
        generation: definition.generation.0,
        offset,
        length,
    };
    let chunk = |response| match response {
        Response::Pixels { data, final_chunk, .. } => (data.as_slice().to_vec(), final_chunk),
        other => panic!("expected pixels, got {other:?}"),
    };
    let first = chunk(request(&mut phone.socket, &pull(4, 0, 4)).await);
    assert_eq!((first.0.as_slice(), first.1), (&[1, 2, 3, 255][..], false));
    let last = chunk(request(&mut phone.socket, &pull(5, 4, 4)).await);
    assert_eq!((last.0.as_slice(), last.1), (&[4, 5, 6, 255][..], true));
    assert!(matches!(
        request(&mut phone.socket, &pull(6, 4, 5)).await,
        Response::Refused { reason: Refusal::InvalidRequest, .. }
    ));
    slave.write_all(b"\x1b_Ga=d,d=I,i=9\x1b\\").await.unwrap();
    wait_until(|| async { handles.images.lock().await.state().definition_count == 0 }).await;
    assert!(matches!(
        request(&mut phone.socket, &pull(7, 0, 4)).await,
        Response::Refused { reason: Refusal::StaleScene, .. }
    ));
    phone.finish().await;
}

#[tokio::test]
async fn idle_resize_commits_image_clipping_without_another_pty_read() {
    let (fixture, mut slave, handles) = graphics_fixture().await;
    slave.write_all(b"\x1b[10;10H\x1b_Ga=T,f=24,s=1,v=1,i=7;AQID\x1b\\").await.unwrap();
    wait_for_placements(&handles.images, 1).await;
    let size = TerminalSize { cols: 4, rows: 4, cell_width: 8, cell_height: 16 };
    assert!(apply_session_resize(fixture.left_session, size, &fixture.server.live_sessions).await);
    assert_eq!(
        handles.images.lock().await.state().placement_count,
        0,
        "resize effects must reach canonical images on a quiet session"
    );
}

#[tokio::test]
async fn sync_timeout_commits_image_erasure_with_the_text_flush() {
    let (_fixture, mut slave, handles) = graphics_fixture().await;
    slave.write_all(b"\x1b_Ga=T,f=24,s=1,v=1,i=7;AQID\x1b\\marker").await.unwrap();
    wait_for_placements(&handles.images, 1).await;
    slave.write_all(b"\x1b[?2026h\x1b[2J").await.unwrap();
    // Every observation takes the image lock before the Term lock, so the text
    // and the scene are read from one committed state.
    wait_until(|| async {
        let scene = handles.images.lock().await;
        let terminal = handles.term.lock().await;
        let frame = crate::session_frame::capture(&terminal, 0).unwrap();
        let erased = !frame_text(&frame).contains("marker");
        if erased {
            assert_eq!(
                scene.state().placement_count,
                0,
                "sync-timeout image effects must commit with the text"
            );
        }
        erased
    })
    .await;
}

// @lat: [[terminal-images#Terminal Images#Image State Across Handoff]]
#[tokio::test]
async fn handoff_restores_the_exact_latch_before_a_viewer_reconnects() {
    use scribe_common::terminal_images::TerminalImageFeatures;

    let sender = transfer_fixture([None, None]).await;
    let subset = TerminalImageCapabilities {
        runtime_enabled: true,
        features: TerminalImageFeatures::from_bits(
            TerminalImageFeatures::KITTY_RGB | TerminalImageFeatures::KITTY_CLASSIC_PLACEMENT,
        ),
    };
    let images = {
        let sessions = sender.server.live_sessions.read().await;
        let left = &sessions[&sender.left_session].handles;
        let right = &sessions[&sender.right_session].handles;
        lock_image_sharing(&left.image_sharing).latch(subset);
        lock_image_sharing(&right.image_sharing).latch(TerminalImageCapabilities::V1);
        Arc::clone(&left.terminal_images)
    };
    drop(images.lock().await.process_bytes(b"\x1b_Ga=T,f=24,s=3,v=1,i=7,m=1;AQID\x1b\\").unwrap());
    let (exported, _) = serialize_live_for_handoff(&sender.server.live_sessions).await;
    let bytes = rmp_serde::to_vec_named(&exported).unwrap();
    let decoded: Vec<HandoffSession> = rmp_serde::from_slice(&bytes).unwrap();
    let receiver = transfer_fixture_with_handoff([None, None], |sessions| {
        for session in decoded {
            let index = usize::from(session.session_id == sender.right_session);
            sessions[index].image_state = session.image_state;
        }
    })
    .await;
    let restored = {
        let sessions = receiver.server.live_sessions.read().await;
        let left = &sessions[&receiver.left_session].handles;
        let right = &sessions[&receiver.right_session].handles;
        assert_eq!(lock_image_sharing(&left.image_sharing).effective(), subset);
        assert_eq!(
            lock_image_sharing(&right.image_sharing).effective(),
            TerminalImageCapabilities::V1
        );
        Arc::clone(&left.terminal_images)
    };
    let fd = receiver.slaves[0].try_clone().unwrap();
    let mut slave = scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap();
    slave.write_all(b"\x1b_Gm=1;BAUG\x1b\\\x1b_Gm=0;BwgJ\x1b\\").await.unwrap();
    wait_for_placements(&restored, 1).await;
}

/// A server that predates the carried latch hands over a scene alone. Its
/// placements must follow the text until a viewer reconnects and latches.
// @lat: [[terminal-images#Terminal Images#Image State Across Handoff#Live upgrade wiring]]
#[tokio::test]
async fn an_unlatched_restored_scene_follows_the_grid_and_publishes_nothing() {
    let mut sender = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1());
    let commit = sender.process_bytes(b"\x1b_Ga=T,f=24,s=1,v=1,i=7;AQID\x1b\\").unwrap();
    drop(sender.commit_mutations(&commit).unwrap());
    let mut state = sender.export_handoff(&mut |image| sender.canonical_rgba(image)).state;
    for record in &mut state.records {
        if let TerminalImageReplayMessage::Placement { placement, .. } = record {
            (placement.anchor.row, placement.anchor.column) = (9, 9);
        }
    }
    let mut receiver = transfer_fixture_with_handoff([None, None], |sessions| {
        for session in sessions {
            session.image_state = Some(state.clone());
        }
    })
    .await;
    let [scrolled, resized] = {
        let sessions = receiver.server.live_sessions.read().await;
        [receiver.left_session, receiver.right_session].map(|id| {
            let handles = &sessions[&id].handles;
            assert!(!lock_image_sharing(&handles.image_sharing).is_latched());
            Arc::clone(&handles.terminal_images)
        })
    };
    assert_eq!(scrolled.lock().await.state().placement_count, 1);

    let size = TerminalSize { cols: 4, rows: 4, cell_width: 8, cell_height: 16 };
    assert!(
        apply_session_resize(receiver.right_session, size, &receiver.server.live_sessions).await
    );
    assert_eq!(resized.lock().await.state().placement_count, 0, "a resize left a stale placement");

    let fd = receiver.slaves[0].try_clone().unwrap();
    let mut slave = scribe_pty::async_fd::AsyncPtyFd::new(fd).unwrap();
    slave.write_all("\r\n".repeat(100).as_bytes()).await.unwrap();
    wait_for_placements(&scrolled, 0).await;
    slave.write_all(b"done").await.unwrap();
    loop {
        match next_frame(&mut receiver.client_read, "text after the scroll").await {
            ServerMessage::PtyOutput { data, .. } if data.ends_with(b"done") => break,
            ServerMessage::TerminalImageLive { .. } | ServerMessage::TerminalImageReplay { .. } => {
                panic!("an unlatched session published its scene")
            }
            _ => {}
        }
    }
}

#[tokio::test]
async fn restored_latch_follows_the_sender_and_the_master_switch_not_the_scene() {
    let mut sender = PtyTerminalImageState::new(TerminalImageProcessPolicy::v1());
    drop(sender.process_bytes(b"\x1b_Ga=T,f=24,s=2,v=1,i=7,m=1;AQID\x1b\\\x1b_Gm=0;BA").unwrap());
    let state = sender.export_handoff(&mut |_| None).state;
    let bytes = rmp_serde::to_vec_named(&state).unwrap();
    let mut legacy: crate::terminal_image_handoff::SessionImageHandoff =
        rmp_serde::from_slice(&bytes).unwrap();
    let id = SessionId::new();
    let (_, _, legacy_sharing) = new_session_image_seam(id, 8, 16, Some(&legacy), true);
    assert!(!lock_image_sharing(&legacy_sharing).is_latched());

    legacy.latched = Some(TerminalImageCapabilities::V1);
    // A burst without its commit is refused; what was negotiated still holds.
    let mut refused = legacy.clone();
    refused.records.pop();
    let (refused_images, _, refused_sharing) =
        new_session_image_seam(id, 8, 16, Some(&refused), true);
    assert!(refused_images.lock().await.validation_pending_kitty_decode_state().is_none());
    assert_eq!(lock_image_sharing(&refused_sharing).effective(), TerminalImageCapabilities::V1);

    let (images, _, sharing) = new_session_image_seam(id, 8, 16, Some(&legacy), false);
    assert!(!lock_image_sharing(&sharing).is_latched());
    let mut images = images.lock().await;
    assert!(images.validation_pending_kitty_decode_state().is_none());
    let commit = images.process_bytes_with_policy(b"UG\x1b\\", false).unwrap();
    assert!(matches!(commit.outputs.as_slice(), [SessionTerminalOutput::Image { .. }]));
    assert!(!images.holds_image_resources());
}
