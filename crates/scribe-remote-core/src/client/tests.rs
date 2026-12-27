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
            Preamble::LanHello { ref device_name, remote_protocol_version: 0, session_profile: Some(_) }
                if device_name == "Pixel 9"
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
                project: false,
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
    let unknown = Observer::lan(address, generate_credential().unwrap(), None, "Pixel 9").await;
    assert!(
        matches!(unknown, Err(ClientError::UnverifiedHost(ref value)) if value == &hex_id(&expected))
    );
    let changed =
        Observer::lan(address, generate_credential().unwrap(), Some([0; 32]), "Pixel 9").await;
    assert!(matches!(changed, Err(ClientError::HostChanged)));
    let mut observer =
        Observer::lan(address, generate_credential().unwrap(), Some(expected), " Pixel 9\n")
            .await
            .unwrap();
    assert!(observer.sessions().await.unwrap().is_empty());
    assert!(observer.sessions().await.is_err());
    assert!(matches!(observer.sessions().await, Err(ClientError::Closed)));
    server.await.unwrap();
}

#[test]
fn a_device_without_a_name_still_announces_one_and_a_long_name_is_cut() {
    assert_eq!(announced("  "), UNNAMED);
    assert_eq!(announced(&"é".repeat(NAME_LIMIT + 1)), "é".repeat(NAME_LIMIT));
}

#[tokio::test]
async fn cancelling_input_discards_the_stream_and_cached_control() {
    let (stream, mut peer) = tokio::io::duplex(1024);
    let mut observer = Observer {
        stream: Some(Box::new(stream)),
        shutdown: None,
        next_request: 1,
        attachment: Some("attachment".into()),
        control_available: true,
        announced: Announced::default(),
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
    let mut input_uncertain = false;
    {
        let input = observer
            .input(InputAction::Text { text: "once".into(), submit: true }, &mut input_uncertain);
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
    assert!(input_uncertain);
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
        shutdown: None,
        next_request: 1,
        attachment: Some("attachment".into()),
        control_available: true,
        announced: Announced::default(),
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
    let mut input_uncertain = false;
    let typed = observer
        .input(InputAction::Text { text: "ls".into(), submit: true }, &mut input_uncertain)
        .await;
    assert_eq!(typed.unwrap(), InputOutcome::Written);
    assert!(!input_uncertain);
    assert!(observer.control().can_type() && !observer.control().yours());
    // Nothing is sent for a claim the host never offered.
    assert!(matches!(observer.claim().await, Err(ClientError::Refused(Refusal::NotReady))));
    // A host cannot both share a session and lease it to this connection.
    let leased = ControlStatus { shared: true, epoch: Some(3), ..ControlStatus::default() };
    assert!(matches!(observer.receive_control(leased), Err(ClientError::Protocol)));
    drop(host.await.unwrap());
}

fn project_observer(stream: tokio::io::DuplexStream) -> Observer {
    Observer {
        stream: Some(Box::new(stream)),
        shutdown: None,
        next_request: 1,
        attachment: None,
        control_available: true,
        announced: Announced { layout: false, project: true },
        next_input: 0,
        control: ControlStatus::default(),
    }
}

// @lat: [[test#Test Harness#Mobile Connection Trust]]
#[tokio::test]
async fn input_rejected_by_outgoing_framing_is_not_uncertain() {
    let (stream, mut peer) = tokio::io::duplex(1024);
    let mut observer = project_observer(stream);
    observer.attachment = Some("attachment".into());
    observer.control.shared = true;
    let action = InputAction::Text { text: "x".repeat(REQUEST_LIMIT as usize), submit: true };
    let mut input_uncertain = false;
    assert!(matches!(
        observer.input(action, &mut input_uncertain).await,
        Err(ClientError::Wire(WireError::Limit))
    ));
    assert!(!input_uncertain);
    assert_eq!(tokio::io::AsyncReadExt::read(&mut peer, &mut [0]).await.unwrap(), 0);
}

/// Read one request and send back `reply`, which is given the request's id.
async fn answer(
    peer: &mut tokio::io::DuplexStream,
    reply: impl FnOnce(u64) -> Response,
) -> Request {
    let received: Request = framing::read(peer, REQUEST_LIMIT).await.unwrap();
    framing::write(peer, &reply(received.id()), RESPONSE_LIMIT).await.unwrap();
    received
}

/// A computer that ends the connection is not refusing the request it was
/// reading: the link is gone, and the caller is told so apart from a refusal
/// on a link that stays up. A queued request must see the same reason.
#[tokio::test]
async fn a_computer_ending_the_connection_is_told_apart_from_a_refusal() {
    let (stream, mut peer) = tokio::io::duplex(1024);
    let mut observer = project_observer(stream);
    let host = tokio::spawn(async move {
        answer(&mut peer, |request_id| Response::Refused {
            request_id,
            reason: Refusal::InvalidRequest,
        })
        .await;
        answer(&mut peer, |_| Response::Shutdown { reason: Refusal::AccessRevoked }).await;
        peer
    });
    let refused = observer.sessions().await;
    assert!(matches!(refused, Err(ClientError::Refused(Refusal::InvalidRequest))), "{refused:?}");
    assert!(observer.stream.is_some(), "a refusal leaves the link up");
    let ended = observer.sessions().await;
    assert!(matches!(ended, Err(ClientError::Shutdown(Refusal::AccessRevoked))), "{ended:?}");
    assert!(observer.stream.is_none());
    for result in [
        observer.sessions().await.map(|_| ()),
        observer.frame(0, true).await.map(|_| ()),
        observer.release().await.map(|_| ()),
        observer.detach().await,
    ] {
        assert!(matches!(result, Err(ClientError::Shutdown(Refusal::AccessRevoked))), "{result:?}");
    }
    drop(host.await.unwrap());
}

/// The computer says why and closes between two requests, so the next request
/// cannot be sent. The reason it left is reported, not the failed write; a
/// computer that left none is a lost link.
#[tokio::test]
async fn a_reason_left_before_the_close_outlives_the_failed_request() {
    for left in [Some(Refusal::AccessRevoked), None] {
        let (stream, mut peer) = tokio::io::duplex(1024);
        let mut observer = project_observer(stream);
        if let Some(reason) = left {
            framing::write(&mut peer, &Response::Shutdown { reason }, RESPONSE_LIMIT)
                .await
                .unwrap();
        }
        drop(peer);
        let ended = observer.sessions().await;
        match left {
            Some(_) => {
                assert!(matches!(ended, Err(ClientError::Shutdown(Refusal::AccessRevoked))));
            }
            None => assert!(matches!(ended, Err(ClientError::Wire(WireError::Io(_))))),
        }
    }
}

fn sample_project(problem: &str) -> crate::project::Project {
    use crate::project::{BoardHead, Project, Totals};
    let totals = Totals { backlog: 0, ready: 2, in_progress: 0, blocked: 0, done: 0 };
    Project {
        ci: Vec::new(),
        board: Some(BoardHead { revision: 4, totals, problem: Some(problem.into()) }),
    }
}

/// A host leaves the content out of a reply only when it is the content the
/// request already named, or, for a board, when there is none.
// @lat: [[test#Test Harness#Mobile Project View]]
#[tokio::test]
async fn a_reply_may_leave_out_only_what_the_request_already_named() {
    use crate::project::Lanes;
    let (stream, mut peer) = tokio::io::duplex(64 * 1024);
    let mut observer = project_observer(stream);
    let host = tokio::spawn(async move {
        let project = |project| {
            move |request_id| Response::Project {
                request_id,
                revision: 7,
                now_epoch_secs: 900,
                project,
            }
        };
        let board = |revision, lanes: Option<Lanes>| {
            move |request_id| Response::Board { request_id, revision, lanes: lanes.map(Box::new) }
        };
        let first = answer(&mut peer, project(Some(sample_project("bd timed out")))).await;
        assert!(
            matches!(first, Request::Project { ref workspace_id, known: None, .. } if workspace_id == "ws")
        );
        let second = answer(&mut peer, project(None)).await;
        assert!(matches!(second, Request::Project { known: Some(7), .. }));
        answer(&mut peer, board(4, Some(Lanes::default()))).await;
        answer(&mut peer, board(4, None)).await;
        // No board at all is revision zero, whatever the request named.
        answer(&mut peer, board(0, None)).await;
        // A board the request did not name, with its lanes left out.
        answer(&mut peer, board(5, None)).await;
        peer
    });
    let first = observer.project("ws".into(), None).await.unwrap();
    assert_eq!((first.revision, first.now_epoch_secs), (7, 900));
    assert!(first.project.is_some());
    let same = observer.project("ws".into(), Some(7)).await.unwrap();
    assert_eq!((same.revision, same.project), (7, None));
    assert!(observer.board("ws".into(), None).await.unwrap().lanes.is_some());
    assert_eq!(observer.board("ws".into(), Some(4)).await.unwrap().lanes, None);
    assert_eq!(observer.board("ws".into(), Some(4)).await.unwrap().revision, 0);
    // A host that breaks the rule is not asked anything further.
    assert!(matches!(observer.board("ws".into(), Some(4)).await, Err(ClientError::Protocol)));
    assert!(matches!(observer.project("ws".into(), None).await, Err(ClientError::Closed)));
    drop(host.await.unwrap());
}

/// What the client makes of one project reply to a request naming `known`.
async fn project_reply(
    known: Option<u64>,
    project: Option<crate::project::Project>,
) -> Result<crate::project::ProjectAnswer, ClientError> {
    let (stream, mut peer) = tokio::io::duplex(64 * 1024);
    let mut observer = project_observer(stream);
    let host = tokio::spawn(async move {
        let reply = move |request_id| Response::Project {
            request_id,
            revision: 9,
            now_epoch_secs: 900,
            project,
        };
        answer(&mut peer, reply).await;
        peer
    });
    let result = observer.project("ws".into(), known).await;
    drop(host.await.unwrap());
    result
}

/// A project is checked before the app is handed it.
// @lat: [[test#Test Harness#Mobile Project View]]
#[tokio::test]
async fn a_project_past_its_bounds_or_left_out_unasked_is_refused() {
    let fine = Some(sample_project("bd timed out"));
    assert!(project_reply(Some(7), fine).await.is_ok());
    let wordy = sample_project(&"x".repeat(crate::project::MAX_TEXT_BYTES + 1));
    assert!(matches!(project_reply(None, Some(wordy)).await, Err(ClientError::Protocol)));
    // Revision nine left out for a phone that holds seven.
    assert!(matches!(project_reply(Some(7), None).await, Err(ClientError::Protocol)));
    assert!(project_reply(Some(9), None).await.is_ok());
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

/// The frame a computer answers a refused device with, field for field
/// (`ServerMessage::LanApprovalResult` in scribe-common), the reason being
/// the word it travels under.
#[derive(Serialize)]
#[serde(tag = "type")]
enum HostReply {
    LanApprovalResult {
        approved: bool,
        refusal: Option<&'static str>,
        version_mismatch: Option<crate::terminal_images::RemoteProtocolMismatch>,
    },
}

async fn refused_with(refusal: Option<&'static str>) -> ClientError {
    let version_mismatch = (refusal == Some("incompatible_version"))
        .then(|| crate::terminal_images::RemoteProtocolMismatch::between(0, 7))
        .flatten();
    let reply = HostReply::LanApprovalResult { approved: false, refusal, version_mismatch };
    let mut frame = Vec::new();
    framing::write(&mut frame, &reply, PREAMBLE_LIMIT).await.unwrap();
    approve(&mut frame.as_slice()).await.unwrap_err()
}

/// These five words are every reason a computer refuses with, as scribe-common
/// pins them (`remote_refusals_travel_under_their_fixed_names`). Each must
/// reach the person as its own answer, never as "an unexpected response",
/// with the version details a computer adds read past.
#[tokio::test]
async fn every_reason_a_computer_refuses_with_is_understood() {
    for reason in ["declined", "not_trusted_network", "disabled", "busy"] {
        let refused = refused_with(Some(reason)).await;
        assert!(
            matches!(&refused, ClientError::Authentication(word) if word == reason),
            "{reason}"
        );
    }
    assert!(matches!(refused_with(Some("incompatible_version")).await, ClientError::Incompatible));
    // A reason this build has never heard of, or none at all, is not guessed at.
    assert!(matches!(refused_with(Some("something_newer")).await, ClientError::Protocol));
    assert!(matches!(refused_with(None).await, ClientError::Protocol));
}
