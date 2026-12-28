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
            attach_sole_sink(session, &writer);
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

const BROKEN: &str = "[terminal\nscrollback_lines = \n";
const REPAIRED: &str = "[terminal]\nscrollback_lines = 4242\n";

/// A `config.toml` in its own scratch directory, removed on drop.
struct ConfigFile(PathBuf);

impl ConfigFile {
    fn new(content: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join(format!("scribe-server-ipc-config-test-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        let file = Self(dir);
        file.write(content);
        file
    }

    fn path(&self) -> PathBuf {
        self.0.join("config.toml")
    }

    fn write(&self, content: &str) {
        std::fs::write(self.path(), content).expect("write config.toml");
    }

    /// The owner a server started against this file would hold.
    fn loaded(&self) -> crate::config::CurrentConfig {
        crate::config::CurrentConfig::load_from(Some(self.path()))
    }
}

impl Drop for ConfigFile {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

/// A full server state running on `config`, over the given window shares.
fn server_on(config: crate::config::CurrentConfig, shares: WindowShares) -> IpcServerState {
    IpcServerState {
        config: Arc::new(config),
        ..transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            shares,
        )
    }
}

fn hello(window_id: WindowId) -> ClientMessage {
    let mut hello = ClientMessage::bare_hello(Some(window_id));
    if let ClientMessage::Hello { clipboard_gating, terminal_images, .. } = &mut hello {
        *clipboard_gating = true;
        *terminal_images = TerminalImageCapabilities::V1;
    }
    hello
}

/// Say `Hello` as `controller` on a fresh connection and return what the
/// `Welcome` says about the config fallback.
async fn welcome_notice_for(
    server: &IpcServerState,
    controller: &ControllerIdentity,
) -> Option<String> {
    let (writer, mut client) = ci_test_writer();
    let conn = ConnState { server, writer: &writer };
    let window = WindowId::new();
    assert_eq!(claim_hello_window(hello(window), conn, controller, None).await, Some(window));
    match next_frame(&mut client, "welcome").await {
        ServerMessage::Welcome { config_fallback, .. } => config_fallback,
        other => panic!("expected Welcome, got {other:?}"),
    }
}

/// While the server is on the fallback, a local request looks at the file
/// again: a file that is still broken keeps the fallback and updates the
/// stored reason, a repaired one is applied in full. A remote peer never
/// makes this machine re-read its file, and once a real config is applied a
/// retry is not a reload.
// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test]
async fn a_local_request_retries_the_file_on_the_fallback_and_a_peer_never_does() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(BROKEN);
    let server = server_on(file.loaded(), new_window_shares());
    let first_reason = server.config.fallback_error().expect("started on the fallback");

    file.write("[update]\nchannel = \"nightly\"\n");
    retry_config_on_fallback(&server, false).await;
    let second_reason = server.config.fallback_error().expect("still on the fallback");
    assert_ne!(second_reason, first_reason, "the stored reason follows the file");

    file.write(REPAIRED);
    retry_config_on_fallback(&server, true).await;
    assert!(server.config.fallback_error().is_some(), "a peer's request re-reads nothing");

    retry_config_on_fallback(&server, false).await;
    assert!(server.config.fallback_error().is_none(), "the repaired file ends the fallback");
    assert_eq!(server.config.get().scrollback_lines, 4242);
    assert_eq!(
        server.session_manager.session_defaults().scrollback_lines,
        4242,
        "and is applied, not only loaded"
    );

    file.write("[terminal]\nscrollback_lines = 17\n");
    retry_config_on_fallback(&server, false).await;
    assert_eq!(server.config.get().scrollback_lines, 4242, "off the fallback nothing retries");
}

// @lat: [[test#Test Harness#Program Resume#Only a trusted command is resumed]]
#[tokio::test]
async fn the_first_local_hello_applies_program_resume_revocations_made_without_a_watcher() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file =
        ConfigFile::new("[terminal.program_resume]\nallow_root=true\ntrust=[['nvim','-S','*']]\n");
    let server = server_on(file.loaded(), new_window_shares());
    server.session_manager.set_program_resume_policy(server.config.get().program_resume.clone());
    let argv = ["nvim", "-S", "saved.vim"].map(String::from);
    assert!(server.session_manager.program_resume_policy().trusts(&argv));

    file.write("[terminal.program_resume]\ntrust=[]\n");
    let peer = ControllerIdentity::Remote { device_name: String::from("another-desk") };
    assert_eq!(welcome_notice_for(&server, &peer).await, None);
    assert!(server.session_manager.program_resume_policy().trusts(&argv));
    assert_eq!(welcome_notice_for(&server, &ControllerIdentity::Local).await, None);
    assert!(!server.session_manager.program_resume_policy().trusts(&argv));
}

// @lat: [[server#Configuration#Current config]]
#[tokio::test]
async fn a_local_reconnect_with_unchanged_settings_skips_the_reload_fanout() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(REPAIRED);
    let server = server_on(file.loaded(), new_window_shares());
    let peer = ControllerIdentity::Remote { device_name: String::from("another-desk") };
    assert_eq!(welcome_notice_for(&server, &peer).await, None);
    // An equivalent file must not start the fanout that expires clipboard grants.
    file.write("[terminal]\nscrollback_lines=4242 # same depth\n");
    let epoch = server.session_manager.session_defaults_at_epoch().0;
    assert_eq!(welcome_notice_for(&server, &ControllerIdentity::Local).await, None);
    assert_eq!(server.session_manager.session_defaults_at_epoch().0, epoch);
}

/// After a handoff a client says `Hello`, lists and attaches; it creates
/// nothing. So the `Hello` is where it learns the server is on the fallback,
/// from one sanitized line on its `Welcome`. A peer is told nothing about this
/// machine's file. And a file repaired while no client was watching is picked
/// up by that same `Hello`, whose `Welcome` then carries no notice.
// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test]
async fn a_local_hello_is_told_about_the_fallback_and_retries_it() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(BROKEN);
    let server = server_on(file.loaded(), new_window_shares());
    let reason = server.config.fallback_error().expect("started on the fallback");

    let told = welcome_notice_for(&server, &ControllerIdentity::Local).await;
    let told = told.expect("a local client is told the config was not applied");
    assert_eq!(told, config_fallback_reason(&reason));
    assert!(told.contains("parse error") && !told.contains('\n'), "{told:?}");

    let peer = ControllerIdentity::Remote { device_name: String::from("another-desk") };
    assert_eq!(welcome_notice_for(&server, &peer).await, None);

    file.write(REPAIRED);
    assert_eq!(welcome_notice_for(&server, &peer).await, None);
    assert!(server.config.fallback_error().is_some(), "a peer's Hello re-reads nothing");

    assert_eq!(welcome_notice_for(&server, &ControllerIdentity::Local).await, None);
    assert!(server.config.fallback_error().is_none(), "the local Hello picked up the repair");
    assert_eq!(server.config.get().scrollback_lines, 4242);
}

/// One window with a local client whose output queue rebuilds replays from the
/// server's own registry, as a real connection's does.
struct CreatingClient {
    server: IpcServerState,
    writer: SharedWriter,
    window_id: WindowId,
    reader: tokio::net::UnixStream,
}

impl CreatingClient {
    fn new(config: crate::config::CurrentConfig) -> Self {
        let live_sessions = new_live_session_registry();
        let (socket, reader) = unix_stream_pair();
        let (sink, _drain) = spawn_output_queue(socket, Arc::clone(&live_sessions));
        let writer: SharedWriter = Arc::new(ClientSink::new(sink));
        let participant = Participant::local(&writer);
        let window_id = WindowId::new();
        let shares: WindowShares = Arc::new(RwLock::new(HashMap::from([(
            window_id,
            WindowShare::new_single_controller(participant),
        )])));
        let server = IpcServerState {
            config: Arc::new(config),
            ..transfer_server_state(
                Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
                live_sessions,
                shares,
            )
        };
        Self { server, writer, window_id, reader }
    }

    /// Create one `/bin/cat` session and return its id once acknowledged.
    async fn create(&mut self) -> SessionId {
        let mut ctx = ClientDispatchContext {
            server: &self.server,
            writer: &self.writer,
            window_id: self.window_id,
            is_remote: false,
        };
        dispatch_message(create_naming(None, "/bin/cat"), &mut ctx).await;
        next_frame_matching(&mut self.reader, |frame| match frame {
            ServerMessage::SessionCreated { session_id, .. } => Some(session_id),
            _ => None,
        })
        .await
    }
}

/// A session created while the server is on the fallback opens with the
/// notice, and the client that created it actually receives it: the notice
/// alone marks the session for the one replay that carries seeded content. A
/// server running a real config sends a new session no replay at all.
// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test]
async fn a_session_created_on_the_fallback_reaches_its_client_with_the_notice() {
    let file = ConfigFile::new(BROKEN);
    let mut on_fallback = CreatingClient::new(file.loaded());
    let created = on_fallback.create().await;
    let replay = next_frame_matching(&mut on_fallback.reader, |frame| match frame {
        ServerMessage::SessionReplay { session_id, replay } if session_id == created => {
            Some(replay)
        }
        _ => None,
    })
    .await;
    let painted = scribe_common::screen_replay::decompress_session_replay(&replay)
        .expect("the replay inflates");
    let painted = String::from_utf8_lossy(&painted);
    assert!(painted.contains("config.toml was not applied"), "{painted:?}");
    assert!(painted.contains("restricted settings are in effect"), "{painted:?}");

    let healthy = ConfigFile::new(REPAIRED);
    let mut applied = CreatingClient::new(healthy.loaded());
    let plain = applied.create().await;
    let unexpected = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        find_frame(&mut applied.reader, |frame| match frame {
            ServerMessage::SessionReplay { session_id, .. } if session_id == plain => Some(()),
            _ => None,
        }),
    )
    .await;
    assert!(unexpected.is_err(), "a session with nothing seeded is sent no replay");
}

/// A connection whose first frame is `ConfigReloaded` wants the file re-read
/// and nothing else. It is a one-shot request charged to the transient pool,
/// it registers no window, and so it is never the "last client" whose
/// departure quits the settings window: only a connection that was given a
/// window is detached from one.
// @lat: [[server#Configuration#Current config]]
#[tokio::test]
async fn a_first_frame_config_reload_re_reads_the_file_and_registers_no_window() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    assert!(is_transient_first_frame(&ClientMessage::ConfigReloaded));
    let file = ConfigFile::new("[terminal]\nscrollback_lines = 100\n");
    let shares = new_window_shares();
    let server = server_on(file.loaded(), Arc::clone(&shares));
    let (writer, _client) = ci_test_writer();

    file.write(REPAIRED);
    let window =
        Box::pin(establish_local_first_frame(ClientMessage::ConfigReloaded, &server, &writer))
            .await;

    assert_eq!(server.config.get().scrollback_lines, 4242, "the file was re-read");
    assert_eq!(window, None, "a reload request is not a window claim");
    assert!(shares.read().await.is_empty(), "no phantom window is registered");
}

/// The settings window saves `config.toml` and sends no `ConfigReloaded`; a
/// `[remote]` edit made with no terminal window open reaches the server only
/// through the trusted-network requests that window sends. Each of those
/// re-reads the file before it pokes the supervisor, so the supervisor
/// reconciles against the file as saved.
// @lat: [[server#Configuration#Current config]]
#[tokio::test]
async fn a_trusted_network_request_makes_the_server_re_read_its_config() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new("[terminal]\nscrollback_lines = 100\n");
    let server = server_on(file.loaded(), new_window_shares());
    assert_eq!(server.config.get().scrollback_lines, 100);

    file.write(REPAIRED);
    handle_transient_remove_trusted_network(&server, String::from("no-such-network")).await;
    assert_eq!(server.config.get().scrollback_lines, 4242);
}

// @lat: [[test#Test Harness#Env Store Session Lifecycle]]
#[tokio::test(start_paused = true)]
async fn a_stalled_first_save_does_not_hold_up_a_stricter_policy_reload() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new("[terminal.env_persistence]\nenabled = true\n");
    let (rig, release) = crate::env_store::tests_lifecycle::stalled_first_save().await;
    let server = IpcServerState {
        env_store: Arc::clone(&rig.state),
        ..server_on(file.loaded(), new_window_shares())
    };
    file.write("[terminal.clipboard]\nwrite_mode = 'allow'\n");
    let disable = handle_config_reloaded(&server);
    tokio::pin!(disable);
    tokio::select! {
        () = &mut disable => {},
        () = tokio::time::sleep(std::time::Duration::from_secs(1)) => {},
    }
    let mode = || server.session_manager.session_defaults().clipboard_policy.write_mode;
    assert_eq!(mode(), ClipboardMode::Allow);

    file.write(
        "[terminal.clipboard]\nwrite_mode = 'deny'\n[terminal.env_persistence]\nenabled = true\n",
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), handle_config_reloaded(&server))
        .await
        .expect("policy reload waited for the keystore");
    assert_eq!(mode(), ClipboardMode::Deny);
    let late = SessionId::new();
    let hook = server.env_store.schedule_persist(late, WindowId::new(), "late".into());
    tokio::pin!(hook);
    assert!(futures_util::poll!(&mut hook).is_pending(), "enable overtook the wipe");
    file.write("[terminal.env_persistence]\nenabled = false\n");
    handle_config_reloaded(&server).await;
    release();
    hook.await;
    assert!(!server.env_store.tracked_sessions().await.contains(&late), "the final disable lost");
}

/// A first save stuck in the keystore lands after the disable, by when its
/// window's last shell has ended and left the live registry. The sweep still
/// deletes it: it goes by what is stored.
// @lat: [[test#Test Harness#Env Store Session Lifecycle]]
#[tokio::test(start_paused = true)]
async fn a_stalled_save_whose_shell_has_ended_is_wiped_by_the_disable() {
    let (rig, release) = crate::env_store::tests_lifecycle::stalled_first_save().await;

    apply_env_persistence_transition(&rig.state, false).await;
    rig.state.retire_session(rig.session).await;
    release();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    assert_eq!(rig.saved("STAGE"), None, "the envelope outlived the disable");
}

/// Saved environments are switched off in an edit that also breaks the file.
/// The next server starts on the fallback and learns of it only when the file
/// loads. An empty or missing file, which a new client applies at once, may be
/// a save in progress and says nothing about them.
// @lat: [[server#Env Persistence#Runtime Enable/Disable Transitions]]
#[tokio::test(start_paused = true)]
async fn a_disable_first_seen_after_a_fallback_start_deletes_what_was_saved() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    for is_enabled in [false, true] {
        let (rig, release) = crate::env_store::tests_lifecycle::stalled_first_save().await;
        release();
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(rig.saved("STAGE").is_some());

        let file = ConfigFile::new("[terminal.env_persistence\n");
        rig.state.seed_last_enabled(false);
        rig.state.note_fallback_start();
        let server = IpcServerState {
            env_store: Arc::clone(&rig.state),
            ..server_on(file.loaded(), new_window_shares())
        };
        assert!(server.config.fallback_error().is_some());

        std::fs::remove_file(file.path()).unwrap();
        reload_config(&server, ReloadTrigger::LocalHello).await;
        assert!(server.config.fallback_error().is_none(), "the client was not welcomed");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(rig.saved("STAGE").is_some(), "a missing file deleted them");

        file.write(&format!("[terminal.env_persistence]\nenabled = {is_enabled}\n"));
        handle_config_reloaded(&server).await;
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!(rig.saved("STAGE").is_some(), is_enabled);
    }
}

/// A workspace move copies envelopes to another window. Like a save, it waits
/// for a sweep at work, which could otherwise miss the copy.
// @lat: [[test#Test Harness#Env Store Session Lifecycle]]
#[tokio::test(start_paused = true)]
async fn an_envelope_is_not_moved_during_a_disable_sweep() {
    let env_store = Arc::new(crate::env_store::EnvStoreState::default());
    let rebind = EnvRebind {
        session_id: SessionId::new(),
        source_window: WindowId::new(),
        target_window: WindowId::new(),
        launch_id: scribe_common::ids::new_launch_id(),
    };
    let sweep = env_store.persistence_transition().await;
    let mut staging = Box::pin(stage_env_rebind(&env_store, &rebind));
    assert!(tokio::time::timeout(std::time::Duration::from_secs(1), &mut staging).await.is_err());
    drop(sweep);
    assert!(!staging.await.unwrap(), "nothing was saved to move");
}

/// Off and on again while a first save is stuck queues no second sweep, and
/// a save made once persistence is back on is not deleted by the first.
// @lat: [[test#Test Harness#Env Store Session Lifecycle]]
#[tokio::test(start_paused = true)]
async fn repeated_disables_behind_a_stalled_save_queue_one_sweep() {
    let (rig, release) = crate::env_store::tests_lifecycle::stalled_first_save().await;
    apply_env_persistence_transition(&rig.state, false).await;
    let holders = Arc::strong_count(&rig.state);

    for _ in 0..3 {
        apply_env_persistence_transition(&rig.state, true).await;
        apply_env_persistence_transition(&rig.state, false).await;
    }
    assert_eq!(Arc::strong_count(&rig.state), holders, "another sweep is waiting");

    release();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    apply_env_persistence_transition(&rig.state, true).await;
    rig.export("STAGE", "after").await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(rig.saved("STAGE").as_deref(), Some("after"));
}

// @lat: [[test#GitHub CI Tracking#Git ref-state detection#Live enable seeds the latest directory]]
#[test]
fn enabling_ci_watches_a_directory_entered_while_the_watcher_starts() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.blocking_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let repo = ConfigFile::new("[github_ci]\nenabled = true\n");
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repo.0)
                .status()
                .unwrap()
                .success()
        );
        let fixture = transfer_fixture([None, None]).await;
        let server = IpcServerState { config: Arc::new(repo.loaded()), ..fixture.server.clone() };
        let (start, paused) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || paused.recv());
        let reload = apply_current_config(&server);
        tokio::pin!(reload);
        assert!(futures_util::poll!(&mut reload).is_pending());
        assert!(crate::github_ci::github_ci_enabled());
        assert!(!server.git_ref_watcher.is_running());
        {
            let mut live = server.live_sessions.write().await;
            let pane = live.get_mut(&fixture.left_session).unwrap();
            assert!(record_cwd_report(pane, &repo.0));
        }
        assert!(!server.git_ref_watcher.watch_cwd(&repo.0).unwrap());
        start.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        reload.await;
        // The single blocking worker finishes any queued registration first.
        tokio::task::spawn_blocking(|| {}).await.unwrap();
        crate::github_ci::set_github_ci_enabled(false);
        assert!(server.git_ref_watcher.is_running());
        assert!(
            !server.git_ref_watcher.watch_cwd(&repo.0).unwrap(),
            "reload missed the new checkout"
        );
    });
}

/// Just short of, and just past, the moment an empty `config.toml` is looked
/// at again.
const BEFORE_SETTLE: std::time::Duration =
    EMPTY_CONFIG_SETTLE.saturating_sub(std::time::Duration::from_millis(10));
const PAST_SETTLE: std::time::Duration = std::time::Duration::from_millis(20);

/// A reload that finds `config.toml` empty keeps the config in force and
/// looks again a moment later. The save it caught writes the file and asks
/// for a reload of its own in the meantime, so the second look finds it has
/// been overtaken and the defaults are never applied, not even briefly.
// @lat: [[server#Configuration#Current config]]
#[tokio::test(start_paused = true)]
async fn a_reload_that_catches_a_save_mid_write_never_runs_on_the_defaults() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(REPAIRED);
    let server = server_on(file.loaded(), new_window_shares());

    file.write("");
    handle_config_reloaded(&server).await;
    assert_eq!(server.config.get().scrollback_lines, 4242, "the empty file was applied");

    file.write("[terminal]\nscrollback_lines = 77\n");
    handle_config_reloaded(&server).await;
    assert_eq!(server.config.get().scrollback_lines, 77);

    tokio::time::sleep(EMPTY_CONFIG_SETTLE + PAST_SETTLE).await;
    assert_eq!(server.config.get().scrollback_lines, 77, "the overtaken second look acted");
}

// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test(start_paused = true)]
async fn a_watchers_truncation_before_an_invalid_write_keeps_the_server_fail_closed() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(BROKEN);
    let client = CreatingClient::new(file.loaded());
    let mut ctx = ClientDispatchContext {
        server: &client.server,
        writer: &client.writer,
        window_id: client.window_id,
        is_remote: false,
    };
    file.write("");
    dispatch_message(ClientMessage::ConfigReloaded, &mut ctx).await;
    assert!(client.server.config.fallback_error().is_some());
    file.write("[terminal]\nscrollback_lines = 'bad'\n");
    tokio::time::sleep(EMPTY_CONFIG_SETTLE + PAST_SETTLE).await;
    assert!(client.server.config.fallback_error().is_some());
    assert_eq!(client.server.config.get().clipboard_policy.write_mode, ClipboardMode::Deny);

    file.write("\u{a0}");
    dispatch_message(ClientMessage::ConfigReloaded, &mut ctx).await;
    assert!(client.server.config.fallback_error().is_some());
    tokio::time::sleep(EMPTY_CONFIG_SETTLE + PAST_SETTLE).await;
    assert!(client.server.config.fallback_error().is_none());
    assert_eq!(client.server.config.get().clipboard_policy.write_mode, ClipboardMode::Allow);
}

/// A file that is still empty when the server looks again was emptied on
/// purpose, and is applied as what it is: the defaults. Until then the old
/// config stays; afterwards nothing of it is left in force.
// @lat: [[server#Configuration#Current config]]
#[tokio::test(start_paused = true)]
async fn a_config_file_left_empty_is_applied_as_the_defaults_after_a_moment() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(REPAIRED);
    let server = server_on(file.loaded(), new_window_shares());
    let default_depth = crate::config::ScribeConfig::default().scrollback_lines;
    assert_ne!(default_depth, 4242);

    file.write("");
    handle_config_reloaded(&server).await;
    tokio::time::sleep(BEFORE_SETTLE).await;
    assert_eq!(server.config.get().scrollback_lines, 4242, "applied before the second look");

    tokio::time::sleep(PAST_SETTLE).await;
    assert_eq!(server.config.get().scrollback_lines, default_depth);
    assert!(server.config.fallback_error().is_none());
}

/// The second look at an empty file and the reload that brings the repaired
/// file meet at the boundary: the look has applied the defaults and is part
/// way through telling the sessions when the reload arrives. The reload's
/// config is the applied one at once, but its pass over the server waits for
/// the look's to finish, so the two cannot interleave and the last file
/// content is what every part of the server ends on. The passes used to run
/// at the same time, each from the config its own read had produced.
// @lat: [[server#Configuration#Current config]]
#[tokio::test(start_paused = true)]
async fn a_reload_that_meets_the_second_look_is_applied_after_it_and_wins() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(REPAIRED);
    let fixture = transfer_fixture([None, None]).await;
    let server = IpcServerState { config: Arc::new(file.loaded()), ..fixture.server.clone() };
    let default_depth = crate::config::ScribeConfig::default().scrollback_lines;
    // What the next session would start with, which a pass sets first.
    let next_session_depth =
        || u32::try_from(server.session_manager.session_defaults().scrollback_lines).unwrap();
    let terms: Vec<_> = {
        let sessions = server.live_sessions.read().await;
        sessions.values().map(|session| Arc::clone(&session.handles.term)).collect()
    };

    file.write("");
    handle_config_reloaded(&server).await;
    // The look's pass stops at the first session, whose Term is busy.
    let mut busy = Vec::new();
    for term in &terms {
        busy.push(term.lock().await);
    }
    tokio::time::sleep(EMPTY_CONFIG_SETTLE + PAST_SETTLE).await;
    assert_eq!(server.config.get().scrollback_lines, default_depth);
    assert_eq!(next_session_depth(), default_depth, "the look's pass did not start");

    file.write("[terminal]\nscrollback_lines = 77\n");
    let reload = {
        let server = server.clone();
        tokio::spawn(async move { handle_config_reloaded(&server).await })
    };
    tokio::time::sleep(PAST_SETTLE).await;
    assert_eq!(server.config.get().scrollback_lines, 77, "the reload waited to be applied");
    assert_eq!(next_session_depth(), default_depth, "two passes ran at once");

    drop(busy);
    reload.await.expect("the reload ran");
    assert_eq!(next_session_depth(), 77);
    let sessions = server.live_sessions.read().await;
    for session in sessions.values() {
        assert_eq!(session.handles.scrollback_lines.load(Ordering::Relaxed), 77);
        assert_eq!(server.config.get().scrollback_lines, 77);
    }
}

/// A user whose `config.toml` would not parse empties it and reconnects. The
/// `Hello` makes the server look at the file again, and an empty file on the
/// fallback is the defaults there and then: the `Welcome` carries no fallback
/// notice and the server is off the fallback before it answers. The look
/// used to be put off for a moment, as it is for a server running a real
/// config, so the client was welcomed onto the fallback it had just fixed.
// @lat: [[server#Configuration#Startup fallback]]
#[tokio::test]
async fn a_hello_after_the_broken_file_was_emptied_is_welcomed_off_the_fallback() {
    let _switch = crate::github_ci::SWITCH_TEST_LOCK.lock().await;
    let file = ConfigFile::new(BROKEN);
    let server = server_on(file.loaded(), new_window_shares());
    assert!(server.config.fallback_error().is_some(), "started on the fallback");

    file.write("");
    assert_eq!(welcome_notice_for(&server, &ControllerIdentity::Local).await, None);
    assert!(server.config.fallback_error().is_none());
    let default_depth = crate::config::ScribeConfig::default().scrollback_lines;
    assert_eq!(server.config.get().scrollback_lines, default_depth);
}
