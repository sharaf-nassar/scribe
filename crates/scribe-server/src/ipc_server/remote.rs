//! The remote transports: the Tailscale and local-network listeners, their
//! per-connection approval gate, and the supervisor that keeps each one
//! matching the configuration and the network the machine is on.
//!
//! An accepted and approved connection is handed to the parent's
//! `serve_connection`, the same dispatch a local client is served by.

use scribe_remote_core::bootstrap::{Hello as RemoteHello, PREAMBLE_LIMIT, Preamble};
use scribe_remote_core::session::Refusal as ShutdownReason;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use tokio::net::{TcpListener, TcpStream};
use tracing::{debug, error, info, warn};

use scribe_common::config as scribe_config;
use scribe_common::framing::write_message;
use scribe_common::ids::SessionId;
use scribe_common::protocol::{
    LanPeerInfo, LanRefusal, REMOTE_PROTOCOL_VERSION, ServerMessage, TrustedDeviceInfo,
    TrustedNetworkInfo,
};

use super::output::{ClientSink, SharedWriter, shutdown_output_queue, spawn_output_queue};
use super::remote_reconcile::{Reconcile, RetryCause, Schedule, Wake};
use crate::lan::discovery::{AdvertiseConfig, LanDiscovery, LanPeerHandle, local_hostname};
use crate::lan::identity::DeviceIdentity;
use crate::lan::network::{self, SharedTrustedNetworks, TrustedNetworksStore};
use crate::lan::tls::{DevicePins, LanTls, PeerIdentity, PinDecision};
use crate::lan::trust::{
    APPROVAL_TIMEOUT, ApprovalOutcome, ApprovalRequest, DeviceId, PendingApprovals,
    SharedTrustedDevices, TrustedDevicesStore, decode_device_id_hex,
};

use super::{
    IpcServerState, LAN_CONNECTION_CAP, LAN_PENDING_HANDSHAKE_CAP, REMOTE_CONNECTION_CAP,
    REMOTE_HANDSHAKE_TIMEOUT, REMOTE_PENDING_HANDSHAKE_CAP, local_window_writers,
    pause_after_accept_error, reconcile_shares_for_mode_change, send_message, serve_connection,
};

/// Idle time before the OS starts sending TCP keepalive probes on an accepted
/// remote connection, and the interval between probes. With the OS-default probe
/// count this drops a vanished (FIN/RST-less) peer — and frees its authorized
/// slot — in a few minutes instead of waiting out [`REMOTE_IDLE_READ_TIMEOUT`],
/// with no false positives on a live-but-idle viewer (a live TCP stack ACKs the
/// probes even when the app sends nothing).
const REMOTE_KEEPALIVE_IDLE: std::time::Duration = std::time::Duration::from_mins(1);
const REMOTE_KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);

/// tracing target for the feature-013 remote audit log lines
/// (contracts/settings-and-config.md Audit log surface).
pub(super) const REMOTE_AUDIT_TARGET: &str = "scribe_server::remote_audit";

/// Why the LAN transport is being taken dormant, for the `lan: dormant …` audit
/// line (contracts/settings-and-config.md Audit log surface). Only the two
/// user-meaningful transitions are audited; the fail-closed operational cases
/// (enabled + trusted but no bindable physical-LAN address, or an unavailable
/// keyring/identity) are logged at warn level by
/// [`apply_lan`](RemoteControl::apply_lan) and pass `None`, emitting no line.
#[derive(Clone, Copy)]
enum LanDormantReason {
    /// `remote.lan.enabled` is off.
    Disabled,
    /// LAN access is on but the current network is not trusted (FR-018).
    NetworkUntrusted,
}

/// How an accepted remote connection is named in the audit log: the transport
/// it arrived on, which is the line's prefix, and the short id of the approved
/// device behind it. Both transports log the same fields, because both admit a
/// device the same way.
pub(super) struct RemoteAudit {
    pub(super) transport: Transport,
    pub(super) device_id_short: String,
}

// Both profiles stop on sever; only the session profile reports why.
pub(super) type SeverSender = tokio::sync::oneshot::Sender<ShutdownReason>;
pub(super) type SeverReceiver = tokio::sync::oneshot::Receiver<ShutdownReason>;

/// The identity of an accepted remote connection, carried into the shared
/// dispatch so the accepted/disconnect audit lines can name the peer.
/// `node_name` is the label the device advertises, shown to the user and never
/// a trust key.
pub(super) struct RemoteContext {
    pub(super) node_name: String,
    /// The pinned id of the approved device this connection authenticated as.
    pub(super) device_id: DeviceId,
    pub(super) audit: RemoteAudit,
    /// Feature 013 (T023): fires when remote access is disabled. The shared read
    /// paths `select!` on it so a disable drops this connection out of its loop
    /// and through the normal detach cleanup (owning sessions untouched) before
    /// the socket closes.
    pub(super) sever: SeverReceiver,
}

/// The display identity of an accepted remote connection, retained after the
/// sever signal is split off [`RemoteContext`] so the accepted/disconnect audit
/// lines can still name the peer.
pub(super) struct RemoteIdentity {
    pub(super) node_name: String,
    pub(super) audit: RemoteAudit,
}

/// Which remote transport a listener/connection belongs to (feature 014,
/// analysis C4/S1). The two are routes to one protocol: every remote device,
/// however it arrives, runs mutual TLS and the device-approval gate. What they
/// keep apart is where they listen and what is theirs to switch off. Each owns
/// an independent [`TransportControl`] — its own `enabled` flag, admission
/// caps, and sever registry — so disabling or going dormant on one severs only
/// that transport's connections and load on one can never starve the other.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Transport {
    /// The machine's Tailscale addresses, while `remote.enabled`.
    Tailnet,
    /// The physical local network, while `remote.lan.enabled` and the network
    /// is trusted.
    Lan,
}

impl Transport {
    /// The prefix of this transport's audit lines.
    pub(super) fn audit(self) -> &'static str {
        match self {
            Self::Tailnet => "remote",
            Self::Lan => "lan",
        }
    }
}

/// One live accepted connection's sever handle, plus the approved device that
/// owns it, so a per-device revoke can target just its connections without
/// touching any other (feature 014, FR-010).
struct SeverHandle {
    /// Fires this connection out of its message loop and through the normal
    /// detach cleanup (owning sessions untouched, FR-016/FR-010).
    sever: SeverSender,
    /// The pinned `device_id = SHA-256(SPKI)` this connection authenticated as.
    /// Drives the `device_id -> connection-id` index.
    device_id: DeviceId,
}

/// A single transport's registry of live accepted connections (feature 013 T023,
/// generalized per-transport in feature 014). Every connection registers its
/// sever channel under a process-unique id; firing a sever drops that connection
/// out of its loop through the normal detach path. A secondary
/// `device_id -> {connection ids}` index is maintained so a per-device revoke
/// can later sever only that device's connections (FR-010). Both maps are
/// mutated together under the enclosing `Mutex`, so
/// they cannot drift. A per-device revoke queries this index by `device_id` via
/// [`drain_device`](SeverRegistry::drain_device) (feature 014 T027).
#[derive(Default)]
struct SeverRegistry {
    /// connection id → its sever handle.
    by_conn: HashMap<u64, SeverHandle>,
    /// device id → the connection ids it currently owns.
    by_device: HashMap<DeviceId, HashSet<u64>>,
}

impl SeverRegistry {
    /// Register a connection's sever channel under `id`, indexed by the device
    /// it authenticated as.
    fn insert(&mut self, id: u64, sever: SeverSender, device_id: DeviceId) {
        self.by_device.entry(device_id).or_default().insert(id);
        self.by_conn.insert(id, SeverHandle { sever, device_id });
    }

    /// Drop a connection's registration once its task ends, keeping the device
    /// index consistent. A no-op if a sever already drained it.
    fn remove(&mut self, id: u64) {
        let Some(handle) = self.by_conn.remove(&id) else {
            return;
        };
        let Some(ids) = self.by_device.get_mut(&handle.device_id) else {
            return;
        };
        ids.remove(&id);
        if ids.is_empty() {
            self.by_device.remove(&handle.device_id);
        }
    }

    /// Take every connection's sever channel, clearing both maps.
    fn drain_all(&mut self) -> Vec<SeverSender> {
        self.by_device.clear();
        std::mem::take(&mut self.by_conn).into_values().map(|handle| handle.sever).collect()
    }

    /// Take the sever channels for every live connection owned by `device_id`,
    /// removing them from BOTH maps so the registry stays consistent. This is the
    /// per-device revoke consumer of the `device_id -> {connection ids}` index
    /// (feature 014 T027): a revoked device's own connections are severed while
    /// every other connection — and the owning sessions — are untouched (FR-010).
    /// Empty when the device owns no live connection (already gone, or it never
    /// held one).
    fn drain_device(&mut self, device_id: &DeviceId) -> Vec<SeverSender> {
        let Some(ids) = self.by_device.remove(device_id) else {
            return Vec::new();
        };
        ids.into_iter()
            .filter_map(|id| self.by_conn.remove(&id))
            .map(|handle| handle.sever)
            .collect()
    }
}

/// The per-transport admission + sever state hosted inside [`RemoteControl`]
/// (feature 014, analysis C4/S1). Each transport (tailnet, LAN) owns an
/// independent instance so its listener can be enabled/disabled and its
/// connections severed without disturbing the other, and neither transport's
/// caps can starve the other's admission. The listener lifecycle (bind + accept
/// tasks) is owned by the [`remote_supervisor`] task; this struct only carries
/// the cross-task state the accept and dispatch paths read.
pub(super) struct TransportControl {
    /// Live "this transport is accepting" flag. Read by the accept path to answer
    /// `Disabled` when a connection races a live disable; written by the
    /// supervisor. `true` only while at least one listener is bound.
    pub(super) enabled: AtomicBool,
    /// This transport's connection cap, held for the life of each accepted
    /// connection (tailnet: [`REMOTE_CONNECTION_CAP`]; LAN: [`LAN_CONNECTION_CAP`]).
    pub(super) conn_limit: Arc<tokio::sync::Semaphore>,
    /// This transport's pending (pre-authorization) handshake cap, acquired the
    /// instant a stream is accepted — before the handler is spawned — so a flood
    /// of half-open dialers cannot spawn unbounded handshake tasks (tailnet:
    /// [`REMOTE_PENDING_HANDSHAKE_CAP`]; LAN: [`LAN_PENDING_HANDSHAKE_CAP`]).
    handshake_limit: Arc<tokio::sync::Semaphore>,
    /// This transport's live-connection sever registry (with the LAN device
    /// index). Populated only past the handshake; the rebind path leaves it alone.
    connections: tokio::sync::Mutex<SeverRegistry>,
}

impl TransportControl {
    /// Create a stopped transport with its own connection and pending-handshake
    /// caps and an empty sever registry.
    fn new(conn_cap: usize, handshake_cap: usize) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            conn_limit: Arc::new(tokio::sync::Semaphore::new(conn_cap)),
            handshake_limit: Arc::new(tokio::sync::Semaphore::new(handshake_cap)),
            connections: tokio::sync::Mutex::new(SeverRegistry::default()),
        }
    }
}

/// Shared control handle for the remote-control listeners. Lives in
/// [`IpcServerState`]. The listener lifecycle itself is owned by a single
/// [`remote_supervisor`] task (started once at server startup); this handle only
/// carries the cross-task state the accept and dispatch paths need:
/// [`request_reload`](Self::request_reload) pokes the supervisor, and each
/// transport's [`TransportControl`] answers the disable-race refusal and holds
/// its admission caps + sever registry. Keeping the apply loop off the dispatch
/// call graph is deliberate — it keeps a wedged tailscaled from stalling client
/// message loops and avoids an async auto-trait inference cycle (dispatch →
/// apply → accept → dispatch).
///
/// Feature 014 (analysis C4/S1) split the former single-transport state into
/// per-transport [`tailnet`](Self::tailnet) and [`lan`](Self::lan) instances so
/// disabling or going dormant on one transport severs only its own connections,
/// plus a `device_id -> connection-id` index (inside each transport's
/// [`SeverRegistry`]) so a per-device revoke and a per-transport disable target
/// only the right connections (FR-010/FR-012).
pub struct RemoteControl {
    /// Poked (synchronously, no await) whenever the config changes so the
    /// supervisor re-reads and re-applies the `[remote]` / `[remote.lan]` tables.
    pub(super) reload: tokio::sync::Notify,
    /// Feature 015 (D6): the owning machine's live sharing settings, refreshed
    /// from `RemoteConfig` by the supervisor on every reload and read by the claim
    /// path so a new `WindowShare` is created in the current mode. Behind a std
    /// mutex; every critical section is a trivial copy off the `.await` path. Only
    /// the US1 fields are tracked here; request-and-grant acquisition arrives with
    /// US2.
    pub(super) sharing: std::sync::Mutex<SharingSnapshot>,
    /// Every connected session-profile device (a phone or tablet) by connection
    /// id: its name and the session it has open. Desktop windows are told this
    /// list so the owning machine always shows who is connected.
    devices: std::sync::Mutex<HashMap<u64, ConnectedDevice>>,
    /// Held from reading the session controls to queueing them, so that no
    /// desktop is sent an older inventory after a newer one. Taken before any
    /// registry guard and never while holding one.
    pub(super) inventory_order: tokio::sync::Mutex<()>,
    /// Monotonic allocator for sever-registry connection ids, shared across
    /// transports so every live connection has a process-unique id.
    next_conn_id: AtomicU64,
    /// The tailnet transport (caps [`REMOTE_CONNECTION_CAP`] /
    /// [`REMOTE_PENDING_HANDSHAKE_CAP`]).
    tailnet: TransportControl,
    /// The LAN transport (its OWN caps [`LAN_CONNECTION_CAP`] /
    /// [`LAN_PENDING_HANDSHAKE_CAP`], sever registry, and device index),
    /// independent of tailnet.
    lan: TransportControl,
    /// Feature 014 LAN concurrent-pending-approval registry (a separate cap +
    /// per-hold timeout, analysis S1): correlates a pushed `LanApprovalRequest`
    /// with the owning client's `LanApprovalDecision` and bounds how many/long
    /// unapproved dialers may hold. Shared between the LAN accept path (which
    /// begins + awaits holds) and the local-socket decision handler (which
    /// resolves them, [`dispatch_message`]).
    pub(super) pending_approvals: Arc<PendingApprovals>,
    /// Feature 014 trusted-device pin store: the strict `device_id` pin check the
    /// TLS pinning verifier consults and the accept path writes on approval, plus
    /// the revoke/list surface (T027/T013). Shared behind a `std::sync::Mutex`;
    /// every critical section is short and off the `.await` path.
    pub(super) trusted_devices: SharedTrustedDevices,
    /// Feature 014 T021 trusted-networks activation store: the add/remove/list
    /// surface behind the local-only `AddCurrentNetworkTrusted` /
    /// `RemoveTrustedNetwork` / `ListTrustedNetworks` handlers, AND the very same
    /// store the supervisor's [`apply_lan`](Self::apply_lan) activation gate
    /// reads — held here so a live add/remove and the
    /// gate observe ONE store, and removing the current network can poke a reload
    /// that takes the LAN transport dormant (FR-018). Shared behind a
    /// `std::sync::Mutex`; the `netdev` read + store I/O runs on the blocking pool.
    pub(super) trusted_networks: SharedTrustedNetworks,
    /// Feature 014 T013: the live LAN peer view published by the supervisor's
    /// `mDNS` browse while the LAN transport is active, read by the local-only
    /// `ListLanPeers` dispatch handler. `None` while the LAN transport is dormant
    /// or off, so the handler returns an empty list (fail-closed, mirroring the
    /// tailnet `ListRemotePeers`). Published by [`apply_lan`](Self::apply_lan) on
    /// activation and cleared by [`deactivate_lan`](Self::deactivate_lan); read
    /// behind a short `std::sync::Mutex` critical section off the `.await` path.
    lan_peer_handle: std::sync::Mutex<Option<LanPeerHandle>>,
}

/// One session-profile connection: the device's name and the session it has
/// open, if any.
#[derive(Clone)]
pub(super) struct ConnectedDevice {
    pub(super) name: String,
    pub(super) session: Option<SessionId>,
}

/// The currently-bound remote listener, owned by the [`remote_supervisor`] task.
pub(super) struct RemoteListenerState {
    pub(super) transport: Transport,
    pub(super) running: Option<RunningRemoteListener>,
    /// Why the last pass left this transport wanted and down. The supervisor
    /// looks again on a timer, so the reason is logged as a warning once and
    /// at debug level for as long as it stays the same.
    pub(super) waiting_on: Option<RetryCause>,
}

impl RemoteListenerState {
    pub(super) const fn new(transport: Transport) -> Self {
        Self { transport, running: None, waiting_on: None }
    }

    /// Whether the listener already serves `port` on exactly `addrs`. Judged
    /// by the addresses it was asked to bind, not by the ones that bound: a
    /// listener missing one address must not be torn down and rebound on
    /// every look at the network.
    fn serves(&self, port: u16, addrs: &[IpAddr]) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.port == port && addr_set_matches(&running.wanted, addrs))
    }

    /// Stop counting addresses that failed to bind as asked for, so the next
    /// pass binds the whole set again. Done on a reload, which has always
    /// retried a listener that came up short.
    pub(super) fn forget_failed_binds(&mut self) {
        if let Some(running) = &mut self.running {
            running.wanted.clone_from(&running.addrs);
        }
    }

    /// This pass left the transport wanted and down because of `cause`.
    fn retry(&mut self, cause: RetryCause, detail: &dyn std::fmt::Display) -> Reconcile {
        let transport = self.transport;
        if self.waiting_on.replace(cause) == Some(cause) {
            debug!(?transport, ?cause, "remote access still down: {detail}");
        } else if cause.waits_for_reload() {
            warn!(
                ?transport,
                ?cause,
                "remote access enabled but not started: {detail}; trying again at the next \
                 config change"
            );
        } else {
            warn!(?transport, ?cause, "remote access enabled but not started: {detail}; retrying");
        }
        Reconcile::Retry(cause)
    }

    /// This pass left the transport where the config wants it.
    fn settled(&mut self, outcome: Reconcile) -> Reconcile {
        if self.waiting_on.take().is_some() && outcome == Reconcile::Converged {
            info!(transport = ?self.transport, "remote access started after retrying");
        }
        outcome
    }
}

/// Feature 015 (D6): the owning machine's sharing settings the claim path reads to
/// build a new `WindowShare` in the current mode. Snapshotted from `RemoteConfig`
/// by the supervisor; defaults keep legacy `SingleController` behavior.
#[derive(Clone, Copy)]
pub(super) struct SharingSnapshot {
    pub(super) mode: scribe_config::SharingMode,
    pub(super) control_acquisition: scribe_config::ControlAcquisition,
    pub(super) participant_limit: Option<u32>,
}

impl Default for SharingSnapshot {
    fn default() -> Self {
        Self {
            mode: scribe_config::SharingMode::SingleController,
            control_acquisition: scribe_config::ControlAcquisition::FreeClaim,
            participant_limit: None,
        }
    }
}

/// One bound listener generation: the port, the addresses it was asked to
/// bind, the ones actually bound, and one accept task per bound address
/// (aborting them closes the sockets).
pub(super) struct RunningRemoteListener {
    pub(super) port: u16,
    pub(super) wanted: Vec<IpAddr>,
    pub(super) addrs: Vec<IpAddr>,
    pub(super) accept_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl RemoteControl {
    /// Create a fresh, stopped control handle. Pair it with a [`remote_supervisor`]
    /// task to actually drive the listeners. Both transports start disabled with
    /// their own admission caps and empty sever registries.
    pub fn new() -> Arc<Self> {
        Self::with_stores(TrustedDevicesStore::load(), TrustedNetworksStore::load())
    }

    /// A control handle over the given trust stores. [`new`](Self::new) loads
    /// them from the state directory; tests pass stores with no file behind
    /// them.
    fn with_stores(devices: TrustedDevicesStore, networks: TrustedNetworksStore) -> Arc<Self> {
        Arc::new(Self {
            reload: tokio::sync::Notify::new(),
            sharing: std::sync::Mutex::new(SharingSnapshot::default()),
            devices: std::sync::Mutex::new(HashMap::new()),
            inventory_order: tokio::sync::Mutex::new(()),
            next_conn_id: AtomicU64::new(0),
            tailnet: TransportControl::new(REMOTE_CONNECTION_CAP, REMOTE_PENDING_HANDSHAKE_CAP),
            lan: TransportControl::new(LAN_CONNECTION_CAP, LAN_PENDING_HANDSHAKE_CAP),
            pending_approvals: PendingApprovals::new(),
            trusted_devices: Arc::new(std::sync::Mutex::new(devices)),
            trusted_networks: Arc::new(std::sync::Mutex::new(networks)),
            lan_peer_handle: std::sync::Mutex::new(None),
        })
    }

    /// A control handle whose trust stores live in memory. Every test uses
    /// this: [`new`](Self::new) would read the trust files of whoever runs the
    /// tests, and an approval in a test would write to them.
    #[cfg(test)]
    pub(super) fn in_memory() -> Arc<Self> {
        Self::with_stores(TrustedDevicesStore::open(None), TrustedNetworksStore::open(None))
    }

    /// The per-transport control state for `transport`.
    pub(super) fn transport_control(&self, transport: Transport) -> &TransportControl {
        match transport {
            Transport::Tailnet => &self.tailnet,
            Transport::Lan => &self.lan,
        }
    }

    /// Ask the supervisor to re-read the config and re-apply the listener state.
    /// Synchronous (no await) so callers on the per-connection dispatch path stay
    /// entirely off the apply call graph. Coalesced: bursts collapse to a single
    /// re-apply against the latest on-disk config.
    pub(super) fn request_reload(&self) {
        self.reload.notify_one();
    }

    /// Refresh the sharing snapshot from a reloaded `RemoteConfig` (feature 015 D6).
    /// Called by the supervisor on startup and every reload so the claim path sees
    /// the current mode without a restart (FR-017).
    /// Refresh the sharing snapshot from a reloaded `RemoteConfig`, returning the
    /// PREVIOUS snapshot so the supervisor can detect a mode change and reconcile
    /// active shares (feature 015 T032).
    fn update_sharing(&self, cfg: &scribe_config::RemoteConfig) -> SharingSnapshot {
        let snapshot = SharingSnapshot {
            mode: cfg.sharing_mode,
            control_acquisition: cfg.control_acquisition,
            participant_limit: cfg.participant_limit,
        };
        std::mem::replace(
            &mut self.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
            snapshot,
        )
    }

    /// The current sharing snapshot the claim path builds a new share from.
    pub(super) fn sharing_snapshot(&self) -> SharingSnapshot {
        *self.sharing.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether remote devices type alongside this machine instead of taking
    /// control from it.
    pub(super) fn shares_input(&self) -> bool {
        matches!(self.sharing_snapshot().mode, scribe_config::SharingMode::FreeForAll)
    }

    /// Record a session-profile device, or the session it now has open.
    /// Returns whether that changed what is known about it.
    pub(super) fn track_device(
        &self,
        connection: u64,
        name: &str,
        session: Option<SessionId>,
    ) -> bool {
        let device = ConnectedDevice { name: name.to_owned(), session };
        let mut devices = self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        devices.insert(connection, device).is_none_or(|known| known.session != session)
    }

    pub(super) fn forget_device(&self, connection: u64) {
        self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&connection);
    }

    /// Connected session-profile devices, oldest connection first.
    pub(super) fn devices(&self) -> Vec<(u64, ConnectedDevice)> {
        let devices = self.devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut list: Vec<_> = devices.iter().map(|(id, device)| (*id, device.clone())).collect();
        list.sort_by_key(|(id, _)| *id);
        list
    }

    /// Register an accepted connection's sever channel on `transport`, returning
    /// its id — or `None` if that transport was disabled in the race between
    /// authorization and here, telling the caller to close instead of serve. The
    /// disable path fires every registered sever (see
    /// [`sever_all_connections`](Self::sever_all_connections)) so each live
    /// connection drops out of its message loop and runs the normal detach
    /// cleanup. Registered before serving begins so even a pre-Hello connection is
    /// signalable. The connection's pinned `device_id` is indexed so a per-device
    /// revoke can later sever just it (FR-010).
    async fn register_connection(
        &self,
        transport: Transport,
        sever: SeverSender,
        device_id: DeviceId,
    ) -> Option<u64> {
        // Check the transport's `enabled` flag under the same lock its
        // `sever_all_connections` drains under. `disable` clears `enabled` (via
        // `stop`) before it drains, so a connection that raced a live disable
        // between authorization and here is either drained by that disable
        // (registered first) or refused registration (registered after) — it can
        // never linger past a disable.
        let control = self.transport_control(transport);
        let mut conns = control.connections.lock().await;
        if !control.enabled.load(Ordering::SeqCst) {
            return None;
        }
        let id = self.next_conn_id.fetch_add(1, Ordering::Relaxed);
        conns.insert(id, sever, device_id);
        Some(id)
    }

    /// Drop a connection's sever channel on `transport` once its task has ended. A
    /// no-op when the disable path already drained it.
    async fn deregister_connection(&self, transport: Transport, id: u64) {
        self.transport_control(transport).connections.lock().await.remove(id);
    }

    /// Bring the TAILNET listener into line with `cfg`: start it when enabled
    /// (bound strictly to this machine's tailnet addresses, never `0.0.0.0`),
    /// stop it when disabled, or rebind it when the port or address set changed.
    /// Idempotent when already matching. Fails closed — the listener stays down —
    /// on any tailnet `LocalAPI` error and when the device identity cannot be
    /// read, since nothing is served without mutual TLS. Never restarts the
    /// server (research D8). `state` is the supervisor task's own tailnet
    /// listener state (no shared lock). Operates solely on the tailnet transport;
    /// the LAN transport is reconciled independently by
    /// [`apply_lan`](Self::apply_lan). The returned [`Reconcile`] tells the
    /// supervisor whether to look again.
    pub(super) async fn apply_tailnet(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        cfg: &scribe_config::RemoteConfig,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        if !cfg.enabled {
            self.disable(Transport::Tailnet, state, ShutdownReason::Disabled).await;
            return state.settled(Reconcile::Off);
        }
        // Enabled: enumerate this machine's tailnet bind addresses.
        let lookup = crate::tailnet::bind_addresses().await.map_err(|error| error.to_string());
        self.bind_tailnet(state, TailnetTarget { port: cfg.port, lookup }, runtime, sup).await
    }

    /// The enabled half of [`apply_tailnet`](Self::apply_tailnet), given what
    /// the Tailscale daemon answered. Any lookup failure fails closed — there
    /// is no wildcard fallback (FR-002).
    pub(super) async fn bind_tailnet(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        target: TailnetTarget,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        let TailnetTarget { port, lookup } = target;
        let addrs = match lookup {
            Ok(addrs) if addrs.is_empty() => {
                self.stop(Transport::Tailnet, state).await;
                return state
                    .retry(RetryCause::NoTailnetAddress, &"no tailnet addresses are available");
            }
            Ok(addrs) => addrs,
            Err(error) => {
                self.stop(Transport::Tailnet, state).await;
                let detail = format!("tailnet address lookup failed ({error})");
                return state.retry(RetryCause::TailnetLookup, &detail);
            }
        };

        let Some(identity) = runtime.identity().await else {
            self.stop(Transport::Tailnet, state).await;
            return state.retry(RetryCause::Identity, &IDENTITY_UNAVAILABLE);
        };

        // No-op when already bound to the same port + address set.
        if state.serves(port, &addrs) {
            return state.settled(Reconcile::Converged);
        }

        // First start, or a port/address change: tear the old listener down and
        // rebind fresh.
        self.stop(Transport::Tailnet, state).await;
        let accept = self.accept_context(Transport::Tailnet, &identity, sup);
        match self.start(state, RemoteBind { port, addrs }, accept).await {
            Ok(_bound) => state.settled(Reconcile::Converged),
            Err(detail) => state.retry(RetryCause::Bind, &detail),
        }
    }

    /// Reconcile the LAN transport with the `[remote.lan]` config (feature 014
    /// T010). The LAN transport is present ONLY while `remote.lan.enabled` AND the
    /// machine is on a trusted network ([`network::lan_activation_snapshot`],
    /// FR-018); when active it binds one listener per physical-LAN address on
    /// `remote.lan.port` and advertises over mDNS, and when dormant (disabled,
    /// untrusted network, or an unidentifiable/keyring-less state) it tears the
    /// listener down and sends the mDNS goodbye. Started/stopped/rebound live off
    /// this path — driven by BOTH the `ConfigReloaded` reload and the supervisor's
    /// own look at the network every [`network::DEFAULT_NETWORK_POLL_INTERVAL`]
    /// while LAN access is on — never a server restart. Operates solely on the
    /// LAN transport; the tailnet transport is reconciled independently by
    /// [`apply_tailnet`](Self::apply_tailnet).
    pub(super) async fn apply_lan(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        cfg: &scribe_config::LanRemoteConfig,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        // Off (the default): tear any LAN listener + advertising down.
        if !cfg.enabled {
            self.deactivate_lan(state, runtime, Some(LanDormantReason::Disabled)).await;
            return state.settled(Reconcile::Off);
        }

        // Enabled: activate only on a trusted network, bound to that network's
        // physical-LAN address. Trust and the bind addresses come from ONE netdev
        // read so a roam can never leave them disagreeing; the blocking read runs
        // off the async runtime. Fails closed (dormant) when the network is
        // unidentifiable.
        let networks_for_snapshot = Arc::clone(sup.networks);
        let (trusted, addrs) = tokio::task::spawn_blocking(move || {
            networks_for_snapshot
                .lock()
                .ok()
                .map(|store| network::lan_activation_snapshot(&store))
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        self.bind_lan(state, LanTarget { port: cfg.port, trusted, addrs }, runtime, sup).await
    }

    /// The enabled half of [`apply_lan`](Self::apply_lan), given what the one
    /// look at the network found.
    pub(super) async fn bind_lan(
        self: &Arc<Self>,
        state: &mut RemoteListenerState,
        target: LanTarget,
        runtime: &mut RemoteRuntime,
        sup: RemoteSupervise<'_>,
    ) -> Reconcile {
        let LanTarget { port, trusted, addrs } = target;
        if !trusted {
            if state.running.is_some() {
                debug!("LAN access enabled but the current network is not trusted; going dormant");
            }
            self.deactivate_lan(state, runtime, Some(LanDormantReason::NetworkUntrusted)).await;
            return state.settled(Reconcile::Dormant);
        }
        if addrs.is_empty() {
            self.deactivate_lan(state, runtime, None).await;
            let detail = "the trusted network has no physical-LAN address";
            return state.retry(RetryCause::NoLanAddress, &detail);
        }

        // Materialize the device identity lazily on first activation; fail closed
        // (dormant) if the keyring is unavailable — the private key is never written
        // in the clear and a keyring-less host cannot be an owning-side host in v1
        // (analysis I2).
        let Some(identity) = runtime.identity().await else {
            self.deactivate_lan(state, runtime, None).await;
            return state.retry(RetryCause::Identity, &IDENTITY_UNAVAILABLE);
        };

        // No-op when already bound to the same port + physical-LAN address set —
        // advertising is already up (mirrors `apply_tailnet`).
        if state.serves(port, &addrs) {
            return state.settled(Reconcile::Converged);
        }

        // First activation, or a port/address change (a roam or DHCP renew):
        // rebind fresh and re-advertise. Live LAN connections are kept across a
        // rebind — only a full disable severs them — matching the tailnet path.
        let accept = self.accept_context(Transport::Lan, &identity, sup);
        self.stop(Transport::Lan, state).await;
        let bound = match self.start(state, RemoteBind { port, addrs }, accept).await {
            Ok(bound) => bound,
            Err(detail) => {
                // Nothing is listening, so nothing may be advertised: the advert
                // and the peer view of the listener just stopped go with it.
                runtime.stop_advertising();
                self.publish_lan_peers(None);
                return state.retry(RetryCause::Bind, &detail);
            }
        };
        // Advertise the bound physical-LAN address(es) so peers discover this host
        // only while the transport is genuinely active (FR-018), then publish the
        // now-browsing peer view so the local-only `ListLanPeers` handler reads
        // live discovery; a missing handle (mDNS unavailable) leaves it cleared,
        // and the handler then reports no peers.
        runtime.advertise(&bound, port);
        self.publish_lan_peers(runtime.peer_handle());
        state.settled(Reconcile::Converged)
    }

    /// Assemble `transport`'s per-connection accept context from this machine's
    /// materialized device identity plus the shared trust/network state: the
    /// mutual-TLS layer (presenting this device's cert, pinning peers against the
    /// LIVE trusted-device store), the server state threaded into each accepted
    /// connection's dispatch, and the trusted-networks store (for the approval
    /// prompt's network label). Cheap to clone per accepted connection.
    fn accept_context(
        self: &Arc<Self>,
        transport: Transport,
        identity: &DeviceIdentity,
        sup: RemoteSupervise<'_>,
    ) -> RemoteAccept {
        let pins: Arc<dyn DevicePins> =
            Arc::new(TrustedDevicePins(Arc::clone(&self.trusted_devices)));
        RemoteAccept {
            transport,
            server: sup.server.clone(),
            control: Arc::clone(self),
            lan_tls: Arc::new(LanTls::new(identity.cert_chain(), identity.signing_key(), pins)),
            networks: Arc::clone(sup.networks),
        }
    }

    /// Take the LAN transport dormant: tear its listener down and sever its live
    /// connections (via the generalized per-transport [`disable`](Self::disable) —
    /// only LAN connections, never the tailnet transport's), then stop advertising
    /// and send the mDNS goodbye. Idempotent — safe on every reload while the
    /// transport stays off. Emits the bulk `lan: dormant …` audit line
    /// (contracts/settings-and-config.md) once, only on a genuine active→dormant
    /// transition (a live listener was actually torn down) and only for the two
    /// user-meaningful `reason`s; an idempotent no-op reload, or a fail-closed
    /// operational case that passes `None`, stays silent.
    async fn deactivate_lan(
        &self,
        state: &mut RemoteListenerState,
        runtime: &mut RemoteRuntime,
        reason: Option<LanDormantReason>,
    ) {
        let was_active = state.running.is_some();
        // Approval outlives the network: only a disable tells the phone not to redial.
        let shutdown = match reason {
            Some(LanDormantReason::Disabled) => ShutdownReason::Disabled,
            Some(LanDormantReason::NetworkUntrusted) | None => ShutdownReason::NotReady,
        };
        self.disable(Transport::Lan, state, shutdown).await;
        runtime.stop_advertising();
        // Clear the published peer view so a dormant/disabled LAN reports no peers.
        self.publish_lan_peers(None);
        // Bulk transition line (the LAN counterpart to the tailnet `remote: severed
        // …` line `disable` emits): fire only when a live listener was actually torn
        // down, so a repeated dormant reload never spams it.
        if let Some(reason) = reason
            && was_active
        {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "lan: dormant reason={}",
                audit_dormant_reason(reason)
            );
        }
    }

    /// Publish (or, with `None`, clear) the LAN peer view the local-only
    /// `ListLanPeers` handler reads. [`apply_lan`](Self::apply_lan) publishes the
    /// active discovery's [`LanPeerHandle`] once browsing is up, and
    /// [`deactivate_lan`](Self::deactivate_lan) clears it on dormancy so a dormant
    /// LAN reports no peers. Runs only in the single supervisor task; the sync lock
    /// is taken and released without an `.await` held.
    fn publish_lan_peers(&self, handle: Option<LanPeerHandle>) {
        if let Ok(mut slot) = self.lan_peer_handle.lock() {
            *slot = handle;
        }
    }

    /// A snapshot of the LAN peers currently discovered on the trusted network,
    /// for the local-only `ListLanPeers` handler. Empty while the LAN transport is
    /// dormant or off (nothing is being browsed), or on a poisoned lock — the same
    /// fail-closed empty-on-unavailable behavior as the tailnet `ListRemotePeers`.
    /// The critical section is a short clone off the `.await` path.
    pub(super) fn lan_peers(&self) -> Vec<LanPeerInfo> {
        match self.lan_peer_handle.lock() {
            Ok(slot) => slot.as_ref().map_or_else(Vec::new, LanPeerHandle::peers),
            Err(_poisoned) => Vec::new(),
        }
    }

    /// Feature 014 T027: this machine's approved LAN devices for the local-only
    /// `ListTrustedDevices` handler, read from the shared trusted-device pin store
    /// (the same store the accept path's approval gate writes and
    /// [`revoke_trusted_device`](Self::revoke_trusted_device) removes from). A
    /// short in-memory clone off the `.await` path — the store's `list` touches no
    /// disk. A poisoned lock recovers the guard (the record set is still
    /// consistent — every mutation rebuilds the whole document), matching how the
    /// accept path locks this same store.
    pub(super) fn list_trusted_devices(&self) -> Vec<TrustedDeviceInfo> {
        self.trusted_devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner).list()
    }

    /// Feature 014 T021: this machine's trusted networks plus whether its CURRENT
    /// network is one of them, for the local-only `ListTrustedNetworks` handler
    /// (`current_trusted` drives the Settings active/dormant status line, UX-004).
    /// The pure list read and the current-network trust check (a blocking `netdev`
    /// read) run together on the blocking pool under one short store lock — the
    /// same lock-across-`netdev`-in-`spawn_blocking` shape
    /// [`apply_lan`](Self::apply_lan) uses for its activation snapshot. Fails closed
    /// (empty list, untrusted) on a poisoned lock or a join failure.
    pub(super) async fn trusted_networks_snapshot(&self) -> (Vec<TrustedNetworkInfo>, bool) {
        let networks = Arc::clone(&self.trusted_networks);
        tokio::task::spawn_blocking(move || match networks.lock() {
            Ok(store) => (store.list(), store.is_current_network_trusted()),
            Err(_poisoned) => (Vec::new(), false),
        })
        .await
        .unwrap_or_default()
    }

    /// Feature 014 T021: trust the network this machine is currently on, then poke
    /// the supervisor so [`apply_lan`](Self::apply_lan) re-evaluates trust and the
    /// (enabled) LAN transport can go ACTIVE now that a matching trusted network
    /// exists — no config change or server restart. Fingerprinting the current
    /// network is a blocking `netdev` read and the store rewrite fsyncs to disk, so
    /// the work runs on the blocking pool. Fire-and-forget on the wire (no reply
    /// frame): an unidentifiable network, a poisoned lock, or a persist failure is
    /// logged and no reload is poked — the Settings UI's disabled "Add current
    /// network" control already pre-empts the unidentifiable case.
    pub(super) async fn add_current_trusted_network(&self) {
        let networks = Arc::clone(&self.trusted_networks);
        let added = tokio::task::spawn_blocking(move || {
            let mut store = match networks.lock() {
                Ok(store) => store,
                Err(_poisoned) => {
                    warn!("trusted-networks store lock poisoned; not adding the network");
                    return false;
                }
            };
            match store.add_current(None) {
                Ok(_info) => true,
                Err(error) => {
                    warn!(%error, "failed to trust the current network");
                    false
                }
            }
        })
        .await
        .unwrap_or(false);
        if added {
            self.request_reload();
        }
    }

    /// Feature 014 T021: remove a trusted network by its record id, then poke the
    /// supervisor. Removing the CURRENT network must take the LAN surface dormant
    /// promptly (FR-018): the reload makes [`apply_lan`](Self::apply_lan) re-evaluate
    /// trust and, when the machine no longer matches any trusted network, tear the
    /// LAN listener down, send the `mDNS` goodbye, and sever ONLY the LAN transport's
    /// connections (never the tailnet's). Removing a non-current network changes
    /// nothing live and the reload is idempotent. The store rewrite fsyncs to disk,
    /// so it runs on the blocking pool. Fire-and-forget on the wire; a poisoned lock
    /// or persist failure is logged and no reload is poked.
    pub(super) async fn remove_trusted_network(&self, id: String) {
        let networks = Arc::clone(&self.trusted_networks);
        let removed = tokio::task::spawn_blocking(move || {
            let mut store = match networks.lock() {
                Ok(store) => store,
                Err(_poisoned) => {
                    warn!("trusted-networks store lock poisoned; not removing the network");
                    return false;
                }
            };
            match store.remove(&id) {
                Ok(removed) => removed,
                Err(error) => {
                    warn!(%error, "failed to remove the trusted network");
                    false
                }
            }
        })
        .await
        .unwrap_or(false);
        if removed {
            self.request_reload();
        }
    }

    /// Feature 014 T027: revoke a trusted LAN device by its hex `device_id`, then
    /// sever ONLY that device's live LAN connection(s) so it loses control at once
    /// and must re-approve on its next attempt (FR-010, SC-006). Two ordered
    /// steps, both fail-closed:
    ///
    /// 1. Remove the pin from the trusted-device store (a disk fsync, so it runs on
    ///    the blocking pool). Done FIRST so any reconnect that races the sever is
    ///    already treated as an unknown device (re-approval required), never
    ///    silently re-admitted. A connection whose TLS handshake finished while
    ///    the pin still stood is caught at admission instead:
    ///    [`register_admitted`] registers it and then asks the pin set again.
    /// 2. Fire each matched connection's sever oneshot via the T009
    ///    `device_id -> connection-id` index, dropping it out of its message loop
    ///    through the normal detach path — the owning sessions and every OTHER
    ///    device's connections untouched.
    ///
    /// Return the decoded id and whether its pin was removed. Even if the
    /// write fails, sever the connections and let readers invalidate grants.
    /// Fire-and-forget on the wire (Settings re-queries the list afterward).
    pub(super) async fn revoke_trusted_device(
        &self,
        device_id_hex: String,
    ) -> Option<(DeviceId, bool)> {
        let Some(device_id) = decode_device_id_hex(&device_id_hex) else {
            warn!("ignoring RevokeTrustedDevice with a malformed device id");
            return None;
        };

        // Step 1: remove the pin (blocking fsync off the async runtime), capturing
        // the device label first for the audit line. `Some(label)` iff a record was
        // actually removed; `None` on an unknown device or a store failure.
        let devices = Arc::clone(&self.trusted_devices);
        let revoked_label = tokio::task::spawn_blocking(move || {
            let mut store = devices.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let label = store.label_for(&device_id).unwrap_or_default();
            match store.revoke(&device_id) {
                Ok(true) => Some(label),
                Ok(false) => None,
                Err(error) => {
                    warn!(%error, "failed to revoke the trusted device");
                    None
                }
            }
        })
        .await
        .unwrap_or(None);

        // Step 2: sever the device's live LAN connection(s) via the T009 device
        // index so a revoked device drops immediately (SC-006).
        // A failed removal still ends access, but the pin may survive.
        let reason = if revoked_label.is_some() {
            ShutdownReason::AccessRevoked
        } else {
            ShutdownReason::Disabled
        };
        let severed = self.sever_device_connections(&device_id, reason).await;

        if let Some(label) = &revoked_label {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "lan: revoked device={label} id={}",
                short_device_id(&device_id)
            );
        }
        if severed > 0 {
            debug!(count = severed, "severed live LAN connections for a revoked device");
        }
        Some((device_id, revoked_label.is_some()))
    }

    /// Bind one listener per address of `bind` on the transport `accept` is for,
    /// spawn its accept loop, and mark that transport enabled. Each accepted
    /// connection's `tokio-rustls` mutual handshake, device-approval gate, and
    /// hand-off to [`serve_connection`] run in [`remote_accept_loop`] →
    /// [`handle_remote_client`]. Returns the addresses that bound. When none
    /// did the transport stays down with its `enabled` left clear, and the
    /// error says why each bind failed; the caller logs it, once.
    async fn start(
        &self,
        state: &mut RemoteListenerState,
        bind: RemoteBind,
        accept: RemoteAccept,
    ) -> Result<Vec<IpAddr>, String> {
        let RemoteBind { port, addrs } = bind;
        let transport = accept.transport;
        let mut accept_tasks = Vec::new();
        let mut bound_addrs = Vec::new();
        let mut failures = Vec::new();
        for ip in &addrs {
            let sockaddr = SocketAddr::new(*ip, port);
            match TcpListener::bind(sockaddr).await {
                Ok(listener) => {
                    accept_tasks.push(tokio::spawn(remote_accept_loop(listener, accept.clone())));
                    bound_addrs.push(*ip);
                    info!(%sockaddr, ?transport, "remote-control listener bound");
                }
                Err(error) => failures.push(format!("{sockaddr}: {error}")),
            }
        }
        if accept_tasks.is_empty() {
            return Err(format!("every bind failed ({})", failures.join("; ")));
        }
        for failure in failures {
            warn!(?transport, "failed to bind remote-control listener on {failure}");
        }
        // Publish the accepting state only once a listener is actually up, so the
        // disable-race check never reports `enabled` for a down listener.
        self.transport_control(transport).enabled.store(true, Ordering::SeqCst);
        state.running = Some(RunningRemoteListener {
            port,
            wanted: addrs,
            addrs: bound_addrs.clone(),
            accept_tasks,
        });
        Ok(bound_addrs)
    }

    /// Stop accepting on `transport`'s listener: clear that transport's `enabled`
    /// first (so an in-flight handler racing a disable answers `Disabled`), then
    /// abort every accept task in `state`, which drops the listeners and closes
    /// their sockets. Live connections are severed separately by
    /// [`disable`](Self::disable) via
    /// [`sever_all_connections`](Self::sever_all_connections); this tears down
    /// only the accept side (shared with the rebind path, which keeps live
    /// connections). Only the named transport's `enabled` flag and listener state
    /// are touched. Returns once the sockets are closed: a rebind that keeps an
    /// address would otherwise race its own previous listener for the port and
    /// find it in use.
    async fn stop(&self, transport: Transport, state: &mut RemoteListenerState) {
        self.transport_control(transport).enabled.store(false, Ordering::SeqCst);
        if let Some(running) = state.running.take() {
            for task in &running.accept_tasks {
                task.abort();
            }
            for task in running.accept_tasks {
                // Cancelled is the expected end; anything else is not ours to
                // report here. Either way the task and its socket are gone.
                drop(task.await);
            }
            info!(
                port = running.port,
                addrs = running.addrs.len(),
                "remote-control listener stopped"
            );
        }
    }

    /// Disable `transport` (research D8, FR-016): tear its listener down, then
    /// sever every live connection ON THAT TRANSPORT and emit the bulk `severed`
    /// audit line. Idempotent — a redundant disable with nothing live is a silent
    /// no-op, so it is safe on every `ConfigReloaded` while the transport stays
    /// off. Owning-side sessions are never touched: each connection is severed
    /// through its normal detach path (FR-010). Only the named transport's
    /// listener + connections are affected; the other transport is untouched.
    async fn disable(
        &self,
        transport: Transport,
        state: &mut RemoteListenerState,
        reason: ShutdownReason,
    ) {
        // Stop accepting and close the listener sockets first (no new connections),
        // then sever the connections that are already established — only this
        // transport's, via its own sever registry.
        self.stop(transport, state).await;
        let severed = self.sever_all_connections(transport, reason).await;
        // The tailnet transport audits the sever here; the LAN transport's
        // counterpart is the `lan: dormant …` line `deactivate_lan` emits.
        if severed > 0 && transport == Transport::Tailnet {
            info!(
                target: REMOTE_AUDIT_TARGET,
                "remote: severed reason={}",
                audit_refusal(LanRefusal::Disabled)
            );
            debug!(count = severed, "severed live remote connections on disable");
        }
    }

    /// Fire the sever signal for every registered connection on `transport`. Each
    /// signaled connection drops out of its message loop, sends its best-effort
    /// `ServerMessage::RemoteDisconnect`, runs the normal detach cleanup (owning
    /// sessions untouched, FR-016/FR-010), and closes — all on its own task, so a
    /// wedged link cannot stall the others or this disable. Only the named
    /// transport's connections are touched. Returns how many connections were
    /// signaled (used to gate the bulk `severed` audit line).
    pub(super) async fn sever_all_connections(
        &self,
        transport: Transport,
        reason: ShutdownReason,
    ) -> usize {
        // Drain the registry under the lock, then signal with the lock released so
        // nothing is held across the per-connection sends.
        let severs = {
            let mut conns = self.transport_control(transport).connections.lock().await;
            conns.drain_all()
        };
        let count = severs.len();
        for sever in severs {
            // The receiver lives in the connection's serve task until it tears
            // down, so this normally delivers; a receiver already gone (task ending
            // on its own) makes `send` return `Err` — a harmless no-op.
            if sever.send(reason).is_err() {
                debug!("remote sever target already gone");
            }
        }
        count
    }

    /// Fire the sever signal for every live connection owned by `device_id`, on
    /// either transport, returning how many were signaled. The per-device
    /// counterpart to [`sever_all_connections`](Self::sever_all_connections): it
    /// drains only the matched connections from each transport's
    /// `device_id -> connection-id` index (T009) so a revoked device drops out of
    /// its message loop through the normal detach path while every other
    /// connection and the owning sessions stay live (FR-010, SC-006). A device is
    /// approved once for both transports, so a revoke that left its Tailscale
    /// connection up would revoke nothing while the device is away from home.
    /// Each registry is drained under its lock and each sever is sent with the
    /// lock released, mirroring
    /// [`sever_all_connections`](Self::sever_all_connections).
    pub(super) async fn sever_device_connections(
        &self,
        device_id: &DeviceId,
        reason: ShutdownReason,
    ) -> usize {
        let mut severs = Vec::new();
        for transport in [Transport::Tailnet, Transport::Lan] {
            let mut conns = self.transport_control(transport).connections.lock().await;
            severs.append(&mut conns.drain_device(device_id));
        }
        let count = severs.len();
        for sever in severs {
            // Same harmless race as the bulk sever: a receiver whose serve task is
            // already tearing down makes `send` return `Err`.
            if sever.send(reason).is_err() {
                debug!("revoke sever target already gone");
            }
        }
        count
    }
}

/// The remote transports' supervisor-owned runtime, built lazily on first
/// activation and carried across apply cycles (feature 014 T010). It holds the
/// persistent per-install [`DeviceIdentity`] both transports present —
/// materialized only when one actually goes active, since generating/sealing it
/// needs an interactive keyring (analysis I2) — and the LAN transport's active
/// mDNS [`LanDiscovery`] handle, which is torn down (sending an mDNS goodbye)
/// whenever that transport goes dormant. Lives in the [`remote_supervisor`]
/// task, off the shared [`RemoteControl`], so nothing here is touched by the
/// dispatch or accept paths.
#[derive(Default)]
pub(super) struct RemoteRuntime {
    /// The device identity, generated and keyring-sealed on first activation and
    /// then kept for the process. `None` until a transport first goes active.
    /// Held in an `Arc` so each listener's [`LanTls`] can share it cheaply across
    /// every accepted connection's handshake.
    pub(super) identity: Option<Arc<DeviceIdentity>>,
    /// The identity could not be read or made, and nothing has asked for it
    /// again since. While set, [`identity`](Self::identity) answers `None`
    /// without going near the keyring: a locked keyring can prompt on every
    /// read, and a first run seals a new key on every attempt.
    pub(super) identity_refused: bool,
    /// The mDNS advertise + browse handle, present only while the LAN transport
    /// is active. Dropping it sends the mDNS goodbye and shuts the daemon down.
    pub(super) discovery: Option<LanDiscovery>,
}

impl RemoteRuntime {
    /// The device identity, generated and sealed on first use. `None` — with the
    /// reason logged — when the state dir or keyring is unavailable, so the
    /// caller keeps its transport down: nothing is served without mutual TLS.
    /// One failure answers `None` to everyone until
    /// [`ask_for_identity_again`](Self::ask_for_identity_again).
    async fn identity(&mut self) -> Option<Arc<DeviceIdentity>> {
        if self.identity.is_none() && !self.identity_refused {
            match crate::lan::identity::load_or_generate().await {
                Ok(identity) => self.identity = Some(Arc::new(identity)),
                Err(error) => {
                    warn!(%error, "device identity unavailable; keeping remote access down");
                    self.identity_refused = true;
                }
            }
        }
        self.identity.clone()
    }

    /// Let the next [`identity`](Self::identity) call read the keyring again.
    /// Called for a reload only, never for a timed recheck.
    const fn ask_for_identity_again(&mut self) {
        self.identity_refused = false;
    }

    /// Advertise this machine on the LAN over mDNS with the bound physical-LAN
    /// address(es), creating the discovery daemon on first use. Idempotent:
    /// re-advertises with the supplied address set/port, so a live rebind refreshes
    /// the advert. A no-op when the identity is not yet materialized or the mDNS
    /// daemon cannot be created (logged; the listener still runs, discovery is a
    /// convenience layer).
    fn advertise(&mut self, addrs: &[IpAddr], port: u16) {
        let Some(device_id_hex) = self.identity.as_ref().map(|identity| identity.device_id_hex())
        else {
            return;
        };
        if self.discovery.is_none() {
            match LanDiscovery::new(device_id_hex.clone()) {
                Ok(discovery) => self.discovery = Some(discovery),
                Err(error) => {
                    warn!(%error, "LAN mDNS discovery unavailable; not advertising");
                    return;
                }
            }
        }
        let Some(discovery) = self.discovery.as_ref() else {
            return;
        };
        let config = AdvertiseConfig {
            device_id_hex,
            host: local_hostname(),
            addrs: addrs.to_vec(),
            port,
            protocol_version: scribe_common::protocol::REMOTE_PROTOCOL_VERSION,
        };
        if let Err(error) = discovery.start_advertising(&config) {
            warn!(%error, "failed to advertise Scribe on the LAN");
        }
        if let Err(error) = discovery.start_browsing() {
            warn!(%error, "failed to start LAN peer browsing");
        }
    }

    /// Stop advertising and tear the mDNS daemon down when going dormant. Dropping
    /// [`LanDiscovery`] sends the mDNS goodbye, aborts browsing, and shuts the
    /// daemon down (see its `Drop`); the persistent device identity is retained for
    /// the next activation.
    fn stop_advertising(&mut self) {
        self.discovery = None;
    }

    /// A read handle over the live `mDNS` peer table when discovery is active, for
    /// the supervisor to publish into the shared [`RemoteControl`] (feature 014
    /// T013). `None` when discovery has not been created (`mDNS` unavailable, or the
    /// transport is not advertising), so the `ListLanPeers` handler reports no peers.
    fn peer_handle(&self) -> Option<LanPeerHandle> {
        self.discovery.as_ref().map(LanDiscovery::peer_handle)
    }
}

/// Owns the remote-control listener lifecycle off the per-connection dispatch
/// graph. Spawned once at server startup with its own [`RemoteListenerState`]:
/// it applies the current `[remote]` config immediately (a no-op when disabled —
/// the default), then re-applies on every [`RemoteControl::request_reload`]
/// notification (fired by the `ConfigReloaded` path). Applying the server's
/// current config here serializes every start/stop/rebind through one task in
/// notify order, so the server is never restarted and concurrent reloads can
/// never race.
///
/// Between reloads it is level-triggered: [`Schedule`] has it look again at a
/// transport that is wanted and down, with a backoff, and at the LAN transport
/// every [`network::DEFAULT_NETWORK_POLL_INTERVAL`] while LAN access is on, so
/// a roam or a new address is followed without a config edit. A timed look
/// reconciles only the transport that is due and never reads the keyring
/// again after a failure; with both transports off, or the Tailscale one
/// settled, it does nothing until the next reload.
///
/// Both startup paths — a fresh `run_normal_server` and a post-upgrade
/// `run_upgrade_receiver` — funnel through the same `run_server_loop`, so this
/// supervisor also runs after a hot-reload handoff and re-derives BOTH the
/// tailnet and LAN listeners purely from config (feature 013 T032; feature 014
/// T029). A handoff carries no remote/LAN listener or connection state, no
/// device identity, and no trust stores (see [`crate::handoff::HandoffState`]):
/// each transport re-materializes the device identity from the keyring/disk
/// via [`RemoteRuntime::identity`] and reads the trust stores that
/// [`RemoteControl::new`] reloads from disk, so the keypair on disk/keyring need
/// not cross the wire and the reconstituted server keeps the SAME pinned
/// identity. The old server's remote/LAN connections drop when it exits and the
/// client auto-reconnects to the rebound listener (research D6).
pub async fn remote_supervisor(control: Arc<RemoteControl>, server: IpcServerState) {
    let mut supervision = RemoteSupervision::new();
    // The startup pass is a reload: both transports, from scratch.
    let mut wake = Wake::Reload;
    loop {
        supervision.pass(&control, &server, wake).await;
        // Wait for the next config change or the next recheck. `Notify`
        // remembers a poke that arrives mid-apply, so no reload is missed.
        wake = supervision.schedule.next_wake(&control.reload).await;
    }
}

/// Everything the [`remote_supervisor`] task owns between passes.
pub(super) struct RemoteSupervision {
    /// One listener state per transport (feature 014): the tailnet and LAN
    /// listeners are reconciled independently each pass so a change to one
    /// never disturbs the other.
    pub(super) tailnet_state: RemoteListenerState,
    lan_state: RemoteListenerState,
    /// The lazily-built runtime both transports share (device identity + mDNS
    /// handle), owned by this task so the identity is only materialized once a
    /// transport actually goes active.
    pub(super) runtime: RemoteRuntime,
    schedule: Schedule,
}

impl RemoteSupervision {
    pub(super) fn new() -> Self {
        Self {
            tailnet_state: RemoteListenerState::new(Transport::Tailnet),
            lan_state: RemoteListenerState::new(Transport::Lan),
            runtime: RemoteRuntime::default(),
            schedule: Schedule::new(),
        }
    }

    /// One pass of the supervisor, for the reason `wake` gives. The whole
    /// body of the supervisor's loop, so that what a timed pass must never
    /// do (ask the keyring again, rebind a listener that came up short) is
    /// decided in the code the tests run.
    ///
    /// The trusted-networks store backs the LAN activation gate (`apply_lan`)
    /// AND the local-only add/remove/list handlers, so it lives on the shared
    /// `RemoteControl` (loaded from disk in `RemoteControl::new`, re-derived on
    /// a post-handoff start): a live add/remove and the gate observe ONE
    /// store, so removing the current network pokes a reload that goes dormant.
    pub(super) async fn pass(
        &mut self,
        control: &Arc<RemoteControl>,
        server: &IpcServerState,
        wake: Wake,
    ) {
        // The config the server last applied, never a fresh read of the file:
        // `handle_config_reloaded` replaces it before it pokes this task, and a
        // timed look has nothing new to read. Reading the file here used to
        // skip the whole reconcile whenever it did not parse, so a roam onto an
        // untrusted network left the LAN listener up for as long as
        // `config.toml` had a typo in it.
        let cfg = server.config.get();
        // Feature 015 (D6): refresh the sharing snapshot so a Hello handled
        // after this reload builds its `WindowShare` in the current mode.
        let previous = control.update_sharing(&cfg.remote);
        // Feature 015 (T032, FR-017): a live mode change reconciles every
        // ACTIVE share immediately (no restart), over this `ConfigReloaded`
        // path — demote / detach / re-broadcast per the data-model table.
        if previous.mode != cfg.remote.sharing_mode {
            reconcile_shares_for_mode_change(server, control.sharing_snapshot()).await;
            super::mobile_control::sharing_changed(server).await;
        }
        if wake == Wake::Reload {
            // Someone acted on this machine: the one moment the keyring may be
            // asked again, and a listener that came up short is bound afresh.
            self.runtime.ask_for_identity_again();
            self.tailnet_state.forget_failed_binds();
            self.lan_state.forget_failed_binds();
        }
        let sup = RemoteSupervise { networks: &control.trusted_networks, server };
        // LAN first: it reads only this machine's interfaces, so a wedged
        // tailscaled (a 5 s timeout per lookup) never delays taking LAN dormant.
        if self.schedule.is_due(Transport::Lan, wake) {
            let outcome =
                control.apply_lan(&mut self.lan_state, &cfg.remote.lan, &mut self.runtime, sup);
            self.schedule.record(Transport::Lan, wake, outcome.await);
        }
        if self.schedule.is_due(Transport::Tailnet, wake) {
            let outcome =
                control.apply_tailnet(&mut self.tailnet_state, &cfg.remote, &mut self.runtime, sup);
            self.schedule.record(Transport::Tailnet, wake, outcome.await);
        }
    }
}

/// What the retry log says while the device identity is missing; the keyring
/// error itself was logged by [`RemoteRuntime::identity`] when it was asked.
const IDENTITY_UNAVAILABLE: &str = "the device identity is unavailable";

/// What [`RemoteControl::bind_tailnet`] is to bring up: the configured port
/// and what the Tailscale daemon said this machine's addresses are.
pub(super) struct TailnetTarget {
    pub(super) port: u16,
    pub(super) lookup: Result<Vec<IpAddr>, String>,
}

/// What [`RemoteControl::bind_lan`] is to bring up: the configured port and
/// the one look at the network, its trust and its physical-LAN addresses.
pub(super) struct LanTarget {
    pub(super) port: u16,
    pub(super) trusted: bool,
    pub(super) addrs: Vec<IpAddr>,
}

/// Whether two tailnet address lists cover the same set (order-independent).
fn addr_set_matches(a: &[IpAddr], b: &[IpAddr]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let set: HashSet<IpAddr> = a.iter().copied().collect();
    b.iter().all(|ip| set.contains(ip))
}

/// The supervisor-owned cross-cutting dependencies threaded into both
/// reconcile paths beyond the listener state + config: the shared
/// trusted-networks store and the IPC server state. Borrowed as one `Copy`
/// handle so [`RemoteControl::apply_lan`] stays under Clippy's argument
/// threshold (mirrors [`ConnState`]).
#[derive(Clone, Copy)]
pub(super) struct RemoteSupervise<'a> {
    pub(super) networks: &'a SharedTrustedNetworks,
    pub(super) server: &'a IpcServerState,
}

/// One listener generation's bind target — the port plus the addresses to
/// bind. Bundled so [`RemoteControl::start`] stays under Clippy's argument
/// threshold.
struct RemoteBind {
    port: u16,
    addrs: Vec<IpAddr>,
}

/// The per-connection accept context (feature 014 T011): everything the accept
/// loop + handler need to run a mutual-TLS handshake, gate approval, and hand
/// off to [`serve_connection`]. Built once per listener generation by
/// [`RemoteControl::accept_context`] and cloned per accepted connection (all
/// fields are `Arc`/`Clone`, so cloning is cheap). Bundled so the accept loop,
/// handler, and gate stay under Clippy's argument threshold.
#[derive(Clone)]
pub(super) struct RemoteAccept {
    /// The transport the listener is bound for: whose caps and sever registry
    /// the connection is charged to, and what its audit lines and approval
    /// prompt call the network.
    pub(super) transport: Transport,
    /// IPC server state threaded into the shared 013 dispatch and used to raise
    /// the approval prompt on the owning machine's own local clients.
    pub(super) server: IpcServerState,
    /// The remote-control supervisor handle: the admission caps, sever registry
    /// + `device_id` index, and the pending-approval + trusted-device stores.
    pub(super) control: Arc<RemoteControl>,
    /// The mutual-TLS layer presenting this device's cert and pinning peers by
    /// `device_id` against the live trusted-device store.
    pub(super) lan_tls: Arc<LanTls>,
    /// The trusted-networks store, read for the approval prompt's network label
    /// on the LAN transport.
    pub(super) networks: SharedTrustedNetworks,
}

/// Adapts the shared trusted-device store to the TLS layer's [`DevicePins`]
/// pin-check trait so the SPKI-pinning verifier classifies each handshaking peer
/// as known vs. pending against the LIVE store — every approval/revoke visible on
/// the next handshake with no rebind. The check is a single non-blocking store
/// lookup that never spans an `.await`, honoring the trait's synchronous-handshake
/// contract.
struct TrustedDevicePins(SharedTrustedDevices);

impl DevicePins for TrustedDevicePins {
    fn is_pinned(&self, device_id: &DeviceId) -> bool {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_trusted(device_id)
    }
}

/// Accept loop for one bound mutual-TLS listener (feature 014 T011), on either
/// transport. Spawned per address by [`RemoteControl::start`] and aborted on
/// disable/dormancy or a rebind (dropping the listener + closing its socket).
/// Every accepted stream reserves its transport's OWN pending-handshake permit
/// the instant it is accepted — before any TLS work — so a flood of half-open
/// TLS dialers cannot spawn unbounded pre-auth tasks (mirrors
/// `start_ipc_server`); the permit is held for the connection's life.
async fn remote_accept_loop(listener: TcpListener, accept: RemoteAccept) {
    let transport = accept.transport;
    loop {
        match listener.accept().await {
            Ok((stream, peer_addr)) => {
                // Reserve a pending-handshake permit up front (analysis C4/S1);
                // excess dialers are dropped as the stream closes.
                let Ok(handshake_permit) =
                    Arc::clone(&accept.control.transport_control(transport).handshake_limit)
                        .try_acquire_owned()
                else {
                    debug!(
                        %peer_addr,
                        ?transport,
                        "pending-handshake admission cap reached; dropping connection"
                    );
                    continue;
                };
                // Match the local socket's latency profile for keystroke traffic
                // and enable OS keepalive so a vanished peer is eventually torn
                // down at the TCP layer (the app idle-read timeout is the primary
                // reclamation — see `REMOTE_IDLE_READ_TIMEOUT`).
                if let Err(e) = stream.set_nodelay(true) {
                    debug!(%peer_addr, "failed to set TCP_NODELAY on remote connection: {e}");
                }
                enable_tcp_keepalive(&stream, peer_addr);
                let accept = accept.clone();
                tokio::spawn(async move {
                    // `Box::pin` the large handshake future so it lives on the heap
                    // rather than bloating this spawned task's stack frame.
                    Box::pin(handle_remote_client(stream, peer_addr, accept)).await;
                    drop(handshake_permit);
                });
            }
            Err(e) => {
                error!(?transport, "remote accept error: {e}");
                pause_after_accept_error().await;
            }
        }
    }
}

/// Whether the device-approval gate cleared a connection to proceed to the
/// version gate + attach, or refused it (the `LanApprovalResult` refusal has
/// already been written, so the caller just closes).
enum ApprovalGate {
    Proceed,
    Refused,
}

/// Handle one accepted remote connection per contracts/lan-protocol.md, on
/// either transport. Sequence: `tokio-rustls` mutual handshake (SPKI-pinning
/// verifier) → read the `LanHello` preamble → device-approval gate (a pinned
/// device proceeds; an unknown device is held pending the owning user's explicit
/// decision, revealing NO window/session data) → exact protocol-version gate →
/// hand the encrypted stream to the shared [`serve_connection`] dispatch with a
/// bounded output queue and a `Remote(device label)` controller. The connection
/// is registered in its transport's sever registry + `device_id` index so a
/// per-device revoke / per-transport disable can sever just it (FR-010/FR-012).
/// A failed TLS handshake or a malformed preamble closes bare (no channel to
/// answer). The `accepted`/`disconnect` audit lines are emitted by
/// `serve_connection`; refusals are logged here.
///
/// Tailscale once had a handler of its own: plain TCP, and a rule that the
/// peer be on this machine's Tailscale account. A tagged machine has no
/// account, so it admitted nobody. One handler now serves both transports,
/// and who gets in is the same question on each.
pub(super) async fn handle_remote_client(
    stream: TcpStream,
    peer_addr: SocketAddr,
    accept: RemoteAccept,
) {
    let transport = accept.transport;
    let prefix = transport.audit();
    // 1. Mutual-TLS handshake. A failure (reset, unparseable cert, bad handshake
    //    signature) has no secure channel to answer on — close bare, no audit.
    let handshake = tokio::time::timeout(REMOTE_HANDSHAKE_TIMEOUT, accept.lan_tls.accept(stream));
    let (tls_stream, peer) = match handshake.await {
        Ok(Ok(accepted)) => accepted,
        Ok(Err(error)) => {
            debug!(%peer_addr, ?transport, %error, "remote TLS handshake failed; closing");
            return;
        }
        Err(_) => {
            debug!(%peer_addr, ?transport, "remote TLS handshake timed out; closing");
            return;
        }
    };
    let (mut reader, mut write_half) = tokio::io::split(tls_stream);

    // 2. `LanHello` preamble (bounded + timed). A malformed / non-`LanHello` /
    //    timed-out first frame closes bare.
    let Some(hello) = read_preamble(&mut reader).await else {
        return;
    };
    let refusal = Refusal { transport, hello: &hello };

    // 3. Device-approval gate (contract step 4). A pinned device proceeds; an
    //    unknown device is held pending the owning user's decision, revealing NO
    //    data (SEC-001). A refusal is already written by the gate.
    if let ApprovalGate::Refused = approval_gate(&accept, &peer, refusal, &mut write_half).await {
        return;
    }

    // 4. Exact protocol-version gate (contract step 5, research D3).
    if !hello.compatible(REMOTE_PROTOCOL_VERSION) {
        refusal.send(&mut write_half, LanRefusal::IncompatibleVersion).await;
        return;
    }

    // 5. Connection cap — this transport's OWN slot, wholly independent of the
    //    other's (analysis C4/S1). Held for the connection's life.
    let Ok(permit) =
        Arc::clone(&accept.control.transport_control(transport).conn_limit).try_acquire_owned()
    else {
        refusal.send(&mut write_half, LanRefusal::Busy).await;
        return;
    };

    // 6. Register the sever channel under the `device_id` index BEFORE
    //    admitting, re-checking the disable flag and the device's pin so a
    //    connection that raced a live disable or a revoke is refused instead of
    //    admitted (FR-016, FR-010).
    let (sever_tx, sever_rx) = tokio::sync::oneshot::channel();
    let conn_id = match register_admitted(&accept, &peer, sever_tx).await {
        Ok(conn_id) => conn_id,
        Err(reason) => {
            refusal.send(&mut write_half, reason).await;
            drop(permit);
            return;
        }
    };

    // 7. Admit: tell the dialer to proceed to `Hello`, then drive the shared
    //    dispatch over the encrypted stream. The bounded output queue (T029) keeps
    //    a slow link off the fan-out hot path.
    if !send_lan_result(&mut write_half, None, None).await {
        // The dialer vanished before it could be admitted; unwind the slot.
        accept.control.deregister_connection(transport, conn_id).await;
        drop(permit);
        return;
    }
    let device_name = hello.device_name;
    if hello.session_profile.is_some() {
        info!(target: REMOTE_AUDIT_TARGET, device = %device_name, "{prefix}: accepted session observer");
        super::session_access::serve(
            reader,
            write_half,
            &accept.server,
            sever_rx,
            super::session_access::ObserverIdentity {
                connection: crate::session_control::ConnectionId(conn_id),
                label: &device_name,
            },
        )
        .await;
        accept.control.deregister_connection(transport, conn_id).await;
        info!(target: REMOTE_AUDIT_TARGET, device = %device_name, "{prefix}: session observer disconnected");
        return;
    }
    let (sink, drain_task) =
        spawn_output_queue(write_half, Arc::clone(&accept.server.live_sessions));
    let writer: SharedWriter = Arc::new(ClientSink::new(sink.clone()));
    let ctx = RemoteContext {
        node_name: device_name,
        device_id: peer.device_id,
        audit: RemoteAudit { transport, device_id_short: short_device_id(&peer.device_id) },
        sever: sever_rx,
    };
    // `serve_connection`/`finish_served_connection` emit the `accepted …` and
    // `disconnect …` audit lines.
    serve_connection(reader, writer, accept.server.clone(), Some(ctx), None).await;
    // Flush any final frame (e.g. the sever `RemoteDisconnect`), stop the drain
    // task, then release the sever registration + connection slot.
    shutdown_output_queue(&sink, drain_task).await;
    accept.control.deregister_connection(transport, conn_id).await;
    drop(permit);
}

/// Register a connection that passed the approval, version and cap gates in
/// its transport's sever registry, or say what to refuse it with.
///
/// `Disabled`: the transport was turned off in the race between authorization
/// and here (see [`RemoteControl::register_connection`]).
///
/// `Declined`: the device was revoked after its TLS handshake. The handshake's
/// `Known` is a snapshot that may be seconds old (the preamble wait alone runs
/// up to [`REMOTE_HANDSHAKE_TIMEOUT`]), and until this point the connection was
/// in no registry a revoke could sever. So the pin set is asked again now that
/// a revoke can see the connection: a revoke removes the pin and THEN severs
/// what is registered, this registers and THEN checks the pin, so one side
/// always sees the other. A device approved a moment ago (`Pending`) is not
/// re-checked: its pin may have failed to persist, and the owner's decision
/// still stands for this connection.
async fn register_admitted(
    accept: &RemoteAccept,
    peer: &PeerIdentity,
    sever: SeverSender,
) -> Result<u64, LanRefusal> {
    let transport = accept.transport;
    let Some(conn_id) = accept.control.register_connection(transport, sever, peer.device_id).await
    else {
        return Err(LanRefusal::Disabled);
    };
    if peer.decision == PinDecision::Known && !accept.lan_tls.is_pinned(&peer.device_id) {
        accept.control.deregister_connection(transport, conn_id).await;
        return Err(LanRefusal::Declined);
    }
    Ok(conn_id)
}

/// What a refusal is answered and audited with: the transport the dialer came
/// in on and the preamble it sent. Bundled so the gate and the handler refuse
/// through one place and stay under Clippy's argument threshold.
#[derive(Clone, Copy)]
pub(super) struct Refusal<'a> {
    pub(super) transport: Transport,
    pub(super) hello: &'a RemoteHello,
}

impl Refusal<'_> {
    /// Refuse the dialer: write the typed `LanApprovalResult` refusal and emit
    /// the `refused …` audit line (contracts/settings-and-config.md). A desktop
    /// refused for its version is told both versions and which side to update.
    /// The caller closes the connection afterward.
    pub(super) async fn send<W>(self, write_half: &mut W, refusal: LanRefusal)
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let mismatch = (refusal == LanRefusal::IncompatibleVersion
            && self.hello.session_profile.is_none())
        .then(|| {
            scribe_common::terminal_images::RemoteProtocolMismatch::between(
                self.hello.desktop_version,
                REMOTE_PROTOCOL_VERSION,
            )
        })
        .flatten();
        send_lan_result(write_half, Some(refusal), mismatch).await;
        info!(
            target: REMOTE_AUDIT_TARGET,
            "{}: refused device={} reason={}",
            self.transport.audit(),
            self.hello.device_name,
            audit_refusal(refusal)
        );
    }
}

/// The device-approval gate (contract step 4). A pinned device is already
/// trusted and proceeds immediately, whichever transport it was approved on. An
/// unknown device reserves a bounded, timed pending-approval hold, tells the
/// dialer it is waiting (`LanApprovalPending`), raises the prompt on the owning
/// machine's own local client(s) (`LanApprovalRequest`), and holds with NO
/// window/session data until the owning user decides or the hold times out. On
/// approve it persists a `TrustedDevice` and proceeds; on decline/timeout (or a
/// full pending cap) it writes the `LanApprovalResult` refusal and returns
/// [`ApprovalGate::Refused`].
async fn approval_gate<W>(
    accept: &RemoteAccept,
    peer: &PeerIdentity,
    refusal: Refusal<'_>,
    write_half: &mut W,
) -> ApprovalGate
where
    W: tokio::io::AsyncWrite + Unpin,
{
    // A pinned device is already approved — straight to the version gate.
    if peer.decision == PinDecision::Known {
        return ApprovalGate::Proceed;
    }
    let device_name = refusal.hello.device_name.as_str();
    let prefix = accept.transport.audit();

    // Unknown device: reserve a pending-approval hold. A full cap refuses `Busy`
    // so unapproved dialers can neither accumulate holds nor occupy a slot across
    // an unbounded human-decision window (analysis S1).
    let ticket = match accept.control.pending_approvals.begin() {
        Ok(ticket) => ticket,
        Err(_cap_reached) => {
            refusal.send(write_half, LanRefusal::Busy).await;
            return ApprovalGate::Refused;
        }
    };
    let request_id = ticket.request_id();

    // Assemble the approval request from the completed handshake + advertised
    // name. `name_collision` is an informational hint only.
    let (network_label, network_id) = arrival_network(accept).await;
    let name_collision = accept
        .control
        .trusted_devices
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .name_collision(device_name);
    let request = ApprovalRequest {
        device_id: peer.device_id,
        cert_der: peer.cert_der.as_ref().to_vec(),
        device_name: device_name.to_owned(),
        network_label,
        network_id,
        name_collision,
    };

    // Tell the dialer it is waiting (FR-014, US2.5), then raise the prompt on the
    // owning machine's own local client(s) — never over a remote transport.
    if !send_lan_pending(write_half).await {
        // The dialer vanished; the ticket drops here, releasing the hold.
        return ApprovalGate::Refused;
    }
    push_lan_approval_request(&accept.server, request_id, &request).await;

    // Hold with NO data until the owning user decides or the hold times out.
    // Either way the request is over, so every window still showing its prompt
    // is told to drop it: one answer must not leave the others asking.
    let outcome = ticket.wait(APPROVAL_TIMEOUT).await;
    push_lan_approval_dismiss(&accept.server, request_id).await;
    match outcome {
        ApprovalOutcome::Approved => {
            persist_trusted_device(&accept.control, &request).await;
            // Decision-axis audit line, paired with the `accepted …` line the
            // shared dispatch emits once a window is attached
            // (contracts/settings-and-config.md Audit log surface).
            info!(
                target: REMOTE_AUDIT_TARGET,
                "{prefix}: approved device={device_name} id={} network={}",
                short_device_id(&peer.device_id),
                request.network_label
            );
            ApprovalGate::Proceed
        }
        ApprovalOutcome::Declined | ApprovalOutcome::TimedOut => {
            // Decision-axis audit line: an approval timeout collapses into the same
            // `Declined` outcome the data-model state and the wire refusal use, so it
            // is audited identically. The paired connection-axis line is the
            // `refused … reason=declined` that the refusal emits next.
            info!(
                target: REMOTE_AUDIT_TARGET,
                "{prefix}: declined device={device_name} id={}",
                short_device_id(&peer.device_id)
            );
            refusal.send(write_half, LanRefusal::Declined).await;
            ApprovalGate::Refused
        }
    }
}

/// What the approval prompt calls the network a request arrived on, and the
/// trusted-network record it is remembered against. A device arriving over
/// Tailscale is on no local network: the prompt says so, and the approval is
/// tied to no network record.
async fn arrival_network(accept: &RemoteAccept) -> (String, Option<String>) {
    match accept.transport {
        Transport::Tailnet => (String::from("Tailscale"), None),
        Transport::Lan => current_network_label(&accept.networks).await,
    }
}

/// Read the mandatory `LanHello` preamble as the first frame after the mutual-TLS
/// handshake, bounded in size ([`PREAMBLE_LIMIT`]) and time
/// ([`REMOTE_HANDSHAKE_TIMEOUT`]). Returns the peer's advertised display name +
/// `remote_protocol_version`, or `None` for any empty / oversized / malformed /
/// timed-out / EOF first frame (all close bare).
///
/// The frame is read by the reader the dialing side writes it with, under the
/// cap that side declares: deliberately NOT the shared 64 MiB
/// [`read_frame`] budget, so an unauthenticated dialer's forged length prefix
/// cannot make the server allocate a large buffer before identity,
/// authorization, and version are checked. The preamble carries a version
/// number and a short string, so a few KiB is ample.
async fn read_preamble<R>(reader: &mut R) -> Option<RemoteHello>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let read = scribe_remote_core::framing::read::<Preamble, _>(reader, PREAMBLE_LIMIT);
    match tokio::time::timeout(REMOTE_HANDSHAKE_TIMEOUT, read).await {
        Ok(Ok(Preamble::LanHello { device_name, remote_protocol_version, session_profile })) => {
            Some(RemoteHello {
                device_name,
                desktop_version: remote_protocol_version,
                session_profile,
            })
        }
        Ok(Err(e)) => {
            debug!("remote preamble read failed: {e}");
            None
        }
        Err(_) => {
            debug!("remote preamble timed out; closing");
            None
        }
    }
}

/// Write `ServerMessage::LanApprovalPending` to the dialer (owning → connecting)
/// so it can show a "waiting for approval on <peer>" state before any window data
/// (FR-014). Returns whether the write landed; a dead link releases the hold.
async fn send_lan_pending<W>(write_half: &mut W) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    match write_message(write_half, &ServerMessage::LanApprovalPending).await {
        Ok(()) => true,
        Err(e) => {
            debug!("failed to write LanApprovalPending: {e}");
            false
        }
    }
}

/// Write the terminal `ServerMessage::LanApprovalResult` to the dialer: no
/// `refusal` clears it to send `Hello`, otherwise the refusal names the typed
/// reason and the caller closes. Returns whether the write landed.
async fn send_lan_result<W>(
    write_half: &mut W,
    refusal: Option<LanRefusal>,
    version_mismatch: Option<scribe_common::terminal_images::RemoteProtocolMismatch>,
) -> bool
where
    W: tokio::io::AsyncWrite + Unpin,
{
    let msg =
        ServerMessage::LanApprovalResult { approved: refusal.is_none(), refusal, version_mismatch };
    match write_message(write_half, &msg).await {
        Ok(()) => true,
        Err(e) => {
            debug!("failed to write LanApprovalResult: {e}");
            false
        }
    }
}

/// Canonical audit reason token for a refusal, mirroring the wire [`LanRefusal`]
/// taxonomy exactly (contracts/settings-and-config.md Audit log surface) so the
/// log and the wire never drift.
fn audit_refusal(refusal: LanRefusal) -> &'static str {
    match refusal {
        LanRefusal::Declined => "declined",
        LanRefusal::NotTrustedNetwork => "not-trusted-network",
        LanRefusal::Disabled => "disabled",
        LanRefusal::IncompatibleVersion => "version",
        LanRefusal::Busy => "busy",
    }
}

/// Canonical audit reason token for a LAN dormancy transition, mirroring the
/// `lan: dormant reason=<network-untrusted|disabled>` taxonomy exactly
/// (contracts/settings-and-config.md Audit log surface). Deliberately distinct
/// from [`audit_refusal`]'s `not-trusted-network` token — a refusal and a
/// dormancy are different events with different reason vocabularies, so they do
/// not share a token function and cannot silently drift.
fn audit_dormant_reason(reason: LanDormantReason) -> &'static str {
    match reason {
        LanDormantReason::Disabled => "disabled",
        LanDormantReason::NetworkUntrusted => "network-untrusted",
    }
}

/// A short, log-friendly rendering of a pinned LAN `device_id` (the first 8 bytes
/// as lowercase hex) for the `id=<short>` audit field — enough to disambiguate a
/// handful of devices without printing the full 256-bit id.
fn short_device_id(device_id: &DeviceId) -> String {
    fn hex_digit(nibble: u8) -> char {
        char::from(if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 })
    }
    device_id
        .iter()
        .take(8)
        .flat_map(|&byte| [hex_digit(byte >> 4), hex_digit(byte & 0x0f)])
        .collect()
}

/// Resolve the trusted network a LAN request arrived on for the approval prompt
/// (label + record id). The netdev fingerprint read is blocking, so it runs off
/// the async runtime; a poisoned store or an unidentifiable network yields an
/// empty label (the prompt still shows the device + fingerprint words).
async fn current_network_label(networks: &SharedTrustedNetworks) -> (String, Option<String>) {
    let networks = Arc::clone(networks);
    let info = tokio::task::spawn_blocking(move || {
        networks.lock().ok().and_then(|store| store.current_trusted_network())
    })
    .await
    .ok()
    .flatten();
    match info {
        Some(info) => (info.label, Some(info.id)),
        None => (String::new(), None),
    }
}

/// Persist an approved LAN device as a `TrustedDevice` pin (off the async runtime
/// — the store write is blocking). A persistence failure is logged, not fatal:
/// this connection is already approved for its lifetime; the device simply needs
/// fresh approval next time.
async fn persist_trusted_device(control: &Arc<RemoteControl>, request: &ApprovalRequest) {
    let store = Arc::clone(&control.trusted_devices);
    let request = request.clone();
    match tokio::task::spawn_blocking(move || {
        store.lock().unwrap_or_else(std::sync::PoisonError::into_inner).approve(&request)
    })
    .await
    {
        Ok(Ok(_info)) => {}
        Ok(Err(error)) => {
            warn!(%error, "failed to persist approved LAN device; it will need re-approval");
        }
        Err(join_error) => warn!(%join_error, "LAN trusted-device persist task panicked"),
    }
}

/// Push a `ServerMessage::LanApprovalRequest` to the owning machine's OWN local
/// client(s) — the GUI answers the prompt, never the remote TLS stream. Only
/// locally-controlled windows receive it (a remote peer must never see another
/// device's pending approval), so it is refused over any remote transport by
/// construction. The eventual `ClientMessage::LanApprovalDecision` correlates back
/// by `request_id`.
async fn push_lan_approval_request(
    server: &IpcServerState,
    request_id: u64,
    request: &ApprovalRequest,
) {
    let msg = ServerMessage::LanApprovalRequest {
        request_id,
        device_name: request.device_name.clone(),
        fingerprint_words: request.fingerprint_words(),
        network_label: request.network_label.clone(),
        name_collision: request.name_collision,
    };
    let local_writers = local_window_writers(server).await;
    if local_writers.is_empty() {
        debug!(request_id, "no local client to show the LAN approval prompt; awaiting timeout");
        return;
    }
    for writer in &local_writers {
        send_message(writer, &msg).await;
    }
}

/// Withdraw a LAN approval prompt from every local window that can decode the
/// withdrawal, once its request was answered or timed out. A window from an
/// older build is skipped rather than sent a frame it cannot read: its queue
/// withholds the frame ([`OutputSink::compatible_message`]).
pub(super) async fn push_lan_approval_dismiss(server: &IpcServerState, request_id: u64) {
    let msg = ServerMessage::LanApprovalDismiss { request_id };
    for writer in &local_window_writers(server).await {
        send_message(writer, &msg).await;
    }
}

/// Enable TCP keepalive on an accepted remote stream so a peer that vanishes
/// without a FIN/RST (laptop sleep, Wi-Fi roam) is eventually torn down at the OS
/// layer, freeing its authorized-connection slot. Sets `SO_KEEPALIVE` plus tuned
/// idle/interval timers ([`REMOTE_KEEPALIVE_IDLE`]/[`REMOTE_KEEPALIVE_INTERVAL`])
/// via `socket2`, which maps them to the right per-platform sockopts
/// (`TCP_KEEPIDLE` on Linux, `TCP_KEEPALIVE` on macOS) so a dead TCP path is
/// detected in a few minutes rather than waiting out the application idle-read
/// timeout ([`REMOTE_IDLE_READ_TIMEOUT`]), which remains the backstop for a
/// TCP-alive but app-silent peer. Best-effort: a failure only forgoes the probe.
fn enable_tcp_keepalive(stream: &TcpStream, peer_addr: SocketAddr) {
    let params = socket2::TcpKeepalive::new()
        .with_time(REMOTE_KEEPALIVE_IDLE)
        .with_interval(REMOTE_KEEPALIVE_INTERVAL);
    let sock = socket2::SockRef::from(stream);
    if let Err(e) = sock.set_keepalive(true) {
        debug!(%peer_addr, "failed to enable SO_KEEPALIVE on remote connection: {e}");
        return;
    }
    if let Err(e) = sock.set_tcp_keepalive(&params) {
        debug!(%peer_addr, "failed to tune TCP keepalive on remote connection: {e}");
    }
}
