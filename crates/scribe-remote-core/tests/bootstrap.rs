use scribe_remote_core::bootstrap::{Hello, Offer, Preamble};

#[test]
fn session_negotiation_never_silently_becomes_window_negotiation() {
    let session = Hello {
        device_name: "phone".into(),
        desktop_version: 0,
        session_profile: Some(Offer::v1()),
    };
    assert!(session.compatible(11));
    assert!(session.compatible(99));
    let mut wrong = session.clone();
    wrong.desktop_version = 11;
    assert!(!wrong.compatible(11));
    wrong.desktop_version = 0;
    wrong.session_profile = Some(Offer { versions: vec![2] });
    assert!(!wrong.compatible(11));
    wrong.session_profile = None;
    assert!(!wrong.compatible(11));
    wrong.desktop_version = 11;
    assert!(wrong.compatible(11));
    assert!(!wrong.compatible(12));

    let wire = Preamble::RemoteHandshake {
        remote_protocol_version: 0,
        scribe_version: "test".into(),
        device_name: "phone".into(),
        session_profile: Some(Offer::v1()),
    };
    let bytes = rmp_serde::to_vec_named(&wire).unwrap();
    let decoded: Preamble = rmp_serde::from_slice(&bytes).unwrap();
    assert!(matches!(
        decoded,
        Preamble::RemoteHandshake { remote_protocol_version: 0, session_profile: Some(_), .. }
    ));
}
