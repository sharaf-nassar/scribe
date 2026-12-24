//! What a connection and a session get from the config the server is running
//! on: the startup fallback's notice and retries, the OSC 52 policy a reader
//! starts with, a reload that lands while a session is being started, and the
//! image capability of a connection made while images were off.

use super::*;
use scribe_common::config::{ClipboardMode, ClipboardPolicyConfig};

/// One started session with a local client attached that negotiated OSC 52
/// gating and controls the session's window, so a clipboard request the
/// reader allows has somewhere to go.
struct ClipboardSession {
    session_id: SessionId,
    live_sessions: LiveSessionRegistry,
    slave: std::os::fd::OwnedFd,
    frames: tokio::sync::mpsc::UnboundedReceiver<ServerMessage>,
}

impl ClipboardSession {
    /// Build a session stamped with `stamped`. `reloaded`, when given, is
    /// stored on the manager after the stamp and before the session is
    /// registered: a reload whose walk found the registry without it.
    async fn start(stamped: SessionDefaults, reloaded: Option<SessionDefaults>) -> Self {
        let (writer, client) = ci_test_writer();
        writer.queue().set_capability(Cap::ClipboardGating, true);
        let pty = nix::pty::openpty(None, None).unwrap();
        let session_id = SessionId::new();
        let state = crate::handoff::HandoffState {
            version: 5,
            sessions: vec![crate::handoff::HandoffSession {
                cols: 80,
                rows: 24,
                ..crate::handoff::HandoffSession::minimal(session_id, WorkspaceId::new())
            }],
            workspaces: vec![],
            workspace_tree: None,
            windows: vec![],
            ci_windows: vec![],
            transfer_ledger: vec![],
        };
        let manager = SessionManager::restore_with_defaults(&state, vec![pty.master], stamped);
        if let Some(defaults) = reloaded {
            manager.set_session_defaults(defaults);
        }
        let live_sessions = new_live_session_registry();
        let shares = new_window_shares();
        activate_pending_sessions(
            &manager,
            &Arc::new(RwLock::new(WorkspaceManager::new(vec![]))),
            &live_sessions,
            &shares,
            &Arc::new(GitRefWatcherControl::new(false)),
        )
        .await;
        {
            let sessions = live_sessions.read().await;
            let session = sessions.get(&session_id).expect("session reached the registry");
            shares.write().await.insert(
                session.env_window_id,
                WindowShare::new_single_controller(Participant::local(&writer)),
            );
            let queue = writer.queue();
            lock_sinks(&session.handles.client_writer).set_sole(Arc::clone(&writer), queue);
        }
        // Frames are read by one task and handed over a channel, so a wait
        // that times out never abandons a frame half read.
        let (tx, frames) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(forward_frames(client, tx));
        Self { session_id, live_sessions, slave: pty.slave, frames }
    }

    /// Have the program on the PTY set the clipboard to `text` over OSC 52.
    fn program_sets_clipboard(&self, text: &str) {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        nix::unistd::write(&self.slave, format!("\x1b]52;c;{encoded}\x07").as_bytes()).unwrap();
    }

    /// The next clipboard write the client is asked to make, if one arrives
    /// within `wait`.
    async fn next_clipboard_write(&mut self, wait: std::time::Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(deadline, self.frames.recv()).await {
                Ok(Some(ServerMessage::ClipboardBridgeWrite { session_id, payload, .. }))
                    if session_id == self.session_id =>
                {
                    return Some(payload);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return None,
            }
        }
    }

    /// Switch the running reader to an allowing policy and keep setting the
    /// clipboard to `text` until a write comes through, returning the first
    /// one that does. An earlier write the reader let through would be ahead
    /// of it on the wire, so what comes back says what the reader allowed
    /// before the switch.
    async fn first_write_after_allowing(&mut self, text: &str) -> String {
        {
            let sessions = self.live_sessions.read().await;
            let session = sessions.get(&self.session_id).expect("session is live");
            session
                .clipboard_command_tx
                .send(ClipboardCommand::RefreshPolicy {
                    policy: clipboard_policy(ClipboardMode::Allow),
                })
                .expect("reader is running");
        }
        for _ in 0..50 {
            self.program_sets_clipboard(text);
            let wait = std::time::Duration::from_millis(200);
            if let Some(payload) = self.next_clipboard_write(wait).await {
                return payload;
            }
        }
        panic!("no clipboard write arrived even after the policy allowed it");
    }
}

/// Read frames off `client` into `frames` until either end goes away.
async fn forward_frames(
    mut client: tokio::net::UnixStream,
    frames: tokio::sync::mpsc::UnboundedSender<ServerMessage>,
) {
    while let Ok(frame) = read_message::<ServerMessage, _>(&mut client).await {
        if frames.send(frame).is_err() {
            break;
        }
    }
}

fn clipboard_policy(write_mode: ClipboardMode) -> ClipboardPolicyConfig {
    ClipboardPolicyConfig { write_mode, ..ClipboardPolicyConfig::default() }
}

fn defaults_with(write_mode: ClipboardMode) -> SessionDefaults {
    SessionDefaults {
        clipboard_policy: clipboard_policy(write_mode),
        ..SessionDefaults::with_scrollback(100)
    }
}

/// The OSC 52 policy a session's reader starts on is the one stamped on the
/// session, which is what makes the fallback's `deny` hold for the sessions it
/// restores. Under an allowing stamp a program's clipboard write reaches the
/// client; under a denying one it never does, even though the same session
/// demonstrably delivers the next write once its policy allows it.
// @lat: [[server#Configuration#Session defaults]]
#[tokio::test]
async fn a_readers_clipboard_policy_is_the_one_stamped_on_its_session() {
    let mut allowed = ClipboardSession::start(defaults_with(ClipboardMode::Allow), None).await;
    allowed.program_sets_clipboard("under-allow");
    assert_eq!(
        allowed.next_clipboard_write(std::time::Duration::from_secs(5)).await.as_deref(),
        Some("under-allow")
    );

    let mut denied = ClipboardSession::start(defaults_with(ClipboardMode::Deny), None).await;
    denied.program_sets_clipboard("under-deny");
    assert_eq!(
        denied.next_clipboard_write(std::time::Duration::from_millis(300)).await,
        None,
        "a denying stamp lets no clipboard write out"
    );
    assert_eq!(denied.first_write_after_allowing("after-allow").await, "after-allow");
}

/// A reload that lands after a session was stamped but before it entered the
/// registry is not lost: the walk that applies a reload could not see the
/// session, so the session picks the newer defaults up itself as it starts,
/// for its shared flags and for its reader's clipboard policy alike.
// @lat: [[server#Configuration#Session defaults]]
#[tokio::test]
async fn a_reload_between_stamping_and_registering_still_reaches_the_session() {
    let stamped = defaults_with(ClipboardMode::Allow);
    let reloaded = SessionDefaults {
        scrollback_lines: 7,
        preserve_ai_scrollback: false,
        clipboard_policy: clipboard_policy(ClipboardMode::Deny),
    };
    let mut session = ClipboardSession::start(stamped, Some(reloaded)).await;
    {
        let sessions = session.live_sessions.read().await;
        let handles = &sessions.get(&session.session_id).expect("session is live").handles;
        assert_eq!(handles.scrollback_lines.load(Ordering::Relaxed), 7);
        assert!(!handles.preserve_ai_scrollback.load(Ordering::Relaxed));
    }

    session.program_sets_clipboard("under-the-stale-stamp");
    assert_eq!(
        session.next_clipboard_write(std::time::Duration::from_millis(300)).await,
        None,
        "the reader started on the reloaded policy, not the stamped one"
    );
    assert_eq!(session.first_write_after_allowing("after-allow").await, "after-allow");
}

/// A session whose stamp differs from the manager's defaults on purpose is not
/// "corrected" as it starts. On the fallback, sessions taken over in a handoff
/// are restored at the maximum history depth while new ones get the default,
/// and no reload has happened to change that.
// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test]
async fn a_session_restored_on_the_fallback_keeps_its_deeper_history_as_it_starts() {
    let pty = nix::pty::openpty(None, None).unwrap();
    let session_id = SessionId::new();
    let state = crate::handoff::HandoffState {
        version: 5,
        sessions: vec![crate::handoff::HandoffSession {
            cols: 80,
            rows: 24,
            ..crate::handoff::HandoffSession::minimal(session_id, WorkspaceId::new())
        }],
        workspaces: vec![],
        workspace_tree: None,
        windows: vec![],
        ci_windows: vec![],
        transfer_ledger: vec![],
    };
    let on_fallback = crate::config::CurrentConfig::at_startup(Err(
        scribe_common::error::ScribeError::ConfigError {
            reason: String::from("config parse error"),
        },
    ));
    let manager = SessionManager::restore_at_startup(&state, vec![pty.master], &on_fallback);
    let live_sessions = new_live_session_registry();
    activate_pending_sessions(
        &manager,
        &Arc::new(RwLock::new(WorkspaceManager::new(vec![]))),
        &live_sessions,
        &new_window_shares(),
        &Arc::new(GitRefWatcherControl::new(false)),
    )
    .await;

    let sessions = live_sessions.read().await;
    let handles = &sessions.get(&session_id).expect("session reached the registry").handles;
    let max_depth = usize::try_from(scribe_common::config::MAX_SCROLLBACK_LINES).unwrap();
    assert_eq!(handles.scrollback_lines.load(Ordering::Relaxed), max_depth);
    assert!(manager.session_defaults().scrollback_lines < max_depth);
}

/// A connection made while the image master switch is off, as every
/// connection is on the config fallback, is told it has no image subset. What
/// its renderer advertised is kept all the same, so once the switch is on its
/// next attach latches the session with the advertised capabilities. Without
/// that, images stayed off in every open window until the client reconnected.
// @lat: [[terminal-images#Terminal Images#Image Master Switch]]
#[tokio::test]
async fn a_connection_made_with_images_off_latches_once_they_are_on() {
    let fixture = transfer_fixture([None, None]).await;
    let advertised = TerminalImageCapabilities::V1;

    let told = record_image_capabilities_under(&fixture.writer, advertised, false);
    assert!(!told.runtime_enabled, "nothing is advertised while the switch is off");
    assert!(!fixture.writer.queue().image_capabilities_under(false).runtime_enabled);

    // The session lived through the off period too, and the switch comes back.
    {
        let sessions = fixture.server.live_sessions.read().await;
        let mut sharing =
            lock_image_sharing(&sessions[&fixture.left_session].handles.image_sharing);
        sharing.set_master_enabled(false);
        sharing.set_master_enabled(true);
        assert!(!sharing.is_latched());
    }

    let ctx = ClientDispatchContext {
        server: &fixture.server,
        writer: &fixture.writer,
        attached_ids: &fixture.attached_ids,
        window_id: fixture.source_window,
        is_remote: false,
    };
    let (admitted, _) =
        admit_image_capable_sessions(vec![fixture.left_session], Vec::new(), &ctx).await;
    assert_eq!(admitted, vec![fixture.left_session]);

    let sessions = fixture.server.live_sessions.read().await;
    let sharing = *lock_image_sharing(&sessions[&fixture.left_session].handles.image_sharing);
    assert_eq!(sharing.effective(), advertised);
}
