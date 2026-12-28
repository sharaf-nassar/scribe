//! Whose clipboard an OSC 52 request of a shared session reaches: the
//! connection driving the session, and the window's controller only when
//! nobody is.
//!
//! The story these pin is a remote desktop that creates a window on this
//! machine. The owning machine's client then opens that window by itself and,
//! being local, becomes its controller, so every copy the remote user made
//! went to a clipboard in another room.

use super::reader_replies::{
    Asked, Controller, LAPTOP, READ, WRITE, expect_empty_clipboard_replies, program,
    program_hears_nothing, prompt_for_everything, reload_clipboard_policy,
};
use super::*;
use scribe_common::config::{ClipboardMode, ClipboardPolicyConfig};
use scribe_common::protocol::ClipboardDecision;

impl Controller {
    /// Claim the fixture's window as `who` with `intent` and attach its left
    /// session, both through the frames' own handlers.
    pub(super) async fn joins(
        fixture: &TransferFixture,
        who: ControllerIdentity,
        intent: ClaimIntent,
    ) -> Self {
        let (writer, client) = ci_test_writer();
        if matches!(who, ControllerIdentity::Remote { .. }) {
            writer.set_remote_device(LAPTOP);
        }
        writer.queue().set_capability(Cap::ClipboardGating, true);
        let claim = HelloClaim {
            requested_window_id: Some(fixture.source_window),
            intent,
            terminal_images: TerminalImageCapabilities::default(),
            controller: &who,
        };
        let window = handle_client_hello(claim, &fixture.server, &writer).await;
        assert_eq!(window, fixture.source_window, "the claim landed on another window");
        let joined = Self::over(fixture, (writer, client));
        let attach = ClientMessage::AttachSessions {
            session_ids: vec![fixture.left_session],
            dimensions: Vec::new(),
        };
        joined.sends(attach).await;
        joined
    }

    pub(super) async fn sends(&self, msg: ClientMessage) {
        let mut context = ClientDispatchContext {
            server: &self.server,
            writer: &self.writer,
            window_id: self.window_id,
            is_remote: self.writer.remote_device().is_some(),
        };
        dispatch_message(msg, &mut context).await;
    }

    pub(super) async fn types(&self, session_id: SessionId) {
        let data = b"x".to_vec();
        self.sends(ClientMessage::KeyInput {
            session_id,
            data,
            dismisses_attention: false,
            generation: None,
        })
        .await;
    }
}

/// The left session of a window `laptop` created and typed in, which the
/// owning machine's client then opened without anyone using it, and the
/// session's program.
pub(super) struct Adopted {
    pub(super) fixture: TransferFixture,
    pub(super) program: scribe_pty::async_fd::AsyncPtyFd,
    pub(super) laptop: Controller,
    pub(super) owner: Controller,
}

pub(super) fn remote() -> ControllerIdentity {
    ControllerIdentity::Remote { device_name: "laptop".to_owned() }
}

/// The left session of a window nobody holds, on a machine that shares its
/// windows, under `policy`.
pub(super) async fn unheld_window(policy: ClipboardPolicyConfig) -> TransferFixture {
    let fixture = transfer_fixture([None, None]).await;
    fixture.server.remote_control.sharing.lock().unwrap().mode =
        scribe_config::SharingMode::FreeForAll;
    detach_client_window(fixture.source_window, &fixture.server, &fixture.writer, false).await;
    reload_clipboard_policy(&fixture, policy).await;
    fixture
}

pub(super) fn adopted(
    policy: ClipboardPolicyConfig,
) -> std::pin::Pin<Box<dyn Future<Output = Adopted> + Send>> {
    Box::pin(async move {
        let fixture = unheld_window(policy).await;
        let (_writer, program) = program(&fixture).await;
        let laptop = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
        laptop.types(fixture.left_session).await;
        let owner = Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Join).await;
        Adopted { fixture, program, laptop, owner }
    })
}

/// Copies and reads allowed. No burst window, so nothing but a standing answer
/// can stand in for a prompt.
pub(super) fn allowing() -> ClipboardPolicyConfig {
    ClipboardPolicyConfig {
        read_mode: ClipboardMode::Allow,
        write_mode: ClipboardMode::Allow,
        burst_window_ms: 0,
        ..ClipboardPolicyConfig::default()
    }
}

/// The copy goes to the person working in the session, on their machine, and
/// to nobody else, with nobody asked when the policy allows copies. Once someone at
/// the owning machine types in the window it is their session to copy from.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_copy_goes_to_whoever_is_driving_the_session() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;

    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    assert!(owner.is_left_alone().await, "the machine nobody is at was served the copy");

    owner.types(fixture.left_session).await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write);
    assert!(laptop.is_left_alone().await, "a copy reached two clipboards");
}

/// A guest's key is waiting on the PTY itself, after taking the writer lock.
/// A copy made before that key starts still belongs to the previous typist.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_copy_stays_with_the_typist_while_another_key_waits_on_the_pty() {
    use futures_util::FutureExt as _;

    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    let id = fixture.left_session;
    owner.types(id).await;
    let writer = Arc::clone(&fixture.server.live_sessions.read().await[&id].handles.pty_write);
    let mut held = writer.lock().await;
    let filler = vec![b'a'; 4096];
    assert!(held.write(&filler).await.unwrap() > 0);
    while let Some(result) = held.write(&filler).now_or_never() {
        assert!(result.unwrap() > 0);
    }
    drop(held);

    let mut key = Box::pin(laptop.types(id));
    assert!(key.as_mut().now_or_never().is_none());
    assert!(writer.try_lock().is_err(), "the key never reached the PTY writer");
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write);
    drop(key);
    assert!(laptop.is_left_alone().await, "a blocked key took the copy");
}

/// Read the program's input until it has been sent `needle`.
pub(super) async fn program_reads(program: &mut scribe_pty::async_fd::AsyncPtyFd, needle: &[u8]) {
    use tokio::io::AsyncReadExt as _;
    let mut seen = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !seen.windows(needle.len()).any(|window| window == needle) {
            let mut chunk = [0u8; 16];
            let len = program.read(&mut chunk).await.unwrap();
            seen.extend_from_slice(chunk.get(..len).unwrap());
        }
    })
    .await
    .expect("the program was never sent it");
}

/// Looking at a window is not driving it: the focus report a click produces
/// is input the program gets, but it moves no clipboard.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_focus_report_does_not_take_the_clipboard() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    // The program asks for focus reports and is told at once that it has none.
    program.write_all(b"\x1b[?1004h").await.unwrap();
    program_reads(&mut program, b"\x1b[O").await;
    let gained = ClientMessage::FocusChanged { gained: Some(fixture.left_session), lost: None };
    owner.sends(gained).await;
    program_reads(&mut program, b"\x1b[I").await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    assert!(owner.is_left_alone().await);
}

/// A remote desktop that typed and was then detached from the session is not
/// sent the next copy. It goes to the controller.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_copy_falls_back_to_the_controller_once_the_typist_is_gone() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    {
        let sessions = fixture.server.live_sessions.read().await;
        lock_sinks(&sessions[&fixture.left_session].handles.client_writer).detach(&laptop.writer);
    }
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write);
    assert!(laptop.is_left_alone().await, "a detached connection was sent a copy");
}

/// The share says who belongs to the window. One that typed and is out of it
/// is not sent the next copy, though its sink is still in place for the
/// moment between the two.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_typist_out_of_the_share_is_sent_no_copy() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    fixture
        .server
        .window_shares
        .write()
        .await
        .get_mut(&fixture.source_window)
        .unwrap()
        .remove_participant_by_writer(&laptop.writer)
        .unwrap();
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write);
    assert!(laptop.is_left_alone().await, "a connection out of the share was sent a copy");
}

/// A driving connection that cannot handle clipboard frames is passed over,
/// not left to swallow the request.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_typist_without_a_clipboard_is_passed_over() {
    let Adopted { fixture: _fixture, mut program, mut laptop, mut owner } =
        adopted(allowing()).await;
    laptop.writer.queue().set_capability(Cap::ClipboardGating, false);
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write);
    assert!(laptop.is_left_alone().await);
}

/// In prompt mode the person who will get the copy is the one asked, and the
/// only one whose answer counts. Their "always" is kept for their device, and
/// the owning machine is still asked about its own clipboard.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn the_prompt_for_a_copy_goes_to_the_connection_that_will_get_it() {
    let Adopted { fixture, mut program, mut laptop, mut owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(WRITE).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else { panic!("not prompted") };

    let allow = |decision| ClientMessage::ClipboardPromptResponse { request_id, decision };
    owner.sends(allow(ClipboardDecision::AllowOnce)).await;
    assert!(laptop.is_left_alone().await, "someone else's answer was taken");
    assert!(owner.is_left_alone().await, "someone else's answer was taken");
    laptop.sends(allow(ClipboardDecision::AlwaysAllow)).await;
    assert_eq!(laptop.asked().await, Asked::Write);
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write, "asked again after \"always allow\"");

    owner.types(fixture.left_session).await;
    program.write_all(WRITE).await.unwrap();
    assert!(
        matches!(owner.asked().await, Asked::Prompt(_)),
        "one device's \"always\" was spent on the owning machine's clipboard"
    );
}

/// A session has one prompt at a time. One left unanswered by whoever was
/// driving must not hold up, or decide, a request made for someone else.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn an_unanswered_prompt_does_not_hold_up_the_next_driver() {
    let Adopted { fixture, mut program, mut laptop, mut owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else { panic!("not prompted") };

    owner.types(fixture.left_session).await;
    program.write_all(WRITE).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    owner.answers(ClipboardDecision::AllowOnce).await;
    assert_eq!(owner.asked().await, Asked::Write);

    // The laptop's late answer names a request that is over.
    let late = ClientMessage::ClipboardPromptResponse {
        request_id,
        decision: ClipboardDecision::AllowOnce,
    };
    laptop.sends(late).await;
    assert!(laptop.is_left_alone().await && owner.is_left_alone().await);
}

/// The answer is used after it is given. A connection that lost the window in
/// between is sent nothing for it, and neither is anyone else.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn an_allow_is_worth_nothing_once_its_connection_lost_the_window() {
    let Adopted { fixture, mut program, mut laptop, mut owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else { panic!("not prompted") };
    {
        let sessions = fixture.server.live_sessions.read().await;
        let session = &sessions[&fixture.left_session];
        lock_sinks(&session.handles.client_writer).detach(&laptop.writer);
        let allow = ClipboardCommand::PromptResponse {
            request_id,
            decision: ClipboardDecision::AllowOnce,
            from: Arc::clone(&laptop.writer),
        };
        assert!(session.clipboard_command_tx.send(allow).is_ok());
    }
    expect_empty_clipboard_replies(&mut program, 1).await;
    assert!(laptop.is_left_alone().await && owner.is_left_alone().await);
}

/// Under take control only the controller types, so it is both the driver and
/// the fallback: a machine that takes the window over gets its copies though
/// the one before it typed last.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn under_take_control_a_copy_goes_to_the_controller() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } = adopted(allowing()).await;
    let mut taken =
        Controller::joins(&fixture, ControllerIdentity::Local, ClaimIntent::Takeover).await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(taken.asked().await, Asked::Write);
    assert!(laptop.is_left_alone().await);
}

/// This machine's "allow" for reads is its word about its own clipboard. A
/// guest typing in a window this machine is in too is asked before a program
/// is told what the guest's clipboard holds, and its own "always" is what
/// spares it the next prompt. This machine's clipboard is still read unasked
/// once someone here types.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_guests_clipboard_is_read_only_on_its_own_word() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else {
        panic!("the guest's clipboard was asked for with nobody asked");
    };
    assert!(owner.is_left_alone().await, "the paste asked a machine nobody is at");
    let decision = ClipboardDecision::AlwaysAllow;
    laptop.sends(ClientMessage::ClipboardPromptResponse { request_id, decision }).await;
    assert_eq!(laptop.asked().await, Asked::Read);

    owner.types(fixture.left_session).await;
    program.write_all(READ).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Read);
    laptop.types(fixture.left_session).await;
    program.write_all(READ).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Read, "asked again after \"always allow\"");
}

/// A remote desktop that has the window to itself is not a guest in it: the
/// policy it works under covers it, whether the share is open or it took the
/// window over.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_remote_with_the_window_to_itself_is_read_under_the_policy() {
    let Adopted { fixture, mut program, mut laptop, owner } = adopted(allowing()).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    program.write_all(READ).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Read);

    fixture.server.remote_control.sharing.lock().unwrap().mode =
        scribe_config::SharingMode::SingleController;
    let mut taken = Controller::joins(&fixture, remote(), ClaimIntent::Takeover).await;
    program.write_all(READ).await.unwrap();
    assert_eq!(taken.asked().await, Asked::Read);
}

/// Wait until the left session's terminal has taken in whether its program
/// tracks all pointer motion.
async fn program_tracks_motion(fixture: &TransferFixture, wanted: bool) {
    use alacritty_terminal::term::TermMode;
    let term = {
        let sessions = fixture.server.live_sessions.read().await;
        Arc::clone(&sessions[&fixture.left_session].handles.term)
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while term.lock().await.mode().contains(TermMode::MOUSE_MOTION) != wanted {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the terminal never took the mode in");
}

/// The pointer passing over the owning machine's window reaches a program that
/// tracks it, and does not take the copies: nobody has touched that window.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn the_pointer_passing_over_a_window_does_not_take_the_clipboard() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    let report = |data: &[u8]| ClientMessage::KeyInput {
        session_id: fixture.left_session,
        data: data.to_vec(),
        dismisses_attention: false,
        generation: None,
    };
    program.write_all(b"\x1b[?1003h").await.unwrap();
    program_tracks_motion(&fixture, true).await;
    owner.sends(report(b"\x1b[<35;10;4M")).await;
    program_reads(&mut program, b"\x1b[<35;10;4M").await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    assert!(owner.is_left_alone().await);

    owner.sends(report(b"\x1b[<0;10;4M")).await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(owner.asked().await, Asked::Write, "a click is someone using the window");

    // A program that asked for no motion is sent none by a pointer, so the
    // same bytes are something typed.
    program.write_all(b"\x1b[?1003l").await.unwrap();
    program_tracks_motion(&fixture, false).await;
    laptop.sends(report(b"\x1b[<35;10;4M")).await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
}

/// When whoever typed last cannot take a copy or has left, the desktop that
/// typed before them is driving, and not the window's controller, who never
/// typed.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_copy_goes_to_the_typist_before_last_when_the_last_one_leaves() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    let mut passer_by = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
    passer_by.types(fixture.left_session).await;
    program.write_all(WRITE).await.unwrap();
    assert_eq!(passer_by.asked().await, Asked::Write);

    passer_by.writer.queue().set_capability(Cap::ClipboardGating, false);
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    detach_client_window(passer_by.window_id, &fixture.server, &passer_by.writer, false).await;
    program.write_all(WRITE).await.unwrap();

    assert_eq!(laptop.asked().await, Asked::Write);
    assert!(owner.is_left_alone().await, "the controller was picked over a typist");
}

/// The read `guest` is sent next, once it has said "always" to the prompt
/// that comes before its first.
async fn read_with_consent(guest: &mut Controller) -> scribe_common::protocol::PromptId {
    loop {
        let (request_id, prompted) = next_frame_matching(&mut guest.client, |frame| match frame {
            ServerMessage::ClipboardPromptRequest { request_id, .. } => Some((request_id, true)),
            ServerMessage::ClipboardBridgeReadRequest { request_id, .. } => {
                Some((request_id, false))
            }
            _ => None,
        })
        .await;
        if !prompted {
            return request_id;
        }
        let decision = ClipboardDecision::AlwaysAllow;
        guest.sends(ClientMessage::ClipboardPromptResponse { request_id, decision }).await;
    }
}

/// A remote desktop's clipboard, given to a read while the share stood, must
/// not reach the program once the share has ended. The answer is parked on a
/// busy PTY when the owning machine stops sharing, which touches no session's
/// input authority.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_remotes_parked_answer_is_withheld_once_its_share_has_ended() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } = adopted(allowing()).await;
    let handles_of = |sessions: &HashMap<SessionId, LiveSession>| {
        let handles = &sessions[&fixture.left_session].handles;
        (Arc::clone(&handles.pty_write), Arc::clone(&handles.input_authority))
    };
    let (pty, authority) = handles_of(&*fixture.server.live_sessions.read().await);
    for share_ends in [false, true] {
        program.write_all(READ).await.unwrap();
        let request_id = read_with_consent(&mut laptop).await;
        let busy = pty.lock().await;
        let payload = Ok("cGVlcg==".to_owned());
        laptop.sends(ClientMessage::ClipboardBridgeReadReply { request_id, payload }).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if !share_ends {
            drop(busy);
            // The marker that the text does arrive while the share stands.
            program_reads(&mut program, b"\x1b]52;c;").await;
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let mut rest = [0; 64];
            let len = tokio::io::AsyncReadExt::read(&mut program, &mut rest).await.unwrap();
            assert!(len > 2, "the answer was withheld from a standing share");
            continue;
        }
        let before = authority.lock().unwrap().generation();
        reconcile_shares_for_mode_change(&fixture.server, SharingSnapshot::default()).await;
        assert_eq!(authority.lock().unwrap().generation(), before);
        drop(busy);
        expect_empty_clipboard_replies(&mut program, 1).await;
    }
}

/// "Always deny" is a device's word about its own clipboard, and no "allow" of
/// this machine's overrides it, also not once the device has the window to
/// itself and would otherwise be read under that policy.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_devices_always_deny_outlasts_the_owning_machine_in_the_window() {
    // The policy allowed reads all along, and the device was asked as a guest.
    let Adopted { fixture, mut program, mut laptop, owner } = adopted(allowing()).await;
    program.write_all(READ).await.unwrap();
    laptop.answers(ClipboardDecision::AlwaysDeny).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    program.write_all(READ).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    assert!(laptop.is_left_alone().await, "the policy overrode the device's \"always deny\"");
}

/// The same when the "allow" came later, from the owning machine's user
/// answering "always" about their own clipboard.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn the_owners_always_allow_does_not_lift_a_devices_always_deny() {
    let Adopted { fixture, mut program, mut laptop, mut owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(READ).await.unwrap();
    laptop.answers(ClipboardDecision::AlwaysDeny).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
    owner.types(fixture.left_session).await;
    program.write_all(READ).await.unwrap();
    owner.answers(ClipboardDecision::AlwaysAllow).await;
    assert_eq!(owner.asked().await, Asked::Read);

    // The owning client persists its answer and the server reloads that file.
    let saved =
        ClipboardPolicyConfig { read_mode: ClipboardMode::Allow, ..prompt_for_everything() };
    reload_clipboard_policy(&fixture, saved).await;
    // Its client leaves without having answered that read, which ends empty.
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
    program.write_all(READ).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    assert!(laptop.is_left_alone().await, "the owner's \"always\" overrode the device's");
}

/// A device's refusal to accept copies survives an allowing host policy too.
// @lat: [[server#Sessions#Clipboard Gating#Always from a remote controller]]
#[tokio::test]
async fn a_devices_write_denial_survives_an_allowing_host_reload() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(WRITE).await.unwrap();
    laptop.answers(ClipboardDecision::AlwaysDeny).await;
    reload_clipboard_policy(&fixture, allowing()).await;
    program.write_all(WRITE).await.unwrap();
    // A read still prompts: its frame proves that the reader processed the write first.
    program.write_all(READ).await.unwrap();
    laptop.answers(ClipboardDecision::AllowOnce).await;
    assert_eq!(laptop.asked().await, Asked::Read);
}

/// A phone that takes the session while the prompt is on screen voids a grant,
/// not a refusal: "always deny" is kept for the device as it was given.
// @lat: [[server#Sessions#Clipboard Gating#Always from a remote controller]]
#[tokio::test]
async fn an_always_deny_given_while_a_phone_holds_the_session_is_kept() {
    let Adopted { fixture, mut program, mut laptop, owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else { panic!("not prompted") };
    let authority = Arc::clone(
        &fixture.server.live_sessions.read().await[&fixture.left_session].handles.input_authority,
    );
    let phone = crate::session_control::ConnectionId(100);
    authority.lock().unwrap().claim(phone, "phone".into(), std::time::Instant::now()).unwrap();
    let decision = ClipboardDecision::AlwaysDeny;
    laptop.sends(ClientMessage::ClipboardPromptResponse { request_id, decision }).await;
    expect_empty_clipboard_replies(&mut program, 1).await;

    // The phone lets go, and the host would now read the laptop unasked.
    authority.lock().unwrap().revoke();
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    reload_clipboard_policy(&fixture, allowing()).await;
    program.write_all(READ).await.unwrap();
    assert!(laptop.is_left_alone().await, "the clipboard was read after \"always deny\"");
}

/// The trust store cannot replace a directory with its new document. Even
/// while the old pin stands, all grants (including burst reuse) must go.
// @lat: [[server#Sessions#Clipboard Gating#Always from a remote controller]]
#[tokio::test]
async fn failed_device_removal_keeps_clipboard_denials_but_expires_grants() {
    use crate::lan::trust::{ApprovalRequest, TrustedDevicesStore};

    let policy = ClipboardPolicyConfig {
        write_mode: ClipboardMode::Prompt,
        burst_window_ms: 60_000,
        ..allowing()
    };
    let Adopted { fixture, mut program, mut laptop, owner } = adopted(policy).await;
    let control = &fixture.server.remote_control;
    let dir = std::env::temp_dir().join(format!("scribe-clipboard-{}", fixture.left_session));
    let path = dir.join("devices.toml");
    let mut store = TrustedDevicesStore::open(Some(path.clone()));
    store
        .approve(&ApprovalRequest {
            device_id: LAPTOP,
            cert_der: vec![7; 4],
            device_name: "laptop".to_owned(),
            network_label: String::new(),
            network_id: None,
            name_collision: false,
        })
        .unwrap();
    *control.trusted_devices.lock().unwrap() = store;
    program.write_all(READ).await.unwrap();
    laptop.answers(ClipboardDecision::AlwaysDeny).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
    program.write_all(WRITE).await.unwrap();
    laptop.answers(ClipboardDecision::AlwaysAllow).await;
    assert_eq!(laptop.asked().await, Asked::Write);

    std::fs::rename(&path, dir.join("original.toml")).unwrap();
    std::fs::create_dir(&path).unwrap();
    handle_transient_revoke_trusted_device(&fixture.server, "07".repeat(32)).await;
    assert!(control.trusted_devices.lock().unwrap().is_trusted(&LAPTOP));
    // The fixture has no real sever channel: exercise even the original connection.
    program.write_all(WRITE).await.unwrap();
    laptop.answers(ClipboardDecision::DenyOnce).await;
    detach_client_window(laptop.window_id, &fixture.server, &laptop.writer, false).await;
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;
    let mut returning = Controller::joins(&fixture, remote(), ClaimIntent::Plain).await;
    program.write_all(READ).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    assert!(returning.is_left_alone().await);

    std::fs::remove_dir(&path).unwrap();
    handle_transient_revoke_trusted_device(&fixture.server, "07".repeat(32)).await;
    assert!(!control.trusted_devices.lock().unwrap().is_trusted(&LAPTOP));
    std::fs::remove_dir_all(dir).unwrap();
    program.write_all(READ).await.unwrap();
    assert_eq!(returning.asked().await, Asked::Read);
}

async fn answer_read(
    client: &Controller,
    request_id: scribe_common::protocol::PromptId,
    text: &str,
) {
    let payload = Ok(text.to_owned());
    client.sends(ClientMessage::ClipboardBridgeReadReply { request_id, payload }).await;
}

/// The guest consented and the read is already at its bridge. A later read
/// for the owner must not supply the clipboard for that first query.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_new_typists_read_completes_the_guests_bridge_read_empty() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    program.write_all(READ).await.unwrap();
    let guest = read_with_consent(&mut laptop).await;
    owner.types(fixture.left_session).await;
    program.write_all(READ).await.unwrap();
    let mine = read_with_consent(&mut owner).await;
    expect_empty_clipboard_replies(&mut program, 1).await;
    answer_read(&owner, mine, "mine").await;
    program_reads(&mut program, b"\x1b]52;c;bWluZQ==\x07").await;
    answer_read(&laptop, guest, "guest").await;
    assert!(program_hears_nothing(&mut program).await);
}

/// A client drops the oldest job from a full queue. The read it lost is
/// answered empty ahead of the next one, and its answer is ignored if late.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_skipped_clipboard_read_is_answered_empty_before_the_next() {
    let Adopted { fixture: _fixture, mut program, mut laptop, owner: _owner } =
        adopted(allowing()).await;
    program.write_all(b"\x1b]52;c;?\x07\x1b]52;p;?\x07").await.unwrap();
    let first = read_with_consent(&mut laptop).await;
    let second = read_with_consent(&mut laptop).await;
    answer_read(&laptop, second, "b").await;
    answer_read(&laptop, second, "duplicate").await;
    answer_read(&laptop, first, "a").await;
    program_reads(&mut program, b"\x1b]52;c;\x07\x1b]52;p;Yg==\x07").await;
    assert!(program_hears_nothing(&mut program).await);
}

// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_disconnect_answers_waiting_clipboard_reads_empty_in_order() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } = adopted(allowing()).await;
    program.write_all(b"\x1b]52;p;?\x07\x1b]52;c;?\x07").await.unwrap();
    let _first = read_with_consent(&mut laptop).await;
    let _second = read_with_consent(&mut laptop).await;
    detach_client_window(laptop.window_id, &fixture.server, &laptop.writer, false).await;
    program_reads(&mut program, b"\x1b]52;p;\x07\x1b]52;c;\x07").await;
    assert!(program_hears_nothing(&mut program).await);
}

// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_denied_read_cannot_overtake_an_earlier_clipboard_query() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } = adopted(allowing()).await;
    program.write_all(b"\x1b]52;p;?\x07").await.unwrap();
    let guest = read_with_consent(&mut laptop).await;
    reload_clipboard_policy(
        &fixture,
        ClipboardPolicyConfig { read_mode: ClipboardMode::Deny, ..allowing() },
    )
    .await;
    // Give the reader a full chunk to consume the policy command.
    program.write_all(WRITE).await.unwrap();
    assert_eq!(laptop.asked().await, Asked::Write);
    program.write_all(READ).await.unwrap();
    program_reads(&mut program, b"\x1b]52;p;\x07\x1b]52;c;\x07").await;
    answer_read(&laptop, guest, "late").await;
    assert!(program_hears_nothing(&mut program).await);
}

// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn clipboard_bridge_overflow_ends_the_backlog_empty() {
    let Adopted { fixture, mut program, laptop: _laptop, mut owner } = adopted(allowing()).await;
    owner.types(fixture.left_session).await;
    program.write_all(&READ.repeat(MAX_BRIDGE_READS + 1)).await.unwrap();
    for _ in 0..MAX_BRIDGE_READS {
        assert_eq!(owner.asked().await, Asked::Read);
    }
    expect_empty_clipboard_replies(&mut program, MAX_BRIDGE_READS + 1).await;
    assert!(program_hears_nothing(&mut program).await);
}

/// A program that floods reads past the prompt's queue gets them all answered
/// empty, and the user's "always deny" to the dialog on screen still counts.
// @lat: [[server#Sessions#Clipboard Gating#Only the addressee answers]]
#[tokio::test]
async fn a_flood_of_reads_does_not_outrun_the_answer_to_its_prompt() {
    let Adopted { fixture: _fixture, mut program, mut laptop, owner: _owner } =
        adopted(prompt_for_everything()).await;
    program.write_all(&READ.repeat(MAX_BRIDGE_READS + 1)).await.unwrap();
    expect_empty_clipboard_replies(&mut program, MAX_BRIDGE_READS + 1).await;
    laptop.answers(ClipboardDecision::AlwaysDeny).await;
    program.write_all(READ).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    assert!(laptop.is_left_alone().await, "the denial was lost");
}

/// A guest is asked and walks away, and the program's next paste is for
/// someone at the owning machine, whose clipboard needs no asking. The guest's
/// question ends there: its late "allow" must not have the program told the
/// guest's clipboard after, and as if in answer to, a later request.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_read_served_elsewhere_unasked_ends_the_guests_prompt() {
    let Adopted { fixture, mut program, mut laptop, mut owner } = adopted(allowing()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(guests) = laptop.asked().await else { panic!("not prompted") };

    owner.types(fixture.left_session).await;
    program.write_all(READ).await.unwrap();
    expect_empty_clipboard_replies(&mut program, 1).await;
    let request_id = next_frame_matching(&mut owner.client, |frame| match frame {
        ServerMessage::ClipboardBridgeReadRequest { request_id, .. } => Some(request_id),
        _ => None,
    })
    .await;
    let payload = Ok("mine".to_owned());
    owner.sends(ClientMessage::ClipboardBridgeReadReply { request_id, payload }).await;
    program_reads(&mut program, b"bWluZQ==\x07").await;

    let decision = ClipboardDecision::AllowOnce;
    laptop.sends(ClientMessage::ClipboardPromptResponse { request_id: guests, decision }).await;
    assert!(laptop.is_left_alone().await, "a question that was over was still answered");
    assert!(program_hears_nothing(&mut program).await, "one request got two replies");
}

/// The owning machine's client leaves with the remote's prompt still on
/// screen. The window is the remote's alone now and the policy would read it
/// unasked, but its user is being asked: the next read waits for that answer.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_read_waits_for_the_prompt_already_on_the_same_screen() {
    let Adopted { fixture, mut program, mut laptop, owner } = adopted(allowing()).await;
    program.write_all(READ).await.unwrap();
    let Asked::Prompt(request_id) = laptop.asked().await else { panic!("not prompted") };
    detach_client_window(owner.window_id, &fixture.server, &owner.writer, false).await;

    program.write_all(READ).await.unwrap();
    assert!(laptop.is_left_alone().await, "read unasked with the question still on screen");
    let decision = ClipboardDecision::DenyOnce;
    laptop.sends(ClientMessage::ClipboardPromptResponse { request_id, decision }).await;
    expect_empty_clipboard_replies(&mut program, 2).await;
    assert!(program_hears_nothing(&mut program).await, "a request got more than one reply");
}

/// Attaching again, as showing the tab does, replaces the sink of a remote
/// desktop and leaves it attached throughout. An answer it gave before is
/// still its own, even while the new sink waits for its replay.
// @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
#[tokio::test]
async fn a_remotes_parked_answer_survives_its_own_reattach() {
    let Adopted { fixture, mut program, mut laptop, owner: _owner } = adopted(allowing()).await;
    let (pty, sinks) = {
        let sessions = fixture.server.live_sessions.read().await;
        let handles = &sessions[&fixture.left_session].handles;
        (Arc::clone(&handles.pty_write), Arc::clone(&handles.client_writer))
    };
    program.write_all(READ).await.unwrap();
    let request_id = read_with_consent(&mut laptop).await;
    let busy = pty.lock().await;
    let payload = Ok("mine".to_owned());
    laptop.sends(ClientMessage::ClipboardBridgeReadReply { request_id, payload }).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    lock_sinks(&sinks).begin_attach(&laptop.writer, true);
    drop(busy);

    // "mine", as OSC 52 carries it.
    program_reads(&mut program, b"\x1b]52;c;bWluZQ==").await;
}
