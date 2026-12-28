//! Remote protocol version, refusals and controller identity frames.

use super::*;

/// Bumped for `AiState::WaitingForBackground`, since a v10 peer cannot
/// decode session metadata or live AI state that carries it, and again when
/// sharing became two modes: a v12 peer still sends the control claim,
/// request and grant frames and reads a roster holder that no longer exist.
/// And again when Tailscale took the pairing handshake: a v13 peer still
/// dials it with the plaintext preamble no listener answers.
#[test]
fn remote_protocol_advances_for_background_wait_sharing_modes_and_pairing() {
    assert_eq!(REMOTE_PROTOCOL_VERSION, 14);
}

/// The bump must keep the refusal legible: an older dialer meeting this
/// server is told both versions and which side to update, not just
/// "incompatible".
#[test]
fn version_mismatch_refusal_names_both_versions() {
    let dialer_version = REMOTE_PROTOCOL_VERSION - 1;
    let mismatch = RemoteProtocolMismatch::between(dialer_version, REMOTE_PROTOCOL_VERSION)
        .expect("differing versions mismatch");
    assert_eq!(mismatch.client_version, dialer_version);
    assert_eq!(mismatch.server_version, REMOTE_PROTOCOL_VERSION);

    let reply = ServerMessage::LanApprovalResult {
        approved: false,
        refusal: Some(LanRefusal::IncompatibleVersion),
        version_mismatch: Some(mismatch),
    };
    let bytes = rmp_serde::to_vec_named(&reply).expect("serialize mismatch refusal");
    let decoded: ServerMessage =
        rmp_serde::from_slice(&bytes).expect("deserialize mismatch refusal");
    assert!(matches!(
        decoded,
        ServerMessage::LanApprovalResult {
            approved: false,
            refusal: Some(LanRefusal::IncompatibleVersion),
            version_mismatch: Some(decoded_mismatch),
        } if decoded_mismatch.client_version == dialer_version
            && decoded_mismatch.server_version == REMOTE_PROTOCOL_VERSION
    ));

    assert_eq!(
        RemoteProtocolMismatch::between(REMOTE_PROTOCOL_VERSION, REMOTE_PROTOCOL_VERSION),
        None
    );
}

/// A phone reads the refusal as a word and matches it itself
/// (`scribe_remote_core::client`), and phones in use are not updated with
/// the computer. The words a refusal travels under therefore cannot
/// change, and a reason added here has to be taught to the phone, whose
/// own test lists the same five.
#[test]
fn remote_refusals_travel_under_their_fixed_names() {
    #[derive(Deserialize)]
    struct AsThePhoneReadsIt {
        r#type: String,
        approved: bool,
        refusal: Option<String>,
    }
    const NAMES: [(LanRefusal, &str); 5] = [
        (LanRefusal::Declined, "declined"),
        (LanRefusal::NotTrustedNetwork, "not_trusted_network"),
        (LanRefusal::Disabled, "disabled"),
        (LanRefusal::IncompatibleVersion, "incompatible_version"),
        (LanRefusal::Busy, "busy"),
    ];
    for (refusal, name) in NAMES {
        // Exhaustive on purpose: a new reason does not compile until it
        // is named above.
        match refusal {
            LanRefusal::Declined
            | LanRefusal::NotTrustedNetwork
            | LanRefusal::Disabled
            | LanRefusal::IncompatibleVersion
            | LanRefusal::Busy => {}
        }
        let reply = ServerMessage::LanApprovalResult {
            approved: false,
            refusal: Some(refusal),
            version_mismatch: None,
        };
        let bytes = rmp_serde::to_vec_named(&reply).expect("serialize refusal");
        let read: AsThePhoneReadsIt = rmp_serde::from_slice(&bytes).expect("read as a phone");
        assert_eq!(read.r#type, "LanApprovalResult");
        assert!(!read.approved);
        assert_eq!(read.refusal.as_deref(), Some(name));
    }
}

/// A window built before the account name went is still running when
/// its server is upgraded under it, and it gives up its connection on a
/// frame it cannot decode. These are that window's shapes: every frame
/// that named an account must still decode into them.
#[test]
fn frames_that_named_an_account_still_decode_in_an_older_window() {
    #[derive(Deserialize)]
    struct OldParticipant {
        device_name: String,
        login_name: String,
        is_local: bool,
    }
    #[derive(Deserialize)]
    struct OldController {
        device_name: String,
        login_name: String,
    }
    #[derive(Deserialize)]
    #[serde(tag = "type")]
    enum OldMessage {
        WindowTakenOver { device_name: String, login_name: String },
    }

    let roster =
        ParticipantInfo { participant_id: 7, device_name: "laptop".to_owned(), is_local: true };
    let roster_bytes = rmp_serde::to_vec_named(&roster).expect("participant encodes");
    let participant: OldParticipant =
        rmp_serde::from_slice(&roster_bytes).expect("an older window decodes a participant");
    assert_eq!(participant.device_name, "laptop");
    assert_eq!(participant.login_name, "");
    assert!(participant.is_local);
    assert_eq!(
        rmp_serde::from_slice::<ParticipantInfo>(&roster_bytes).expect("round trip"),
        roster
    );

    let controller_bytes =
        rmp_serde::to_vec_named(&ControllerInfo { device_name: "phone".to_owned() })
            .expect("controller encodes");
    let controller: OldController =
        rmp_serde::from_slice(&controller_bytes).expect("an older window decodes a controller");
    assert_eq!((controller.device_name.as_str(), controller.login_name.as_str()), ("phone", ""));

    let taken_bytes = rmp_serde::to_vec_named(&ServerMessage::WindowTakenOver {
        device_name: "desk".to_owned(),
        login_name: LegacyLogin,
    })
    .expect("takeover encodes");
    let OldMessage::WindowTakenOver { device_name, login_name } =
        rmp_serde::from_slice(&taken_bytes).expect("an older window decodes a takeover");
    assert_eq!((device_name.as_str(), login_name.as_str()), ("desk", ""));
}

/// The other way round: an older server still names an account, and a
/// frame with no such field at all (an injected test frame) reads the same.
#[test]
fn a_takeover_is_read_whether_or_not_it_names_an_account() {
    #[derive(Serialize)]
    #[serde(tag = "type")]
    enum Sent {
        WindowTakenOver { device_name: &'static str, login_name: &'static str },
    }
    #[derive(Serialize)]
    #[serde(tag = "type", rename = "WindowTakenOver")]
    struct Bare {
        device_name: &'static str,
    }

    let named = Sent::WindowTakenOver { device_name: "desk", login_name: "alex" };
    let frames = [
        rmp_serde::to_vec_named(&named).expect("named encodes"),
        rmp_serde::to_vec_named(&Bare { device_name: "desk" }).expect("bare encodes"),
    ];
    for frame in frames {
        let decoded: ServerMessage =
            rmp_serde::from_slice(&frame).expect("a named account is ignored");
        assert!(matches!(
            decoded,
            ServerMessage::WindowTakenOver { device_name, .. } if device_name == "desk"
        ));
    }
}
