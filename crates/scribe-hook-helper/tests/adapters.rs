//! The shipped Claude and Codex hook adapters, run the way the AI tools run
//! them: `sh dist/ai-hook-<tool>.sh <event>` with the hook JSON on stdin, the
//! real helper on `SCRIBE_HOOK_HELPER`, and a listening socket standing in
//! for the server.
//!
//! Every failure on this channel is exit 0 with no output by contract, so an
//! adapter that sends an event token, state string or payload key the helper
//! no longer understands loses the event without a trace. The Codex adapter
//! builds its tokens inside a Python plan and the Claude adapter spells its
//! states as `--state=` flags; neither is visible to the literal scan in
//! `main.rs`, so this decodes what actually arrives.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use scribe_common::framing::read_message;
use scribe_common::ids::SessionId;
use scribe_common::protocol::ClientMessage;
use tokio::io::AsyncWriteExt as _;
use tokio::net::UnixListener;
use tokio::process::Command;

/// Hook document both tools' events are driven with. `prompt` starts with a
/// blank line and carries a `;` so the Codex task label shows its trimming.
const HOOK_DOCUMENT: &str = r#"{"session_id":"conv-1","prompt":"\n  Fix the login bug; then test\nsecond line","last_assistant_message":"Done. Anything else?","transcript_path":"~/.codex/sessions/rollout.jsonl"}"#;

/// One usage record: 84,000 of 200,000 tokens, which the Codex adapter
/// reports as 42 percent.
const TRANSCRIPT: &str = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":200000,"last_token_usage":{"total_tokens":84000}}}}
"#;

/// What each Codex adapter event must deliver, in order.
const CODEX_CASES: &[(&str, &[&str])] = &[
    (
        "session_start",
        &[
            "TaskLabelCleared",
            r#"StateChanged { state: IdlePrompt, conversation_id: Some("conv-1") }"#,
        ],
    ),
    (
        "user_prompt_submit",
        &[
            r#"StateChanged { state: Processing, conversation_id: Some("conv-1") }"#,
            r#"PromptReceived { text: "\n  Fix the login bug; then test\nsecond line", conversation_id: Some("conv-1") }"#,
            r#"TaskLabelChanged { label: "Fix the login bug, then test" }"#,
        ],
    ),
    (
        "permission_request",
        &[r#"StateChanged { state: PermissionPrompt, conversation_id: Some("conv-1") }"#],
    ),
    ("pre_tool_use", &["StateChanged { state: Processing, conversation_id: None }"]),
    (
        "post_tool_use",
        &[
            "StateChanged { state: Processing, conversation_id: None }",
            "ContextChanged { fill_percent: 42 }",
        ],
    ),
    (
        "stop",
        &[
            r#"SessionStopped { last_message: "Done. Anything else?", conversation_id: Some("conv-1") }"#,
            "ContextChanged { fill_percent: 42 }",
        ],
    ),
    ("session_end", &["StateCleared"]),
    // Registered by installs older than the one-adapter-per-event layout; a
    // package upgrade replaces the adapter before the installer rewrites
    // `~/.codex`, so these must keep working.
    ("tool_processing", &["StateChanged { state: Processing, conversation_id: None }"]),
    ("context", &["ContextChanged { fill_percent: 42 }"]),
];

/// What each Claude adapter event must deliver, in order.
const CLAUDE_CASES: &[(&str, &[&str])] = &[
    ("permission_prompt", &["StateChanged { state: PermissionPrompt, conversation_id: None }"]),
    ("error", &["StateChanged { state: Error, conversation_id: None }"]),
    ("pre_ask_user_question", &["StateChanged { state: WaitingForInput, conversation_id: None }"]),
    ("post_ask_user_question", &["StateChanged { state: Processing, conversation_id: None }"]),
    (
        "user_prompt_submit",
        &[
            r#"StateChanged { state: Processing, conversation_id: Some("conv-1") }"#,
            r#"PromptReceived { text: "\n  Fix the login bug; then test\nsecond line", conversation_id: Some("conv-1") }"#,
        ],
    ),
    (
        "stop",
        &[
            r#"SessionStopped { last_message: "Done. Anything else?", conversation_id: Some("conv-1") }"#,
        ],
    ),
    ("session_end", &["StateCleared"]),
];

/// The field-free half of each Codex event, which is all the adapter can
/// send when `python3` is missing or dies. Its state strings are a second
/// copy of the ones in the Python plan.
const CODEX_WITHOUT_PYTHON: &[(&str, &[&str])] = &[
    (
        "session_start",
        &["TaskLabelCleared", "StateChanged { state: IdlePrompt, conversation_id: None }"],
    ),
    ("user_prompt_submit", &["StateChanged { state: Processing, conversation_id: None }"]),
    ("permission_request", &["StateChanged { state: PermissionPrompt, conversation_id: None }"]),
    ("post_tool_use", &["StateChanged { state: Processing, conversation_id: None }"]),
    ("stop", &[r#"SessionStopped { last_message: "", conversation_id: None }"#]),
    ("session_end", &["StateCleared"]),
];

fn dist_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist")
}

/// A private home, runtime and cache directory plus the socket the helper
/// is pointed at, so the Codex adapter's transcript lookup and memo cache
/// never touch the developer's own.
struct Sandbox {
    root: PathBuf,
    socket: PathBuf,
    listener: UnixListener,
    session_id: SessionId,
}

impl Sandbox {
    fn new(tag: &str) -> Result<Self, String> {
        let session_id = SessionId::new();
        let unique: String = session_id.to_full_string().chars().take(8).collect();
        let stem = format!("sh-{tag}-{}-{unique}", std::process::id());
        let root = std::env::temp_dir().join(&stem);
        let socket = std::env::temp_dir().join(format!("{stem}.sock"));
        let sessions = root.join("home/.codex/sessions");
        for dir in [sessions.clone(), root.join("run"), root.join("cache"), root.join("bin")] {
            std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
        }
        std::fs::write(sessions.join("rollout.jsonl"), TRANSCRIPT)
            .map_err(|e| format!("write transcript: {e}"))?;
        let listener = UnixListener::bind(&socket).map_err(|e| format!("bind: {e}"))?;
        Ok(Self { root, socket, listener, session_id })
    }

    /// Shadow `python3` with a shim that fails, as on a box without it.
    fn break_python(&self) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt as _;
        let shim = self.root.join("bin/python3");
        std::fs::write(&shim, "#!/bin/sh\nexit 1\n").map_err(|e| format!("write shim: {e}"))?;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod shim: {e}"))
    }

    /// Run one adapter invocation and return the events that reached the
    /// socket, each rendered as its `HookEventKind` debug form.
    async fn run(&self, script: &str, event: &str, document: &str) -> Result<Vec<String>, String> {
        let path = std::env::var("PATH").map_err(|e| format!("PATH: {e}"))?;
        let mut child = Command::new("sh")
            .arg(dist_dir().join(script))
            .arg(event)
            .env_clear()
            .env("PATH", format!("{}:{path}", self.root.join("bin").display()))
            .env("HOME", self.root.join("home"))
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("SCRIBE_HOOK_HELPER", env!("CARGO_BIN_EXE_scribe-hook-helper"))
            .env("SCRIBE_HOOK_SOCK", &self.socket)
            .env("SCRIBE_SESSION_ID", self.session_id.to_full_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn sh {script}: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("adapter stdin was not piped")?;
        stdin.write_all(document.as_bytes()).await.map_err(|e| format!("write stdin: {e}"))?;
        drop(stdin);

        // Each helper waits for the server to close its connection, so the
        // socket is served while the adapter runs, not after it.
        let mut events = Vec::new();
        let exit = child.wait_with_output();
        tokio::pin!(exit);
        let output = loop {
            tokio::select! {
                accepted = self.listener.accept() => events.push(self.read_event(accepted).await?),
                finished = &mut exit => break finished.map_err(|e| format!("wait: {e}"))?,
            }
        };
        // A helper that gave up waiting has still written its whole frame.
        while let Ok(accepted) =
            tokio::time::timeout(Duration::from_millis(50), self.listener.accept()).await
        {
            events.push(self.read_event(accepted).await?);
        }

        if !output.status.success() || !output.stdout.is_empty() || !output.stderr.is_empty() {
            return Err(format!(
                "{script} {event} broke the silent contract: {:?}, stdout {:?}, stderr {:?}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ));
        }
        Ok(events)
    }

    async fn read_event(
        &self,
        accepted: std::io::Result<(tokio::net::UnixStream, tokio::net::unix::SocketAddr)>,
    ) -> Result<String, String> {
        let (mut stream, _) = accepted.map_err(|e| format!("accept: {e}"))?;
        let message: ClientMessage =
            read_message(&mut stream).await.map_err(|e| format!("read frame: {e}"))?;
        let ClientMessage::HookEvent(event) = message else {
            return Err(format!("expected a HookEvent, got {message:?}"));
        };
        if event.session_id != self.session_id {
            return Err(format!("event for the wrong session: {event:?}"));
        }
        Ok(format!("{:?} {:?}", event.provider, event.kind))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        drop(std::fs::remove_file(&self.socket));
        drop(std::fs::remove_dir_all(&self.root));
    }
}

/// The python-less fallback must not be what makes these tests pass.
fn require_python3() {
    let works = std::process::Command::new("python3")
        .args(["-c", "import json"])
        .status()
        .is_ok_and(|status| status.success());
    assert!(works, "these tests drive the adapters' python3 path and need python3 on PATH");
}

/// Run every case through one adapter and compare what reached the socket.
async fn check_cases(
    script: &str,
    provider: &str,
    cases: &[(&str, &[&str])],
    python: bool,
) -> Result<(), String> {
    let sandbox = Sandbox::new("ad")?;
    if !python {
        sandbox.break_python()?;
    }
    for (event, expected) in cases {
        let got = sandbox.run(script, event, HOOK_DOCUMENT).await?;
        let want: Vec<String> = expected.iter().map(|kind| format!("{provider} {kind}")).collect();
        if got != want {
            return Err(format!(
                "`{script} {event}` (python3 available: {python}) delivered {got:#?}, expected {want:#?}"
            ));
        }
    }
    Ok(())
}

/// Adapter event names an installer registers: every `<adapter> <name>`
/// command in the setup script.
fn registered_events(setup_script: &str) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(dist_dir().join(setup_script))
        .map_err(|e| format!("read {setup_script}: {e}"))?;
    let mut names: Vec<String> = text
        .split("{adapter}")
        .skip(1)
        .map(|rest| {
            rest.trim_start_matches(['"', ' '])
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '_')
                .collect::<String>()
        })
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    Ok(names)
}

#[tokio::test]
async fn codex_adapter_delivers_every_event_it_plans() {
    require_python3();
    check_cases("ai-hook-codex.sh", "CodexCode", CODEX_CASES, true).await.expect("Codex adapter");
}

#[tokio::test]
async fn claude_adapter_delivers_every_event_it_maps() {
    require_python3();
    check_cases("ai-hook-claude.sh", "ClaudeCode", CLAUDE_CASES, true)
        .await
        .expect("Claude adapter");
}

#[tokio::test]
async fn codex_adapter_without_python_delivers_the_field_free_events() {
    check_cases("ai-hook-codex.sh", "CodexCode", CODEX_WITHOUT_PYTHON, false)
        .await
        .expect("Codex adapter without python3");
}

/// Thread-spawn agents inherit the root terminal's session id; their events
/// must not reach the root session's state.
#[tokio::test]
async fn codex_adapter_drops_subagent_events() {
    require_python3();
    let sandbox = Sandbox::new("sub").expect("sandbox");
    let document = r#"{"session_id":"conv-1","prompt":"hello","subagent":{"id":"child"}}"#;
    for event in ["user_prompt_submit", "post_tool_use", "stop"] {
        let got = sandbox.run("ai-hook-codex.sh", event, document).await.expect("adapter run");
        assert!(got.is_empty(), "`ai-hook-codex.sh {event}` leaked a subagent event: {got:?}");
    }
}

/// A newly registered adapter event with no case above would be an
/// unpinned path through the adapter.
#[test]
fn every_registered_adapter_event_has_a_case() {
    for (setup_script, cases) in
        [("setup-codex-hooks.sh", CODEX_CASES), ("setup-claude-hooks.sh", CLAUDE_CASES)]
    {
        let registered = registered_events(setup_script).expect("setup script");
        assert!(registered.len() >= 7, "{setup_script} registers {registered:?}");
        for name in &registered {
            assert!(
                cases.iter().any(|(event, _)| event == name),
                "{setup_script} registers `{name}`, which no adapter case covers"
            );
        }
    }
}
