//! What a reconcile pass reports for each way a remote transport can be
//! wanted and not come up. Every case is given what the Tailscale daemon or
//! the network read "found", and a runtime whose identity is already decided,
//! so no test asks tailscaled, the interfaces or the keyring.

use super::*;
use std::net::Ipv4Addr;
use std::time::Duration;

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
/// An address of the documentation range, which no machine has: binding it
/// fails wherever the test runs.
const NOT_OURS: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));

/// One transport's listener state over an inert server, with the two
/// enabled-side passes callable on what they would have found.
struct Rig {
    server: IpcServerState,
    state: RemoteListenerState,
    runtime: RemoteRuntime,
}

impl Rig {
    fn new(transport: Transport, runtime: RemoteRuntime) -> Self {
        let server = transfer_server_state(
            Arc::new(RwLock::new(WorkspaceManager::new(Vec::new()))),
            new_live_session_registry(),
            new_window_shares(),
        );
        Self { server, state: RemoteListenerState::new(transport), runtime }
    }

    async fn tailnet(&mut self, port: u16, lookup: Result<&[IpAddr], &str>) -> Reconcile {
        let control = Arc::clone(&self.server.remote_control);
        let sup = RemoteSupervise { networks: &control.trusted_networks, server: &self.server };
        let lookup = lookup.map(<[IpAddr]>::to_vec).map_err(str::to_owned);
        let target = TailnetTarget { port, lookup };
        control.bind_tailnet(&mut self.state, target, &mut self.runtime, sup).await
    }

    // A child forked by another test can hold the old listener until exec.
    async fn bind_when_free(&mut self, port: u16, addrs: &[IpAddr]) {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut outcome = self.tailnet(port, Ok(addrs)).await;
            while outcome == Reconcile::Retry(RetryCause::Bind) {
                tokio::time::sleep(Duration::from_millis(5)).await;
                outcome = self.tailnet(port, Ok(addrs)).await;
            }
            assert_eq!(outcome, Reconcile::Converged);
        })
        .await
        .expect("the listener never bound the free port");
    }

    async fn lan(&mut self, port: u16, trusted: bool, addrs: &[IpAddr]) -> Reconcile {
        let control = Arc::clone(&self.server.remote_control);
        let sup = RemoteSupervise { networks: &control.trusted_networks, server: &self.server };
        let target = LanTarget { port, trusted, addrs: addrs.to_vec() };
        control.bind_lan(&mut self.state, target, &mut self.runtime, sup).await
    }

    /// Whether the transport is accepting, as the accept path reads it.
    fn accepting(&self) -> bool {
        let control = self.server.remote_control.transport_control(self.state.transport);
        self.state.running.is_some() && control.enabled.load(Ordering::SeqCst)
    }

    /// The first accept task of the listener that is up.
    fn accept_task(&self) -> tokio::task::AbortHandle {
        self.state.running.as_ref().unwrap().accept_tasks.first().unwrap().abort_handle()
    }
}

fn with_identity() -> RemoteRuntime {
    let host = scribe_remote_core::client::generate_credential().unwrap();
    let identity = DeviceIdentity::from_der(host.certificate, host.private_key).unwrap();
    RemoteRuntime { identity: Some(Arc::new(identity)), ..RemoteRuntime::default() }
}

/// The keyring already refused once: nothing here may ask it again.
fn without_identity() -> RemoteRuntime {
    RemoteRuntime { identity_refused: true, ..RemoteRuntime::default() }
}

/// A loopback port nothing is listening on.
fn free_port() -> u16 {
    std::net::TcpListener::bind((LOOPBACK, 0)).unwrap().local_addr().unwrap().port()
}

/// A loopback port something is listening on, for as long as it is kept.
fn held_port() -> (std::net::TcpListener, u16) {
    let holder = std::net::TcpListener::bind((LOOPBACK, 0)).unwrap();
    let port = holder.local_addr().unwrap().port();
    (holder, port)
}

// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_transport_the_config_does_not_want_is_off() {
    let cfg = scribe_config::RemoteConfig::default();
    assert!(!cfg.enabled && !cfg.lan.enabled, "both transports are off by default");
    for transport in [Transport::Tailnet, Transport::Lan] {
        let Rig { server, mut state, mut runtime } = Rig::new(transport, without_identity());
        let control = Arc::clone(&server.remote_control);
        let sup = RemoteSupervise { networks: &control.trusted_networks, server: &server };
        let outcome = match transport {
            Transport::Tailnet => control.apply_tailnet(&mut state, &cfg, &mut runtime, sup).await,
            Transport::Lan => control.apply_lan(&mut state, &cfg.lan, &mut runtime, sup).await,
        };
        assert_eq!(outcome, Reconcile::Off, "{transport:?}");
    }
}

// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_tailscale_listener_that_cannot_start_says_what_it_waits_for() {
    let port = free_port();
    let mut ready = Rig::new(Transport::Tailnet, with_identity());
    assert_eq!(
        ready.tailnet(port, Err("tailscale daemon unreachable")).await,
        Reconcile::Retry(RetryCause::TailnetLookup)
    );
    assert_eq!(ready.tailnet(port, Ok(&[])).await, Reconcile::Retry(RetryCause::NoTailnetAddress));
    assert_eq!(ready.state.waiting_on, Some(RetryCause::NoTailnetAddress));
    assert!(!ready.accepting());

    let mut locked = Rig::new(Transport::Tailnet, without_identity());
    assert_eq!(locked.tailnet(port, Ok(&[LOOPBACK])).await, Reconcile::Retry(RetryCause::Identity));
    assert!(locked.runtime.identity_refused, "the keyring was not asked again");
    assert!(!locked.accepting());
}

/// The port is still held by the server this one replaces: every bind fails,
/// the pass asks to be run again, and the pass after the port is free binds.
// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_listener_binds_once_the_port_is_free_and_is_then_left_alone() {
    let mut rig = Rig::new(Transport::Tailnet, with_identity());
    let (holder, port) = held_port();
    assert_eq!(rig.tailnet(port, Ok(&[LOOPBACK])).await, Reconcile::Retry(RetryCause::Bind));
    assert!(!rig.accepting());

    drop(holder);
    rig.bind_when_free(port, &[LOOPBACK]).await;
    assert!(rig.accepting());
    assert_eq!(rig.state.waiting_on, None);
    let first = rig.accept_task();

    // Converged: another pass keeps the very same accept task.
    assert_eq!(rig.tailnet(port, Ok(&[LOOPBACK])).await, Reconcile::Converged);
    assert_eq!(rig.accept_task().id(), first.id());
    TcpStream::connect((LOOPBACK, port)).await.expect("the listener is still accepting");

    // Failing closed is unchanged: a daemon that stops answering takes it down.
    assert_eq!(
        rig.tailnet(port, Err("timed out")).await,
        Reconcile::Retry(RetryCause::TailnetLookup)
    );
    assert!(!rig.accepting());
}

/// One of two addresses cannot be bound. The listener serves the other, and a
/// timed look must not tear it down to try again; only a reload does.
// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_listener_short_of_one_address_is_rebound_only_by_a_reload() {
    let mut rig = Rig::new(Transport::Tailnet, with_identity());
    let port = free_port();
    let both = [LOOPBACK, NOT_OURS];
    rig.bind_when_free(port, &both).await;
    let running = rig.state.running.as_ref().unwrap();
    assert_eq!((running.addrs.as_slice(), running.wanted.as_slice()), (&both[..1], &both[..]));
    let first = rig.accept_task();

    for _ in 0..3 {
        assert_eq!(rig.tailnet(port, Ok(&both)).await, Reconcile::Converged);
    }
    assert_eq!(rig.accept_task().id(), first.id(), "a timed pass rebound a listener that was up");

    rig.state.forget_failed_binds();
    rig.bind_when_free(port, &both).await;
    assert_ne!(rig.accept_task().id(), first.id(), "a reload binds the whole set again");
}

// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_lan_listener_that_cannot_start_says_what_it_waits_for() {
    let (_holder, port) = held_port();
    let mut locked = Rig::new(Transport::Lan, without_identity());
    assert_eq!(locked.lan(port, false, &[LOOPBACK]).await, Reconcile::Dormant);
    assert_eq!(locked.state.waiting_on, None, "an untrusted network is not a failure");
    assert_eq!(locked.lan(port, true, &[]).await, Reconcile::Retry(RetryCause::NoLanAddress));
    assert_eq!(locked.lan(port, true, &[LOOPBACK]).await, Reconcile::Retry(RetryCause::Identity));
    assert!(locked.runtime.identity_refused, "the keyring was not asked again");

    // Every bind fails: nothing listens, so nothing is advertised or listed.
    let mut ready = Rig::new(Transport::Lan, with_identity());
    assert_eq!(ready.lan(port, true, &[LOOPBACK]).await, Reconcile::Retry(RetryCause::Bind));
    assert!(!ready.accepting());
    assert!(ready.runtime.discovery.is_none());
    assert!(ready.server.remote_control.lan_peers().is_empty());
}

/// The supervisor's own pass, not a copy of it. A timed pass leaves a refused
/// identity refused, so nothing on a timer reaches the keyring, and leaves a
/// listener that came up short as it is. Only a reload, which is someone
/// acting on this machine, clears either.
// @lat: [[test#Test Harness#Remote Listener Retry]]
#[tokio::test]
async fn a_timed_pass_neither_asks_the_keyring_again_nor_forgets_a_failed_bind() {
    let Rig { server, .. } = Rig::new(Transport::Tailnet, without_identity());
    let control = Arc::clone(&server.remote_control);
    let mut supervision = RemoteSupervision::new();
    supervision.runtime = without_identity();
    supervision.tailnet_state.running = Some(RunningRemoteListener {
        port: 1,
        wanted: vec![LOOPBACK, NOT_OURS],
        addrs: vec![LOOPBACK],
        accept_tasks: Vec::new(),
    });

    for _ in 0..3 {
        supervision.pass(&control, &server, Wake::Timer).await;
    }
    assert!(supervision.runtime.identity_refused, "a timed pass let the keyring be asked again");
    let short = supervision.tailnet_state.running.as_ref().expect("the listener was left up");
    assert_eq!(short.wanted.len(), 2, "a timed pass forgot the address that failed to bind");

    supervision.pass(&control, &server, Wake::Reload).await;
    assert!(!supervision.runtime.identity_refused, "a reload may ask the keyring again");
}
