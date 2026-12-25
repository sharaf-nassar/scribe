//! Wire-shape tests for [`crate::protocol`], one file per topic.
//!
//! What more than one topic needs lives here; each topic file reaches it, and
//! the module under test, through `use super::*`.

use super::*;
use crate::agent::{AGENT_SURFACE_VERSION, AgentCapabilityStatus, AgentPayload, AgentPolicyMode};
use serde::de::IgnoredAny;

mod agent;
mod beads;
mod capabilities;
mod ci;
mod releases;
mod remote;
mod sessions;
mod transfer;

/// Holds the named-msgpack tag of a struct serialized through
/// `#[serde(tag = "type")]` so wire-name assertions can read the tag
/// without bringing in `serde_json` or `rmpv` as dev-deps.
#[derive(Deserialize)]
struct InternalTagOnly {
    #[serde(rename = "type")]
    tag: String,
}

#[test]
fn server_message_clipboard_prompt_request_round_trips_through_msgpack_named() {
    // Spec 010 wire-tag stability check: the new ClipboardPromptRequest
    // variant must serialize with its PascalCase discriminator under the
    // ServerMessage `#[serde(tag = "type")]` shape so older peers can
    // detect-and-skip while newer peers round-trip the payload.
    let original = ServerMessage::ClipboardPromptRequest {
        session_id: SessionId::new(),
        request_id: PromptId(42),
        op: ClipboardOp::Write,
        selection: ClipboardSelection::Clipboard,
        preview: Some("hello world".to_string()),
    };
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize ClipboardPromptRequest");

    let tagged: InternalTagOnly =
        rmp_serde::from_slice(&bytes).expect("decode ClipboardPromptRequest as tag-only");
    assert_eq!(tagged.tag, "ClipboardPromptRequest");

    let decoded: ServerMessage =
        rmp_serde::from_slice(&bytes).expect("deserialize ClipboardPromptRequest");
    match decoded {
        ServerMessage::ClipboardPromptRequest { request_id, op, selection, preview, .. } => {
            assert_eq!(request_id, PromptId(42));
            assert_eq!(op, ClipboardOp::Write);
            assert_eq!(selection, ClipboardSelection::Clipboard);
            assert_eq!(preview.as_deref(), Some("hello world"));
        }
        other => panic!("unexpected variant after round-trip: {other:?}"),
    }
}
