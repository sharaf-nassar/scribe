use super::*;
use crate::session::ControlRole;
use crate::tls::device_id_from_cert;
use tokio::net::TcpListener;

#[tokio::test]
async fn mutual_tls_verifies_host_before_session_data_and_never_replays_failed_requests() {
    let host = generate_credential().unwrap();
    let expected = device_id_from_cert(&CertificateDer::from(host.certificate.clone())).unwrap();
    let tls = LanTls::new(
        vec![CertificateDer::from(host.certificate)],
        PrivatePkcs8KeyDer::from(host.private_key).into(),
        Arc::new(HostPin(None)),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // Unknown and changed pins must close before sending a LAN preamble.
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let (mut stream, _) = tls.accept(socket).await.unwrap();
            assert!(framing::read::<Preamble, _>(&mut stream, PREAMBLE_LIMIT).await.is_err());
        }
        let (socket, _) = listener.accept().await.unwrap();
        let (mut stream, _) = tls.accept(socket).await.unwrap();
        let hello: Preamble = framing::read(&mut stream, PREAMBLE_LIMIT).await.unwrap();
        assert!(matches!(
            hello,
            Preamble::LanHello { remote_protocol_version: 0, session_profile: Some(_), .. }
        ));
        framing::write(
            &mut stream,
            &BootstrapReply::LanApprovalResult { approved: true, refusal: None },
            PREAMBLE_LIMIT,
        )
        .await
        .unwrap();
        framing::write(
            &mut stream,
            &Response::Welcome {
                version: SESSION_VERSION,
                connection_id: "test".into(),
                control_available: false,
                layout: false,
            },
            PREAMBLE_LIMIT,
        )
        .await
        .unwrap();
        let request: Request = framing::read(&mut stream, REQUEST_LIMIT).await.unwrap();
        assert!(matches!(request, Request::List { request_id: 1 }));
        framing::write(
            &mut stream,
            &Response::Sessions { request_id: 1, sessions: vec![] },
            RESPONSE_LIMIT,
        )
        .await
        .unwrap();
        // Consume a second operation and disconnect without responding.
        let interrupted: Request = framing::read(&mut stream, REQUEST_LIMIT).await.unwrap();
        assert!(matches!(interrupted, Request::List { request_id: 2 }));
    });
    let unknown = Observer::lan(address, generate_credential().unwrap(), None).await;
    assert!(
        matches!(unknown, Err(ClientError::UnverifiedHost(ref value)) if value == &hex_id(&expected))
    );
    let changed = Observer::lan(address, generate_credential().unwrap(), Some([0; 32])).await;
    assert!(matches!(changed, Err(ClientError::HostChanged)));
    let mut observer =
        Observer::lan(address, generate_credential().unwrap(), Some(expected)).await.unwrap();
    assert!(observer.sessions().await.unwrap().is_empty());
    assert!(observer.sessions().await.is_err());
    assert!(matches!(observer.sessions().await, Err(ClientError::Closed)));
    server.await.unwrap();
}

#[tokio::test]
async fn cancelling_input_discards_the_stream_and_cached_control() {
    let (stream, mut peer) = tokio::io::duplex(1024);
    let mut observer = Observer {
        stream: Some(Box::new(stream)),
        next_request: 1,
        attachment: Some("attachment".into()),
        control_available: true,
        layout_available: false,
        next_input: 0,
        control: ControlStatus {
            holder: Some("phone".into()),
            epoch: Some(1),
            role: ControlRole::Holder,
            can_claim: true,
            refusal: None,
            shared: false,
        },
    };
    {
        let input = observer.input(InputAction::Text { text: "once".into(), submit: true });
        tokio::pin!(input);
        tokio::select! {
            biased;
            _ = &mut input => panic!("input completed without a reply"),
            received = framing::read::<Request, _>(&mut peer, REQUEST_LIMIT) => {
                assert!(matches!(received.unwrap(), Request::Input { sequence: 1, .. }));
            },
        }
        // Drop the pending RPC after the peer received it, before any receipt.
    }
    assert!(observer.stream.is_none());
    assert!(!observer.control().yours());
    assert!(matches!(observer.sessions().await, Err(ClientError::Closed)));
    assert_eq!(tokio::io::AsyncReadExt::read(&mut peer, &mut [0]).await.unwrap(), 0);
}

// @lat: [[test#Test Harness#Mobile Shared Input]]
#[tokio::test]
async fn a_shared_session_types_with_epoch_zero_and_offers_no_claim() {
    let (stream, mut peer) = tokio::io::duplex(1024);
    let mut observer = Observer {
        stream: Some(Box::new(stream)),
        next_request: 1,
        attachment: Some("attachment".into()),
        control_available: true,
        layout_available: false,
        next_input: 0,
        control: ControlStatus { shared: true, ..ControlStatus::default() },
    };
    let host = tokio::spawn(async move {
        let received: Request = framing::read(&mut peer, REQUEST_LIMIT).await.unwrap();
        let Request::Input { request_id, epoch: 0, sequence: 1, .. } = received else {
            panic!("expected leaseless input, got {received:?}");
        };
        let reply = Response::Input { request_id, sequence: 1, outcome: InputOutcome::Written };
        framing::write(&mut peer, &reply, RESPONSE_LIMIT).await.unwrap();
        peer
    });
    let typed = observer.input(InputAction::Text { text: "ls".into(), submit: true }).await;
    assert_eq!(typed.unwrap(), InputOutcome::Written);
    assert!(observer.control().can_type() && !observer.control().yours());
    // Nothing is sent for a claim the host never offered.
    assert!(matches!(observer.claim().await, Err(ClientError::Refused(Refusal::NotReady))));
    // A host cannot both share a session and lease it to this connection.
    let leased = ControlStatus { shared: true, epoch: Some(3), ..ControlStatus::default() };
    assert!(matches!(observer.receive_control(leased), Err(ClientError::Protocol)));
    drop(host.await.unwrap());
}

#[test]
fn tailnet_addresses_do_not_include_plain_lan_or_public_hosts() {
    for ip in ["100.64.0.1", "100.127.255.254", "fd7a:115c:a1e0::1"] {
        assert!(is_tailnet_address(ip.parse().unwrap()));
    }
    for ip in ["127.0.0.1", "192.168.1.1", "100.128.0.1", "8.8.8.8", "::1"] {
        assert!(!is_tailnet_address(ip.parse().unwrap()));
    }
}

/// The phone shows this text as it stands, so a refusal must say what is
/// wrong in words, never the one-word reason the computer sends.
#[test]
fn a_refusal_reaches_the_phone_as_a_sentence() {
    for reason in ["disabled", "busy", "declined", "not_trusted_network"] {
        let shown = auth_error(Some(reason.to_owned())).to_string();
        assert!(shown.contains("that computer") || shown.contains("That computer"), "{shown}");
        assert!(!shown.contains(reason), "{shown}");
    }
    let shown = auth_error(Some("declined".to_owned())).to_string();
    assert!(shown.contains("not approved"), "{shown}");
}
