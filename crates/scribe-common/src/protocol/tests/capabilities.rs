//! `Hello` and `Welcome`: pinned bytes, and each capability field against the
//! peers that predate it.

use super::*;

#[derive(Serialize)]
#[serde(tag = "type")]
enum HelloWithoutJoinIntent {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        terminal_images: TerminalImageCapabilities,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum HelloWithoutCiRunBar {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum HelloWithoutPiProvider {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
        ci_run_bar: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum HelloWithoutAgentApi {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
        ci_run_bar: bool,
        pi_provider: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "type")]
enum WelcomeWithoutAgentApi {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        beads_flow: bool,
        pi_provider: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum HelloWithoutWorkspaceTransfer {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
        ci_run_bar: bool,
        pi_provider: bool,
        agent_api: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum WelcomeWithoutWorkspaceTransfer {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        beads_flow: bool,
        pi_provider: bool,
        agent_api: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum HelloWithoutWorkspaceMove {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
        ci_run_bar: bool,
        pi_provider: bool,
        agent_api: bool,
        workspace_transfer: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum WelcomeWithoutWorkspaceMove {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        beads_flow: bool,
        pi_provider: bool,
        agent_api: bool,
        workspace_transfer: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum HelloWithoutTabTransfer {
    Hello {
        window_id: Option<WindowId>,
        clipboard_gating: bool,
        takeover: bool,
        join_window: bool,
        terminal_images: TerminalImageCapabilities,
        ci_run_bar: bool,
        pi_provider: bool,
        agent_api: bool,
        workspace_transfer: bool,
        workspace_move: bool,
        ai_background_wait: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum WelcomeWithoutTabTransfer {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        beads_flow: bool,
        pi_provider: bool,
        agent_api: bool,
        workspace_transfer: bool,
        workspace_move: bool,
    },
}

/// `Welcome` as every build before `config_fallback` declares it.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum WelcomeWithoutConfigFallback {
    Welcome {
        window_id: WindowId,
        #[serde(default)]
        session_controls: bool,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
        beads_flow: bool,
        pi_provider: bool,
        agent_api: bool,
        workspace_transfer: bool,
        workspace_move: bool,
        tab_transfer: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
enum WelcomeWithoutPiProvider {
    Welcome {
        window_id: WindowId,
        other_windows: Vec<WindowId>,
        clipboard_gating: bool,
        participant_id: Option<u64>,
        terminal_images: TerminalImageCapabilities,
        beads_detail: bool,
        beads_write: bool,
    },
}

const GOLDEN_WINDOW_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
const GOLDEN_OTHER_WINDOW_ID: &str = "cccccccc-dddd-4eee-8fff-000000000000";

fn golden_window(id: &str) -> WindowId {
    id.parse().expect("golden window id parses")
}

fn lower_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut hex, byte| {
        write!(hex, "{byte:02x}").expect("write to a String");
        hex
    })
}

fn from_lower_hex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).expect("golden hex digit pair"))
        .collect()
}

/// Every field that predates `protocol_generation` set to a non-default
/// value, so none of those keys is skipped. `program_resume` came after it
/// and is left unannounced, which writes no key.
fn fully_populated_hello() -> ClientMessage {
    ClientMessage::Hello {
        window_id: Some(golden_window(GOLDEN_WINDOW_ID)),
        clipboard_gating: true,
        takeover: true,
        join_window: true,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
        tab_transfer: true,
        ai_background_wait: true,
        lan_approval_dismiss: true,
        program_resume: false,
        binary_output: true,
        protocol_generation: None,
    }
}

/// Every field that predates `protocol_generation` set to a non-default
/// value, so none of those keys is skipped.
fn fully_populated_welcome() -> ServerMessage {
    ServerMessage::Welcome {
        window_id: golden_window(GOLDEN_WINDOW_ID),
        session_controls: true,
        other_windows: vec![golden_window(GOLDEN_OTHER_WINDOW_ID)],
        clipboard_gating: true,
        participant_id: Some(7),
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
        tab_transfer: true,
        config_fallback: Some("config.toml: bad value".to_owned()),
        protocol_generation: None,
    }
}

/// [`fully_populated_hello`] from a build that announces generation 1.
fn hello_announcing_a_generation() -> ClientMessage {
    let mut hello = fully_populated_hello();
    if let ClientMessage::Hello { protocol_generation, .. } = &mut hello {
        *protocol_generation = Some(1);
    }
    hello
}

/// [`fully_populated_welcome`] from a build that announces generation 1.
fn welcome_announcing_a_generation() -> ServerMessage {
    let mut welcome = fully_populated_welcome();
    if let ServerMessage::Welcome { protocol_generation, .. } = &mut welcome {
        *protocol_generation = Some(1);
    }
    welcome
}

// Captured from the encoder before `bare_hello` and `bare_welcome` existed:
// the named-map bytes of a handshake with every key present, and of one
// with every field at the value a missing key decodes to.
const GOLDEN_FULL_HELLO: &str = concat!(
    "8fa474797065a548656c6c6fa977696e646f775f6964c410aaaaaaaabbbb4ccc8dddeeeeeeeeeeee",
    "b0636c6970626f6172645f676174696e67c3a874616b656f766572c3ab6a6f696e5f77696e646f77",
    "c3af7465726d696e616c5f696d6167657382af72756e74696d655f656e61626c6564c3a866656174",
    "757265737faa63695f72756e5f626172c3ab70695f70726f7669646572c3a96167656e745f617069",
    "c3b2776f726b73706163655f7472616e73666572c3ae776f726b73706163655f6d6f7665c3ac7461",
    "625f7472616e73666572c3b261695f6261636b67726f756e645f77616974c3b46c616e5f61707072",
    "6f76616c5f6469736d697373c3ad62696e6172795f6f7574707574c3",
);
const GOLDEN_FULL_WELCOME: &str = concat!(
    "de0010a474797065a757656c636f6d65a977696e646f775f6964c410aaaaaaaabbbb4ccc8dddeeee",
    "eeeeeeeeb073657373696f6e5f636f6e74726f6c73c3ad6f746865725f77696e646f777391c410cc",
    "ccccccdddd4eee8fff000000000000b0636c6970626f6172645f676174696e67c3ae706172746963",
    "6970616e745f696407af7465726d696e616c5f696d6167657382af72756e74696d655f656e61626c",
    "6564c3a866656174757265737fac62656164735f64657461696cc3ab62656164735f7772697465c3",
    "aa62656164735f666c6f77c3ab70695f70726f7669646572c3a96167656e745f617069c3b2776f72",
    "6b73706163655f7472616e73666572c3ae776f726b73706163655f6d6f7665c3ac7461625f747261",
    "6e73666572c3af636f6e6669675f66616c6c6261636bb6636f6e6669672e746f6d6c3a2062616420",
    "76616c7565",
);
const GOLDEN_BARE_HELLO: &str = concat!(
    "8ea474797065a548656c6c6fa977696e646f775f6964c0b0636c6970626f6172645f676174696e67",
    "c2a874616b656f766572c2ab6a6f696e5f77696e646f77c2af7465726d696e616c5f696d61676573",
    "82af72756e74696d655f656e61626c6564c2a8666561747572657300aa63695f72756e5f626172c2",
    "ab70695f70726f7669646572c2a96167656e745f617069c2b2776f726b73706163655f7472616e73",
    "666572c2ae776f726b73706163655f6d6f7665c2ac7461625f7472616e73666572c2b261695f6261",
    "636b67726f756e645f77616974c2b46c616e5f617070726f76616c5f6469736d697373c2",
);
const GOLDEN_BARE_WELCOME: &str = concat!(
    "8fa474797065a757656c636f6d65a977696e646f775f6964c410aaaaaaaabbbb4ccc8dddeeeeeeee",
    "eeeeb073657373696f6e5f636f6e74726f6c73c2ad6f746865725f77696e646f777390b0636c6970",
    "626f6172645f676174696e67c2ae7061727469636970616e745f6964c0af7465726d696e616c5f69",
    "6d6167657382af72756e74696d655f656e61626c6564c2a8666561747572657300ac62656164735f",
    "64657461696cc2ab62656164735f7772697465c2aa62656164735f666c6f77c2ab70695f70726f76",
    "69646572c2a96167656e745f617069c2b2776f726b73706163655f7472616e73666572c2ae776f72",
    "6b73706163655f6d6f7665c2ac7461625f7472616e73666572c2",
);

/// The key `protocol_generation` (a 19-byte fixstr) followed by the value 1.
const GENERATION_KEY_AND_VALUE: &str = "b370726f746f636f6c5f67656e65726174696f6e01";

/// A handshake frame holding only the keys with no `#[serde(default)]`.
#[derive(Serialize)]
#[serde(tag = "type")]
enum RequiredKeysOnly {
    Hello { window_id: Option<WindowId> },
    Welcome { window_id: WindowId, other_windows: Vec<WindowId> },
}

fn named_hex<T: Serialize>(message: &T) -> String {
    lower_hex(&rmp_serde::to_vec_named(message).expect("serialize handshake frame"))
}

// @lat: [[protocol#Protocol#Client Messages#Connection]]
#[test]
fn hello_and_welcome_keep_their_pinned_named_map_bytes() {
    assert_eq!(named_hex(&fully_populated_hello()), GOLDEN_FULL_HELLO);
    assert_eq!(named_hex(&fully_populated_welcome()), GOLDEN_FULL_WELCOME);

    // The pinned bytes decode, and what they decode to encodes back to them.
    for golden in [GOLDEN_FULL_HELLO, GOLDEN_BARE_HELLO] {
        let decoded: ClientMessage =
            rmp_serde::from_slice(&from_lower_hex(golden)).expect("decode pinned Hello");
        assert!(matches!(decoded, ClientMessage::Hello { .. }));
        assert_eq!(named_hex(&decoded), golden);
    }
    for golden in [GOLDEN_FULL_WELCOME, GOLDEN_BARE_WELCOME] {
        let decoded: ServerMessage =
            rmp_serde::from_slice(&from_lower_hex(golden)).expect("decode pinned Welcome");
        assert!(matches!(decoded, ServerMessage::Welcome { .. }));
        assert_eq!(named_hex(&decoded), golden);
    }
}

// @lat: [[protocol#Protocol#Client Messages#Connection]]
#[test]
fn a_bare_handshake_frame_encodes_as_every_field_at_its_missing_key_value() {
    assert_eq!(named_hex(&ClientMessage::bare_hello(None)), GOLDEN_BARE_HELLO);
    assert_eq!(
        named_hex(&ServerMessage::bare_welcome(golden_window(GOLDEN_WINDOW_ID))),
        GOLDEN_BARE_WELCOME
    );

    // A peer that sends nothing but the frame's required keys decodes to
    // the same value the constructors build.
    let hello = rmp_serde::to_vec_named(&RequiredKeysOnly::Hello { window_id: None })
        .expect("serialize minimal Hello");
    let decoded_hello: ClientMessage = rmp_serde::from_slice(&hello).expect("decode minimal Hello");
    assert_eq!(named_hex(&decoded_hello), GOLDEN_BARE_HELLO);
    let welcome = rmp_serde::to_vec_named(&RequiredKeysOnly::Welcome {
        window_id: golden_window(GOLDEN_WINDOW_ID),
        other_windows: Vec::new(),
    })
    .expect("serialize minimal Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&welcome).expect("decode minimal Welcome");
    assert_eq!(named_hex(&decoded_welcome), GOLDEN_BARE_WELCOME);
}

// @lat: [[protocol#Protocol#Local Compatibility Shims#Build identity]]
#[test]
fn protocol_generation_is_additive_in_both_directions() {
    // A build that announces none writes the bytes pinned before the field
    // existed (`hello_and_welcome_keep_their_pinned_named_map_bytes`), and
    // those bytes read back as "none announced".
    let old_hello: ClientMessage =
        rmp_serde::from_slice(&from_lower_hex(GOLDEN_FULL_HELLO)).expect("decode old Hello");
    assert!(matches!(old_hello, ClientMessage::Hello { protocol_generation: None, .. }));
    let old_welcome: ServerMessage =
        rmp_serde::from_slice(&from_lower_hex(GOLDEN_FULL_WELCOME)).expect("decode old Welcome");
    assert!(matches!(old_welcome, ServerMessage::Welcome { protocol_generation: None, .. }));

    // A build that announces one writes the same frame with one more key at
    // the end: the map header counts one more entry, and nothing else moves.
    let hello = named_hex(&hello_announcing_a_generation());
    let fifteen_keys = GOLDEN_FULL_HELLO.strip_prefix("8f").expect("a 15-key Hello map");
    assert_eq!(hello, format!("de0010{fifteen_keys}{GENERATION_KEY_AND_VALUE}"));
    let welcome = named_hex(&welcome_announcing_a_generation());
    let sixteen_keys = GOLDEN_FULL_WELCOME.strip_prefix("de0010").expect("a 16-key Welcome map");
    assert_eq!(welcome, format!("de0011{sixteen_keys}{GENERATION_KEY_AND_VALUE}"));

    // It reads back, and a schema without the field ignores it.
    let (hello_bytes, welcome_bytes) = (from_lower_hex(&hello), from_lower_hex(&welcome));
    let new_hello: ClientMessage = rmp_serde::from_slice(&hello_bytes).expect("decode Hello");
    assert!(matches!(new_hello, ClientMessage::Hello { protocol_generation: Some(1), .. }));
    let new_welcome: ServerMessage = rmp_serde::from_slice(&welcome_bytes).expect("decode Welcome");
    assert!(matches!(new_welcome, ServerMessage::Welcome { protocol_generation: Some(1), .. }));
    let _: HelloWithoutTabTransfer =
        rmp_serde::from_slice(&hello_bytes).expect("old client schema decodes new Hello");
    let _: WelcomeWithoutConfigFallback =
        rmp_serde::from_slice(&welcome_bytes).expect("old server schema decodes new Welcome");

    // The constructors stand in for a peer that announces none.
    assert!(matches!(
        ClientMessage::bare_hello(None),
        ClientMessage::Hello { protocol_generation: None, .. }
    ));
    assert!(matches!(
        ServerMessage::bare_welcome(golden_window(GOLDEN_WINDOW_ID)),
        ServerMessage::Welcome { protocol_generation: None, .. }
    ));
}

/// The key `program_resume` (a 14-byte fixstr) followed by `true`.
const PROGRAM_RESUME_KEY_AND_TRUE: &str = "ae70726f6772616d5f726573756d65c3";
/// The key `binary_output` followed by `true`: the last pair of
/// [`GOLDEN_FULL_HELLO`], which `program_resume` is declared just ahead of.
const BINARY_OUTPUT_KEY_AND_TRUE: &str = "ad62696e6172795f6f7574707574c3";

// @lat: [[test#Test Harness#Program Resume#The wire additions are additive]]
#[test]
fn hello_program_resume_is_additive_in_both_directions() {
    // A build that does not announce it writes the bytes pinned before the
    // field existed, and those bytes read back as "not announced".
    for golden in [GOLDEN_FULL_HELLO, GOLDEN_BARE_HELLO] {
        let old: ClientMessage =
            rmp_serde::from_slice(&from_lower_hex(golden)).expect("decode old Hello");
        assert!(matches!(old, ClientMessage::Hello { program_resume: false, .. }));
    }

    // A build that announces it writes one more pair and moves nothing else.
    let mut announcing = fully_populated_hello();
    if let ClientMessage::Hello { program_resume, .. } = &mut announcing {
        *program_resume = true;
    }
    let hello = named_hex(&announcing);
    let before_binary_output = GOLDEN_FULL_HELLO
        .strip_prefix("8f")
        .and_then(|pairs| pairs.strip_suffix(BINARY_OUTPUT_KEY_AND_TRUE))
        .expect("a 15-key Hello map ending in binary_output");
    assert_eq!(
        hello,
        format!(
            "de0010{before_binary_output}{PROGRAM_RESUME_KEY_AND_TRUE}{BINARY_OUTPUT_KEY_AND_TRUE}"
        )
    );

    // It reads back, and a schema without the field ignores it.
    let bytes = from_lower_hex(&hello);
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("decode Hello");
    assert!(matches!(decoded, ClientMessage::Hello { program_resume: true, .. }));
    let _: HelloWithoutTabTransfer =
        rmp_serde::from_slice(&bytes).expect("old server schema decodes new Hello");
}

// @lat: [[test#Test Harness#Pi Provider Compatibility#Local capability negotiation]]
#[test]
fn old_hello_and_welcome_default_pi_provider_to_false() {
    let hello = HelloWithoutPiProvider::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
    };
    let hello_bytes = rmp_serde::to_vec_named(&hello).expect("serialize old Hello");
    let decoded_hello: ClientMessage =
        rmp_serde::from_slice(&hello_bytes).expect("deserialize old Hello");
    assert!(matches!(
        decoded_hello,
        ClientMessage::Hello { pi_provider: false, binary_output: false, .. }
    ));

    let welcome = WelcomeWithoutPiProvider::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
    };
    let welcome_bytes = rmp_serde::to_vec_named(&welcome).expect("serialize old Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&welcome_bytes).expect("deserialize old Welcome");
    assert!(matches!(decoded_welcome, ServerMessage::Welcome { pi_provider: false, .. }));
}

#[test]
fn old_peers_ignore_new_pi_provider_and_binary_output_capability_fields() {
    let hello = fully_populated_hello();
    let hello_bytes = rmp_serde::to_vec_named(&hello).expect("serialize new Hello");
    let _: HelloWithoutPiProvider =
        rmp_serde::from_slice(&hello_bytes).expect("old client schema decodes new Hello");
    let decoded: ClientMessage =
        rmp_serde::from_slice(&hello_bytes).expect("current schema decodes new Hello");
    assert!(matches!(decoded, ClientMessage::Hello { binary_output: true, .. }));

    let welcome = fully_populated_welcome();
    let welcome_bytes = rmp_serde::to_vec_named(&welcome).expect("serialize new Welcome");
    let _: WelcomeWithoutPiProvider =
        rmp_serde::from_slice(&welcome_bytes).expect("old server schema decodes new Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&welcome_bytes).expect("new server schema decodes Welcome");
    assert!(matches!(decoded_welcome, ServerMessage::Welcome { agent_api: true, .. }));
}

// @lat: [[protocol#Protocol#Client Messages#Connection]]
#[test]
fn old_hello_and_welcome_default_agent_api_to_false() {
    let hello = HelloWithoutAgentApi::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
        pi_provider: true,
    };
    let hello_bytes = rmp_serde::to_vec_named(&hello).expect("serialize old Hello");
    let decoded_hello: ClientMessage =
        rmp_serde::from_slice(&hello_bytes).expect("deserialize old Hello");
    assert!(matches!(decoded_hello, ClientMessage::Hello { agent_api: false, .. }));

    let welcome = WelcomeWithoutAgentApi::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
    };
    let welcome_bytes = rmp_serde::to_vec_named(&welcome).expect("serialize old Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&welcome_bytes).expect("deserialize old Welcome");
    assert!(matches!(
        decoded_welcome,
        ServerMessage::Welcome { agent_api: false, session_controls: false, .. }
    ));
}

// @lat: [[protocol#Client Messages#Workspace transfer]]
#[test]
fn workspace_transfer_capability_defaults_for_old_peers() {
    let old_hello = HelloWithoutWorkspaceTransfer::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
        pi_provider: true,
        agent_api: true,
    };
    let old_hello_bytes = rmp_serde::to_vec_named(&old_hello).expect("serialize old Hello");
    let decoded_hello: ClientMessage =
        rmp_serde::from_slice(&old_hello_bytes).expect("deserialize old Hello");
    assert!(matches!(decoded_hello, ClientMessage::Hello { workspace_transfer: false, .. }));

    let old_welcome = WelcomeWithoutWorkspaceTransfer::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
    };
    let old_welcome_bytes = rmp_serde::to_vec_named(&old_welcome).expect("serialize old Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&old_welcome_bytes).expect("deserialize old Welcome");
    assert!(matches!(decoded_welcome, ServerMessage::Welcome { workspace_transfer: false, .. }));

    let new_hello = fully_populated_hello();
    let new_hello_bytes = rmp_serde::to_vec_named(&new_hello).expect("serialize new Hello");
    let _: HelloWithoutWorkspaceTransfer =
        rmp_serde::from_slice(&new_hello_bytes).expect("old client schema decodes new Hello");

    let new_welcome = fully_populated_welcome();
    let new_welcome_bytes = rmp_serde::to_vec_named(&new_welcome).expect("serialize new Welcome");
    let _: WelcomeWithoutWorkspaceTransfer =
        rmp_serde::from_slice(&new_welcome_bytes).expect("old server schema decodes new Welcome");
}

// @lat: [[protocol#Client Messages#Workspace move]]
#[test]
fn workspace_move_capability_defaults_for_old_peers() {
    let old_hello = HelloWithoutWorkspaceMove::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
    };
    let old_hello_bytes = rmp_serde::to_vec_named(&old_hello).expect("serialize old Hello");
    let decoded_hello: ClientMessage =
        rmp_serde::from_slice(&old_hello_bytes).expect("deserialize old Hello");
    assert!(matches!(decoded_hello, ClientMessage::Hello { workspace_move: false, .. }));

    let old_welcome = WelcomeWithoutWorkspaceMove::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
    };
    let old_welcome_bytes = rmp_serde::to_vec_named(&old_welcome).expect("serialize old Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&old_welcome_bytes).expect("deserialize old Welcome");
    assert!(matches!(decoded_welcome, ServerMessage::Welcome { workspace_move: false, .. }));

    let new_hello = fully_populated_hello();
    let new_hello_bytes = rmp_serde::to_vec_named(&new_hello).expect("serialize new Hello");
    let _: HelloWithoutWorkspaceMove =
        rmp_serde::from_slice(&new_hello_bytes).expect("old client schema decodes new Hello");

    let new_welcome = fully_populated_welcome();
    let new_welcome_bytes = rmp_serde::to_vec_named(&new_welcome).expect("serialize new Welcome");
    let _: WelcomeWithoutWorkspaceMove =
        rmp_serde::from_slice(&new_welcome_bytes).expect("old server schema decodes new Welcome");
}

// @lat: [[protocol#Client Messages#Workspace transfer]]
#[test]
fn tab_transfer_capability_defaults_for_old_peers() {
    let old_hello = HelloWithoutTabTransfer::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
        ci_run_bar: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
        ai_background_wait: true,
    };
    let old_hello_bytes = rmp_serde::to_vec_named(&old_hello).expect("serialize old Hello");
    let decoded_hello: ClientMessage =
        rmp_serde::from_slice(&old_hello_bytes).expect("deserialize old Hello");
    assert!(matches!(decoded_hello, ClientMessage::Hello { tab_transfer: false, .. }));

    let old_welcome = WelcomeWithoutTabTransfer::Welcome {
        window_id: WindowId::new(),
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: None,
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
    };
    let old_welcome_bytes = rmp_serde::to_vec_named(&old_welcome).expect("serialize old Welcome");
    let decoded_welcome: ServerMessage =
        rmp_serde::from_slice(&old_welcome_bytes).expect("deserialize old Welcome");
    assert!(matches!(decoded_welcome, ServerMessage::Welcome { tab_transfer: false, .. }));

    let new_hello = fully_populated_hello();
    let new_hello_bytes = rmp_serde::to_vec_named(&new_hello).expect("serialize new Hello");
    let _: HelloWithoutTabTransfer =
        rmp_serde::from_slice(&new_hello_bytes).expect("old client schema decodes new Hello");

    let new_welcome = fully_populated_welcome();
    let new_welcome_bytes = rmp_serde::to_vec_named(&new_welcome).expect("serialize new Welcome");
    let _: WelcomeWithoutTabTransfer =
        rmp_serde::from_slice(&new_welcome_bytes).expect("old server schema decodes new Welcome");
}

/// `Welcome.config_fallback` is additive in both directions: an older
/// server's frame decodes with it absent, a frame that carries it decodes
/// under the older schema, and a frame without it is byte-identical to
/// what an older server sends.
// @lat: [[protocol#Server Messages#Connection#Config fallback notice]]
#[test]
fn welcome_config_fallback_is_additive_in_both_directions() {
    let window_id = WindowId::new();
    let old_welcome = WelcomeWithoutConfigFallback::Welcome {
        window_id,
        session_controls: true,
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: Some(3),
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
        tab_transfer: true,
    };
    let old_bytes = rmp_serde::to_vec_named(&old_welcome).expect("serialize old Welcome");
    let decoded: ServerMessage =
        rmp_serde::from_slice(&old_bytes).expect("current schema decodes old Welcome");
    assert!(matches!(decoded, ServerMessage::Welcome { config_fallback: None, .. }));

    let current = |config_fallback: Option<String>| ServerMessage::Welcome {
        window_id,
        session_controls: true,
        other_windows: Vec::new(),
        clipboard_gating: true,
        participant_id: Some(3),
        terminal_images: TerminalImageCapabilities::V1,
        beads_detail: true,
        beads_write: true,
        beads_flow: true,
        pi_provider: true,
        agent_api: true,
        workspace_transfer: true,
        workspace_move: true,
        tab_transfer: true,
        config_fallback,
        protocol_generation: None,
    };
    let quiet_bytes = rmp_serde::to_vec_named(&current(None)).expect("serialize Welcome");
    assert_eq!(quiet_bytes, old_bytes, "an absent notice leaves the old encoding untouched");

    let reason = "config error: config parse error: TOML parse error at line 3, column 9";
    let notice_bytes = rmp_serde::to_vec_named(&current(Some(reason.to_owned())))
        .expect("serialize Welcome with a notice");
    let _: WelcomeWithoutConfigFallback = rmp_serde::from_slice(&notice_bytes)
        .expect("old client schema decodes a Welcome that carries the notice");
    let round_trip: ServerMessage =
        rmp_serde::from_slice(&notice_bytes).expect("current schema decodes the notice");
    assert!(matches!(
        round_trip,
        ServerMessage::Welcome { config_fallback: Some(got), .. } if got == reason
    ));
}

#[test]
fn hello_without_join_intent_defaults_to_false() {
    let bytes = rmp_serde::to_vec_named(&HelloWithoutJoinIntent::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        terminal_images: TerminalImageCapabilities::V1,
    })
    .expect("serialize old Hello");

    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize old Hello");
    assert!(matches!(decoded, ClientMessage::Hello { join_window: false, .. }));
}

// @lat: [[protocol#Client Messages#CI Run State#Backward-compatible negotiation]]
#[test]
fn hello_without_ci_run_bar_capability_defaults_to_false() {
    let bytes = rmp_serde::to_vec_named(&HelloWithoutCiRunBar::Hello {
        window_id: Some(WindowId::new()),
        clipboard_gating: true,
        takeover: false,
        join_window: false,
        terminal_images: TerminalImageCapabilities::V1,
    })
    .expect("serialize old Hello");

    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize old Hello");
    assert!(matches!(decoded, ClientMessage::Hello { ci_run_bar: false, .. }));
}
