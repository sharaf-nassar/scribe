use std::path::PathBuf;

use scribe_common::ai_state::{AiProcessState, AiProvider};
use scribe_common::protocol::{PromptMarkKind, SessionContext};

/// Maximum length for window title strings (chars). Longer titles are truncated.
pub(crate) const MAX_TITLE_LEN: usize = 4096;

/// Longest Program Resume (OSC 7577) body the server will verify. The protocol
/// requires at least 2048 bytes for the whole sequence; a longer body cannot be
/// verified here and is ignored, leaving the earlier record in place.
const MAX_PROGRAM_RESUME_BODY_LEN: usize = 16 * 1024;

/// Maximum length for shell context fields (host, tmux session).
const MAX_CONTEXT_FIELD_LEN: usize = 256;

/// Events extracted from the PTY output stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetadataEvent {
    CwdChanged(PathBuf),
    /// An OSC 0/2 window title reached the terminal. Produced only by the
    /// `Term`'s own parser (`Event::Title` / `Event::ResetTitle`), never by the
    /// OSC interceptor: both parsers see the same bytes, so emitting it from
    /// both is one title frame and one registry write-lock per sequence too
    /// many.
    TitleChanged(String),
    /// An OSC 0/1 icon title reached the terminal through Scribe's parallel
    /// interceptor. OSC 0 also produces `TitleChanged` through the `Term`.
    IconTitleChanged(String),
    SessionContextChanged(SessionContext),
    TaskLabelChanged {
        provider: AiProvider,
        label: String,
    },
    TaskLabelCleared {
        provider: AiProvider,
    },
    /// A user prompt was submitted in a supported AI coding session.
    PromptReceived {
        provider: AiProvider,
        text: String,
    },
    AiStateChanged(AiProcessState),
    /// The AI state was explicitly cleared (OSC 1337 `ClaudeState=inactive`).
    AiStateCleared,
    /// Context-window % refresh from a status-line / usage-poll producer.
    /// Carries no state — the server patches `context` on the live
    /// `AiProcessState` for the matching provider and re-broadcasts. If no
    /// state has been established yet (or it belongs to a different
    /// provider), the event is dropped to avoid synthesizing a fake state.
    AiContextChanged {
        provider: AiProvider,
        context: u8,
    },
    /// Shell-integration sentinel that pre-arms the ED 3 filter for the next
    /// command. Emitted by `__scribe_preexec` (zsh) / DEBUG trap (bash) /
    /// equivalents when the user runs `claude` or `codex`. Lets
    /// `<tool> --resume` survive its pre-OSC-1337 ED 3 even after `ai_provider`
    /// has been cleared by an `AiStateCleared` from the previous run.
    AiProviderArmed {
        provider: AiProvider,
    },
    /// A BEL (0x07) reached the terminal. Produced only by the `Term`'s own
    /// parser (`Event::Bell`), never by the OSC interceptor: both parsers see
    /// the same bytes, so emitting it from both is one attention request per
    /// BEL too many.
    Bell,
    PromptMark {
        kind: PromptMarkKind,
        click_events: bool,
        exit_code: Option<i32>,
    },
    /// The unverified body of a Program Resume Protocol report (OSC 7577).
    /// The server checks it against the session's token; nothing here is
    /// trusted yet.
    ProgramResumeReport(String),
}

/// Stateless parser helpers that extract OSC metadata from a VTE Perform implementation.
pub struct MetadataParser;

impl MetadataParser {
    /// Process an OSC sequence and return a metadata event if one was extracted.
    /// The `params` slice contains the semicolon-delimited parts.
    #[must_use]
    pub fn process_osc(params: &[&[u8]]) -> Option<MetadataEvent> {
        let osc_number = params.first()?;

        match *osc_number {
            b"0" | b"1" => Self::parse_icon_title(params),
            b"7" => Self::parse_cwd(params),
            b"133" => Self::parse_prompt_mark(params),
            b"1337" => Self::parse_iterm2(params),
            b"7577" => Self::parse_program_resume(params),
            _ => None,
        }
    }

    fn parse_icon_title(params: &[&[u8]]) -> Option<MetadataEvent> {
        let payload = params.get(1..)?;
        let mut title = String::new();
        for (index, part) in payload.iter().enumerate() {
            if index > 0 {
                title.push(';');
            }
            title.push_str(&String::from_utf8_lossy(part));
        }
        Some(MetadataEvent::IconTitleChanged(truncate_chars(&title, MAX_TITLE_LEN)))
    }

    fn parse_cwd(params: &[&[u8]]) -> Option<MetadataEvent> {
        let uri_bytes = params.get(1)?;
        let uri = String::from_utf8_lossy(uri_bytes);

        // OSC 7 payload is a file:// URI: file://hostname/path
        let raw_path = uri.strip_prefix("file://").map_or_else(
            || Some(uri.as_ref()),
            |stripped| stripped.find('/').and_then(|i| stripped.get(i..)),
        )?;

        // Percent-decode the URI path (e.g. %20 → space) before constructing
        // a PathBuf, then normalize and re-validate that the result is still
        // absolute (excessive ".." could reduce it to a relative path).
        let decoded = percent_decode_path(raw_path);
        let normalized = normalize_path(&PathBuf::from(decoded));

        if normalized.is_absolute() { Some(MetadataEvent::CwdChanged(normalized)) } else { None }
    }

    /// A report body holds no `;`, so it is exactly one OSC parameter. Anything
    /// else, an oversized body included, was not received as sent and cannot
    /// be verified.
    fn parse_program_resume(params: &[&[u8]]) -> Option<MetadataEvent> {
        let [_, body] = params else { return None };
        if body.len() > MAX_PROGRAM_RESUME_BODY_LEN {
            return None;
        }
        let body = std::str::from_utf8(body).ok()?;
        Some(MetadataEvent::ProgramResumeReport(body.to_owned()))
    }

    fn parse_prompt_mark(params: &[&[u8]]) -> Option<MetadataEvent> {
        // params[1] is the mark letter, possibly followed by key=value pairs
        // separated by semicolons (each as a separate VTE param element).
        let mark_bytes = params.get(1)?;
        let mark_str = String::from_utf8_lossy(mark_bytes);
        // The mark letter may be just "A" or "A;k=s" within params[1],
        // or extras arrive in params[2..] as separate elements.
        let (letter, inline_rest) =
            mark_str.split_once(';').map_or((mark_str.as_ref(), ""), |(a, b)| (a, b));

        let kind = match letter {
            "A" => PromptMarkKind::PromptStart,
            "B" => PromptMarkKind::PromptEnd,
            "C" => PromptMarkKind::CommandStart,
            "D" => PromptMarkKind::CommandEnd,
            _ => return None,
        };

        let mut click_events = false;
        let mut exit_code: Option<i32> = None;

        // Check inline key=value pairs from within params[1] (e.g. "A;k=s").
        for kv in inline_rest.split(';').filter(|s| !s.is_empty()) {
            parse_prompt_param(kv, &mut click_events, &mut exit_code);
        }

        // Check additional VTE params (params[2..]).
        for raw in params.get(2..).unwrap_or_default() {
            let kv = String::from_utf8_lossy(raw);
            parse_prompt_param(kv.as_ref(), &mut click_events, &mut exit_code);
        }

        // For D mark, the exit code may also be a bare number in params[2].
        if kind == PromptMarkKind::CommandEnd
            && exit_code.is_none()
            && let Some(raw) = params.get(2)
        {
            let s = String::from_utf8_lossy(raw);
            exit_code = s.parse().ok();
        }

        Some(MetadataEvent::PromptMark { kind, click_events, exit_code })
    }

    /// Parse OSC 1337 iTerm2-extension payloads.
    ///
    /// Scribe used to recognize `<Provider>State=…`, `<Provider>Prompt=…`,
    /// `<Provider>TaskLabel=…`, `<Provider>Context=…`, and the legacy
    /// `AiState=…` formats here. Those AI-hook-originated payloads now arrive
    /// over the structured hook channel (see `scribe-common::hook`); the
    /// only OSC 1337 payloads still parsed are emitted from a shell with a
    /// real controlling TTY: `ScribeContext` (session context) and
    /// `ScribeAiLaunch=` (the pre-arm sentinel, FR-023).
    fn parse_iterm2(params: &[&[u8]]) -> Option<MetadataEvent> {
        let payload_bytes = params.get(1)?;
        let payload = String::from_utf8_lossy(payload_bytes);

        if payload == "ScribeContext" || payload.starts_with("ScribeContext=") {
            return Some(Self::parse_session_context(payload.as_ref(), params));
        }

        if let Some(provider_id) = payload.strip_prefix("ScribeAiLaunch=")
            && let Some(provider) = AiProvider::from_id(provider_id.trim())
        {
            return Some(MetadataEvent::AiProviderArmed { provider });
        }

        None
    }

    fn parse_session_context(payload: &str, params: &[&[u8]]) -> MetadataEvent {
        let mut remote = false;
        let mut host = None;
        let mut tmux_session = None;

        if let Some(inline_kv) = payload.strip_prefix("ScribeContext=") {
            Self::apply_session_context_param(inline_kv, &mut remote, &mut host, &mut tmux_session);
        }

        for raw in params.get(2..).unwrap_or_default() {
            let kv = String::from_utf8_lossy(raw);
            Self::apply_session_context_param(
                kv.as_ref(),
                &mut remote,
                &mut host,
                &mut tmux_session,
            );
        }

        MetadataEvent::SessionContextChanged(SessionContext { remote, host, tmux_session })
    }

    fn apply_session_context_param(
        kv: &str,
        remote: &mut bool,
        host: &mut Option<String>,
        tmux_session: &mut Option<String>,
    ) {
        let Some((key, value)) = kv.split_once('=') else { return };
        let value = sanitize_text_payload(value, MAX_CONTEXT_FIELD_LEN);
        match key {
            "remote" => *remote = value == "1" || value.eq_ignore_ascii_case("true"),
            "host" if !value.is_empty() => *host = Some(value),
            "tmux" if !value.is_empty() => *tmux_session = Some(value),
            _ => {}
        }
    }
}

/// Parse a single key=value parameter from an OSC 133 sequence.
fn parse_prompt_param(kv: &str, click_events: &mut bool, exit_code: &mut Option<i32>) {
    if let Some((key, value)) = kv.split_once('=') {
        match key {
            "click_events" => *click_events = value == "1",
            "exit_code" => *exit_code = value.parse().ok(),
            _ => {}
        }
    }
}

/// Truncate a string to at most `max_chars` Unicode characters.
pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// Remove control characters, trim whitespace, and truncate to a bounded size.
fn sanitize_text_payload(s: &str, max_chars: usize) -> String {
    let filtered: String = s.chars().filter(|ch| !ch.is_control()).collect();
    truncate_chars(filtered.trim(), max_chars)
}

/// Normalize a path by resolving `.` and `..` components without touching
/// the filesystem (no symlink resolution).
fn normalize_path(p: &std::path::Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Percent-decode a URI path component (e.g. `%20` → space, `%2F` → `/`).
///
/// Invalid `%XX` sequences (non-hex digits or truncated) are passed through
/// literally. The result is lossy-converted from bytes to a UTF-8 string.
fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let Some(&b) = bytes.get(i) else { break };
        if b == b'%'
            && let Some(decoded) =
                decode_percent_pair(bytes.get(i + 1).copied(), bytes.get(i + 2).copied())
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decode a `%XX` hex pair into a single byte.
fn decode_percent_pair(hi: Option<u8>, lo: Option<u8>) -> Option<u8> {
    let h = hex_digit_value(hi?)?;
    let l = hex_digit_value(lo?)?;
    Some(h << 4 | l)
}

/// Convert an ASCII hex digit to its numeric value (0–15).
fn hex_digit_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{MetadataEvent, MetadataParser};
    use scribe_common::ai_state::AiProvider;

    fn parse_iterm2(payload: &[&[u8]]) -> Option<MetadataEvent> {
        MetadataParser::process_osc(payload)
    }

    #[test]
    fn parses_session_context_from_shell_integration_params() {
        let event = parse_iterm2(&[
            b"1337",
            b"ScribeContext",
            b"remote=1",
            b"host=builder",
            b"tmux=editor",
        ]);

        match event {
            Some(MetadataEvent::SessionContextChanged(context)) => {
                assert!(context.remote);
                assert_eq!(context.host.as_deref(), Some("builder"));
                assert_eq!(context.tmux_session.as_deref(), Some("editor"));
            }
            other => panic!("expected session context event, got {other:?}"),
        }
    }

    #[test]
    fn parses_session_context_from_legacy_prefixed_payload() {
        let event =
            parse_iterm2(&[b"1337", b"ScribeContext=remote=1", b"host=builder", b"tmux=editor"]);

        match event {
            Some(MetadataEvent::SessionContextChanged(context)) => {
                assert!(context.remote);
                assert_eq!(context.host.as_deref(), Some("builder"));
                assert_eq!(context.tmux_session.as_deref(), Some("editor"));
            }
            other => panic!("expected legacy session context event, got {other:?}"),
        }
    }

    #[test]
    fn parses_pre_arm_sentinel_for_each_provider() {
        // FR-023: pre-arm sentinel OSC parsing is retained because it is
        // emitted from a real shell preexec with a controlling TTY, not
        // from a hook subprocess.
        let claude = parse_iterm2(&[b"1337", b"ScribeAiLaunch=claude_code"]);
        assert_eq!(
            claude,
            Some(MetadataEvent::AiProviderArmed { provider: AiProvider::ClaudeCode })
        );

        let codex = parse_iterm2(&[b"1337", b"ScribeAiLaunch=codex_code"]);
        assert_eq!(codex, Some(MetadataEvent::AiProviderArmed { provider: AiProvider::CodexCode }));
    }

    #[test]
    fn ignores_pre_arm_sentinel_with_unknown_provider() {
        let event = parse_iterm2(&[b"1337", b"ScribeAiLaunch=unknown_provider"]);
        assert!(event.is_none());
    }

    #[test]
    fn ai_hook_osc_payloads_are_no_longer_parsed() {
        // Per FR-022, all AI-hook-originated OSC 1337 payloads must be
        // unrecognized by the metadata parser. These are now delivered via
        // the structured hook channel (`scribe-common::hook`). Each call
        // below would have produced a `MetadataEvent` under the old parser.
        assert!(parse_iterm2(&[b"1337", b"ClaudeState=processing"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"CodexState=processing", b"tool=Bash"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"ClaudeState=inactive"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"ClaudePrompt=Fix the login bug"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"CodexPrompt=Add OAuth support"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"ClaudeContext=42"]).is_none());
        assert!(parse_iterm2(&[b"1337", b"AiState=state=processing"]).is_none());
    }

    fn collect_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read shell-integration dir") {
            let path = entry.expect("shell-integration dir entry").path();
            if path.is_dir() {
                collect_files(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    /// Every `1337;<payload>` literal in the shipped shell integrations must
    /// be one this parser turns into an event. A shell that writes a payload
    /// the parser ignores gets no error and no log line: the bytes go out on
    /// every prompt and nothing reads them.
    #[test]
    fn shipped_shell_integrations_emit_only_parsed_osc_1337_payloads() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist/shell-integration");
        let mut files = Vec::new();
        collect_files(&root, &mut files);

        let mut checked = 0;
        for path in files {
            let text =
                String::from_utf8_lossy(&std::fs::read(&path).expect("read script")).into_owned();
            for (idx, _) in text.match_indices("1337;") {
                // The literal part of the sequence, up to where the script
                // closes the string or splices a value in.
                let literal: String = text[idx..]
                    .chars()
                    .take_while(|c| !matches!(c, '\'' | '"' | '\\' | '%' | '$' | '(' | '\n'))
                    .collect();
                let params: Vec<&[u8]> = literal.split(';').map(str::as_bytes).collect();
                assert!(
                    MetadataParser::process_osc(&params).is_some(),
                    "{} writes OSC {literal:?}, which the metadata parser ignores",
                    path.display()
                );
                checked += 1;
            }
        }
        // Five shells, each with a context emit and two launch sentinels.
        assert!(checked >= 15, "expected the shipped OSC 1337 emits, found {checked}");
    }

    #[test]
    fn parses_icon_titles_without_losing_semicolons() {
        assert_eq!(
            MetadataParser::process_osc(&[b"1", b"alpha", b"beta"]),
            Some(MetadataEvent::IconTitleChanged(String::from("alpha;beta")))
        );
        assert_eq!(
            MetadataParser::process_osc(&[b"0", b""]),
            Some(MetadataEvent::IconTitleChanged(String::new()))
        );
    }
}
