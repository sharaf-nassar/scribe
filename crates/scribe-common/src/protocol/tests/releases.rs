//! Release-list frames.

use super::*;

fn sample_release() -> Release {
    Release {
        version: "0.4.2".to_string(),
        name: Some("0.4.2 — Releases page".to_string()),
        published_at: "2026-05-09T10:00:00Z".to_string(),
        body_html: "<h2>Highlights</h2>\n<ul><li>x</li></ul>".to_string(),
        prerelease: false,
        html_url: "https://github.com/sharaf-nassar/scribe/releases/tag/v0.4.2".to_string(),
    }
}

fn sample_release_no_name() -> Release {
    Release {
        version: "0.4.1".to_string(),
        name: None,
        published_at: "2026-05-01T10:00:00Z".to_string(),
        body_html: String::new(),
        prerelease: true,
        html_url: "https://github.com/sharaf-nassar/scribe/releases/tag/v0.4.1".to_string(),
    }
}

/// Mirror of [`ReleaseListResultState`] used purely to assert the
/// externally-tagged discriminator a real serde-default-enum produces
/// on the wire.
#[derive(Deserialize)]
enum ReleaseListResultStateTagShadow {
    Fresh(IgnoredAny),
    Stale(IgnoredAny),
    Failed(IgnoredAny),
}

#[test]
fn release_list_result_state_fresh_round_trips_through_msgpack_named() {
    let original = ReleaseListResultState::Fresh { releases: vec![sample_release()] };
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize Fresh");
    let decoded: ReleaseListResultState = rmp_serde::from_slice(&bytes).expect("deserialize Fresh");
    assert_eq!(decoded, original);

    // Wire-name assertion: ReleaseListResultState has no serde attribute
    // so it serializes externally-tagged as `{ "Fresh": { ... } }`.
    // (Same convention as the existing UpdateCheckResultState in this
    // file — see the report from the agent that landed T008.)
    // Decoding through the shadow enum confirms both the tag name and
    // the externally-tagged shape in one step.
    let shadow: ReleaseListResultStateTagShadow =
        rmp_serde::from_slice(&bytes).expect("decode Fresh through shadow enum");
    assert!(matches!(shadow, ReleaseListResultStateTagShadow::Fresh(_)));
}

#[test]
fn release_list_result_state_stale_round_trips_through_msgpack_named() {
    let original = ReleaseListResultState::Stale {
        releases: vec![sample_release(), sample_release_no_name()],
        reason: "GitHub unreachable".to_string(),
    };
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize Stale");
    let decoded: ReleaseListResultState = rmp_serde::from_slice(&bytes).expect("deserialize Stale");
    assert_eq!(decoded, original);

    let shadow: ReleaseListResultStateTagShadow =
        rmp_serde::from_slice(&bytes).expect("decode Stale through shadow enum");
    assert!(matches!(shadow, ReleaseListResultStateTagShadow::Stale(_)));
}

#[test]
fn release_list_result_state_failed_round_trips_through_msgpack_named() {
    let original = ReleaseListResultState::Failed {
        reason: "GitHub rate limit reached, retry after 12 minutes".to_string(),
    };
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize Failed");
    let decoded: ReleaseListResultState =
        rmp_serde::from_slice(&bytes).expect("deserialize Failed");
    assert_eq!(decoded, original);

    let shadow: ReleaseListResultStateTagShadow =
        rmp_serde::from_slice(&bytes).expect("decode Failed through shadow enum");
    assert!(matches!(shadow, ReleaseListResultStateTagShadow::Failed(_)));
}

#[test]
fn client_message_list_releases_round_trips_through_msgpack_named() {
    let original = ClientMessage::ListReleases;
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize ListReleases");

    // Wire-name assertion: ClientMessage uses #[serde(tag = "type")] with
    // no rename_all, so the discriminator is the PascalCase variant name.
    let tagged: InternalTagOnly =
        rmp_serde::from_slice(&bytes).expect("decode ListReleases as tag-only");
    assert_eq!(tagged.tag, "ListReleases");

    // Round-trip back to the actual variant.
    let decoded: ClientMessage = rmp_serde::from_slice(&bytes).expect("deserialize ListReleases");
    assert!(matches!(decoded, ClientMessage::ListReleases));
}

#[test]
fn server_message_release_list_round_trips_through_msgpack_named() {
    let original = ServerMessage::ReleaseList {
        state: ReleaseListResultState::Fresh { releases: vec![sample_release()] },
    };
    let bytes = rmp_serde::to_vec_named(&original).expect("serialize ReleaseList");

    // Wire-name assertion: ServerMessage uses #[serde(tag = "type")] with
    // no rename_all, so the discriminator is the PascalCase variant name.
    let tagged: InternalTagOnly =
        rmp_serde::from_slice(&bytes).expect("decode ReleaseList as tag-only");
    assert_eq!(tagged.tag, "ReleaseList");

    // Round-trip and confirm the inner state survives byte-for-byte.
    let decoded: ServerMessage = rmp_serde::from_slice(&bytes).expect("deserialize ReleaseList");
    match decoded {
        ServerMessage::ReleaseList { state: ReleaseListResultState::Fresh { releases } } => {
            assert_eq!(releases, vec![sample_release()]);
        }
        other => panic!("unexpected variant after round-trip: {other:?}"),
    }
}
