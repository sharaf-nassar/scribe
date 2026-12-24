//! The settings window's server round trips, and the state they produce.
//!
//! Every helper in [`crate::settings::server_action`] is a blocking exchange on
//! a `std` Unix socket. The window used to run them on the GPUI thread, which
//! since the settings window moved into the client process is also the thread
//! that paints and takes input for every terminal window. Everything in this
//! module is therefore shaped to run on a worker: plain functions that take no
//! window state and return a value the window applies afterwards.
//!
//! [`ActionsInFlight`] is what makes that safe. A worker's result is applied
//! some time after the click that started it, so a second click of the same
//! kind must not start a second round trip against state the first is about to
//! replace.

use std::time::Duration;

use scribe_common::protocol::{TrustedDeviceInfo, TrustedNetworkInfo};

use crate::settings::model::{
    ADD_CURRENT_NETWORK_ACTION, ENV_PREFLIGHT_ACTION, REFRESH_TRUST_ACTION,
    REMOVE_TRUSTED_NETWORK_PREFIX, REVOKE_TRUSTED_DEVICE_PREFIX,
};
use crate::settings::server_action::{
    self, LanEnvOutcome, RemoteEnvOutcome, TrustedNetworksOutcome,
};

/// One-shot timeout for the round trips the local server answers from its own
/// state. Short so a worker never lingers when the server is down.
pub(super) const SERVER_ACTION_TIMEOUT: Duration = Duration::from_secs(3);

/// Timeout for a manual update check, which waits on the server's own HTTPS
/// request. The server bounds that wait at 20 s and documents this side as
/// 30 s, so its "install in progress" answer arrives before this gives up.
pub(super) const UPDATE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Action key of the Updates page's manual check.
pub(super) const CHECK_FOR_UPDATES_ACTION: &str = "action.check_for_updates";

/// Shared pending line for both keystore probes (the manual action and the
/// toggle's gated ON transition), so the two surfaces say the same thing.
pub(super) const KEYSTORE_PENDING: &str = "Probing the OS keystore…";

/// The groups of server round trips that must not overlap with themselves.
///
/// Trust actions all read and replace the same [`TrustState`]; the keystore
/// probe backs both the gated toggle and the manual check; the update check
/// stands alone. Different kinds are independent, so a slow update check never
/// holds up the Remote page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ServerActionKind {
    Trust,
    Keystore,
    UpdateCheck,
}

/// A server-backed action about to start: which kind it is, and the line the
/// status bar shows until its result arrives.
pub(super) struct ServerAction {
    pub(super) kind: ServerActionKind,
    pub(super) pending: String,
}

impl ServerAction {
    /// The server-backed action behind an action key, or `None` for an action
    /// that completes locally and needs no pending state.
    pub(super) fn for_key(key: &str) -> Option<Self> {
        let (kind, pending) = if key.starts_with(REMOVE_TRUSTED_NETWORK_PREFIX) {
            (ServerActionKind::Trust, "Removing the trusted network…")
        } else if key.starts_with(REVOKE_TRUSTED_DEVICE_PREFIX) {
            (ServerActionKind::Trust, "Revoking the approved device…")
        } else {
            match key {
                REFRESH_TRUST_ACTION => {
                    (ServerActionKind::Trust, "Reading trust state from the server…")
                }
                ADD_CURRENT_NETWORK_ACTION => {
                    (ServerActionKind::Trust, "Trusting the current network…")
                }
                ENV_PREFLIGHT_ACTION => (ServerActionKind::Keystore, KEYSTORE_PENDING),
                CHECK_FOR_UPDATES_ACTION => {
                    (ServerActionKind::UpdateCheck, "Checking for updates…")
                }
                _ => return None,
            }
        };
        Some(Self { kind, pending: pending.to_owned() })
    }

    /// The gated env-persistence toggle's probe.
    pub(super) fn keystore_probe() -> Self {
        Self { kind: ServerActionKind::Keystore, pending: KEYSTORE_PENDING.to_owned() }
    }
}

/// Which kinds of server action have a worker running, each with the pending
/// line it was started under.
#[derive(Default)]
pub(super) struct ActionsInFlight {
    trust: Option<String>,
    keystore: Option<String>,
    update_check: Option<String>,
}

impl ActionsInFlight {
    fn slot(&mut self, kind: ServerActionKind) -> &mut Option<String> {
        match kind {
            ServerActionKind::Trust => &mut self.trust,
            ServerActionKind::Keystore => &mut self.keystore,
            ServerActionKind::UpdateCheck => &mut self.update_check,
        }
    }

    /// Claim the action's kind. When one of that kind is already running the
    /// claim is refused and the running action's pending line comes back, so
    /// the refused click can say what it is waiting for.
    pub(super) fn begin(&mut self, action: &ServerAction) -> Result<(), String> {
        let slot = self.slot(action.kind);
        if let Some(running) = slot.as_ref() {
            return Err(running.clone());
        }
        *slot = Some(action.pending.clone());
        Ok(())
    }

    /// Release `kind` once its result has been applied.
    pub(super) fn finish(&mut self, kind: ServerActionKind) {
        *self.slot(kind) = None;
    }

    fn pending_lines(&self) -> impl Iterator<Item = &str> {
        [&self.trust, &self.keystore, &self.update_check].into_iter().filter_map(Option::as_deref)
    }

    /// Whether an action of `kind` has a worker running.
    pub(super) fn is_running(&self, kind: ServerActionKind) -> bool {
        match kind {
            ServerActionKind::Trust => self.trust.is_some(),
            ServerActionKind::Keystore => self.keystore.is_some(),
            ServerActionKind::UpdateCheck => self.update_check.is_some(),
        }
    }

    /// Whether `line` is what the status bar shows on behalf of an action that
    /// is still running: its pending line, or the answer to a refused click.
    pub(super) fn is_waiting_line(&self, line: &str) -> bool {
        self.pending_lines().any(|pending| line == pending || line == busy_line(pending))
    }
}

/// What a click is told when an action of the same kind is still running,
/// given that action's pending line.
pub(super) fn busy_line(running: &str) -> String {
    format!("{running} Try again when this has finished.")
}

/// Whether an action that has just finished may write the status line.
///
/// It may when the line is still its own (the pending line it was started
/// under, or the answer a refused click got while it ran) or when there is no
/// line at all. Anything else was written after this action started, by
/// something newer, and stays.
pub(super) fn completion_owns_status(current: Option<&str>, pending: &str) -> bool {
    current.is_none_or(|line| line == pending || line == busy_line(pending))
}

/// The feature-014 LAN trust state the Remote page renders, read from the
/// local server by [`fetch_trust`].
///
/// `loaded` distinguishes "never queried" from "queried and genuinely empty" so
/// the page can say which; every field otherwise carries the fail-closed default
/// the transport helpers produce when the server is unreachable.
#[derive(Default)]
pub(super) struct TrustState {
    /// Whether a refresh has completed at least once in this window.
    pub(super) loaded: bool,
    /// This machine's own LAN identity plus whether the current network is
    /// addable, from `GetLanEnv`.
    pub(super) lan: LanEnvOutcome,
    /// Whether Tailscale was
    /// detected at all, from `GetRemoteEnv` (feature 013, UX-003 / FR-015).
    pub(super) remote: RemoteEnvOutcome,
    /// Trusted networks from `ListTrustedNetworks`.
    pub(super) networks: Vec<TrustedNetworkInfo>,
    /// Whether the network this machine is on right now is trusted (UX-004).
    pub(super) current_trusted: bool,
    /// Approved LAN devices from `ListTrustedDevices`.
    pub(super) devices: Vec<TrustedDeviceInfo>,
}

impl TrustState {
    /// Fold the four replies of one refresh into a loaded state.
    ///
    /// The device list and the tailnet probe arrive already folded into their
    /// fail-closed defaults. The two replies that govern the current network's
    /// trust action stay fallible: if either is missing there is no state at
    /// all, so a refresh cannot turn a transport failure into a false "not
    /// trusted" result.
    pub(super) fn compose(
        lan: Result<LanEnvOutcome, String>,
        networks: Result<TrustedNetworksOutcome, String>,
        devices: Vec<TrustedDeviceInfo>,
        remote: RemoteEnvOutcome,
    ) -> Option<Self> {
        match (lan, networks) {
            (Ok(lan), Ok(networks)) => Some(Self {
                loaded: true,
                lan,
                remote,
                networks: networks.networks,
                current_trusted: networks.current_trusted,
                devices,
            }),
            (lan, networks) => {
                if let Err(reason) = lan {
                    tracing::warn!("LAN trust refresh failed: {reason}");
                }
                if let Err(reason) = networks {
                    tracing::warn!("trusted-network refresh failed: {reason}");
                }
                None
            }
        }
    }

    /// Whether this state permits adding the current network.
    pub(super) fn current_network_can_be_trusted(&self) -> bool {
        self.loaded && self.lan.current_network_addable && !self.current_trusted
    }

    /// One-line summary of the trust state for the status footer.
    pub(super) fn summary(&self) -> String {
        format!(
            "Trust state: {} trusted network(s), {} approved device(s); this network is {}.",
            self.networks.len(),
            self.devices.len(),
            if self.current_trusted { "trusted" } else { "not trusted" }
        )
    }
}

/// Re-read the whole Remote page's runtime surface from the local server: the
/// feature-014 LAN identity/addability (`GetLanEnv`), the trusted networks plus
/// current-network trust flag (`ListTrustedNetworks`), the approved devices
/// (`ListTrustedDevices`), and the feature-013 tailnet environment
/// (`GetRemoteEnv`), in that order on the wire.
///
/// Four blocking round trips: call it on a worker, never on the GPUI thread.
/// `None` means the state could not be read; see [`TrustState::compose`].
pub(super) fn fetch_trust() -> Option<TrustState> {
    let lan = server_action::try_request_lan_env(SERVER_ACTION_TIMEOUT);
    let networks = server_action::try_request_trusted_networks(SERVER_ACTION_TIMEOUT);
    let devices = server_action::request_trusted_devices(SERVER_ACTION_TIMEOUT);
    let remote = server_action::request_remote_env(SERVER_ACTION_TIMEOUT);
    TrustState::compose(lan, networks, devices, remote)
}

/// What a trust mutation's worker brings back.
pub(super) enum TrustMutation {
    /// The mutation frame could not be written; nothing changed.
    NotSent,
    /// The frame was written but the follow-up refresh failed, so the outcome
    /// is unknown.
    Unconfirmed,
    /// The frame was written and this is the server's state after it.
    Refreshed(TrustState),
}

/// Send one fire-and-forget trust mutation, then read the state back so the
/// lists re-render from the server rather than from a local guess.
///
/// Blocking, like [`fetch_trust`]: worker only.
pub(super) fn mutate_trust(what: &str, send: impl FnOnce() -> Result<(), String>) -> TrustMutation {
    if let Err(reason) = send() {
        tracing::warn!("{what} failed: {reason}");
        return TrustMutation::NotSent;
    }
    fetch_trust().map_or(TrustMutation::Unconfirmed, TrustMutation::Refreshed)
}

/// What a worker is handed to run.
pub(super) type WorkerJob = Box<dyn FnOnce() + Send + 'static>;

/// Start a named thread for one server round trip.
///
/// `std::thread::spawn` panics when the OS refuses a thread. These workers
/// start from clicks in the terminal client's own process, so a refusal has to
/// come back as an error the caller can show, not take the client down.
pub(super) fn spawn_worker_thread(job: WorkerJob) -> std::io::Result<()> {
    std::thread::Builder::new().name("scribe-settings-action".to_owned()).spawn(job).map(drop)
}

/// Hand `work` to a worker and return where its result will arrive.
///
/// The receiver resolves to an error, which callers treat as "the request did
/// not complete", in both ways a result can fail to arrive: the worker dies
/// before sending, or `spawn` could not start one. In the second case the job
/// is dropped unrun, and the sender it owns goes with it.
pub(super) fn run_on_worker<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    spawn: impl FnOnce(WorkerJob) -> std::io::Result<()>,
) -> tokio::sync::oneshot::Receiver<T> {
    let (send, receive) = tokio::sync::oneshot::channel();
    if let Err(error) = spawn(Box::new(move || drop(send.send(work())))) {
        tracing::warn!(%error, "could not start a settings worker thread");
    }
    receive
}

#[cfg(test)]
mod tests {
    use super::{
        ActionsInFlight, CHECK_FOR_UPDATES_ACTION, ServerAction, ServerActionKind, TrustState,
    };
    use crate::settings::model::{
        ADD_CURRENT_NETWORK_ACTION, COPY_ANDROID_LINK_ACTION, ENV_PREFLIGHT_ACTION,
        REFRESH_TRUST_ACTION, REMOVE_TRUSTED_NETWORK_PREFIX, REVOKE_TRUSTED_DEVICE_PREFIX,
    };
    use crate::settings::server_action::{LanEnvOutcome, RemoteEnvOutcome, TrustedNetworksOutcome};

    fn lost<T>() -> Result<T, String> {
        Err("connect failed".to_owned())
    }

    fn action(key: &str) -> ServerAction {
        ServerAction::for_key(key).expect("a server-backed action")
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#A worker that cannot start is a request that did not complete]]
    #[test]
    fn a_refused_worker_thread_reports_no_result_instead_of_panicking() {
        use tokio::sync::oneshot::error::TryRecvError;

        // The OS refuses the thread: the job never runs and nothing arrives.
        let mut refused = super::run_on_worker(
            || panic!("a job that was never started must not run"),
            |_job| Err::<(), _>(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
        );
        let outcome: Result<(), TryRecvError> = refused.try_recv();
        assert_eq!(outcome, Err(TryRecvError::Closed));

        // A worker that starts delivers what the work returned.
        let delivered = super::run_on_worker(|| 7_u8, super::spawn_worker_thread);
        assert_eq!(delivered.blocking_recv(), Ok(7));

        // And one that dies mid-work also arrives as "no result".
        let died = super::run_on_worker(
            || 9_u8,
            |job| {
                drop(job);
                Ok(())
            },
        );
        assert!(died.blocking_recv().is_err());
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#One action of a kind at a time]]
    #[test]
    fn a_second_action_of_a_kind_is_refused_until_the_first_finishes() {
        let mut in_flight = ActionsInFlight::default();
        let refresh = action(REFRESH_TRUST_ACTION);
        in_flight.begin(&refresh).expect("nothing is running yet");

        // Every trust action shares the state the refresh is about to replace,
        // so each is refused, and told what is already running.
        let remove = format!("{REMOVE_TRUSTED_NETWORK_PREFIX}home");
        let revoke = format!("{REVOKE_TRUSTED_DEVICE_PREFIX}abcd");
        for key in [REFRESH_TRUST_ACTION, ADD_CURRENT_NETWORK_ACTION, &remove, &revoke] {
            assert_eq!(in_flight.begin(&action(key)), Err(refresh.pending.clone()), "{key}");
        }

        // Other kinds are independent of it and of each other.
        in_flight.begin(&action(CHECK_FOR_UPDATES_ACTION)).expect("update check is its own kind");
        in_flight.begin(&ServerAction::keystore_probe()).expect("keystore is its own kind");
        // The gated toggle and the manual probe are the same kind.
        assert!(in_flight.begin(&action(ENV_PREFLIGHT_ACTION)).is_err());

        in_flight.finish(ServerActionKind::Trust);
        in_flight.begin(&action(&remove)).expect("the finished kind is free again");
        assert!(in_flight.begin(&action(CHECK_FOR_UPDATES_ACTION)).is_err());
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#A result does not replace a newer message]]
    #[test]
    fn a_finished_action_writes_the_status_only_while_the_line_is_still_its_own() {
        use super::{busy_line, completion_owns_status};

        let update = action(CHECK_FOR_UPDATES_ACTION).pending;
        let keystore = ServerAction::keystore_probe().pending;

        // Its own pending line, the answer to a click refused on its account,
        // or an empty line: the result goes up.
        assert!(completion_owns_status(Some(&update), &update));
        assert!(completion_owns_status(Some(&busy_line(&update)), &update));
        assert!(completion_owns_status(None, &update));

        // Anything written since is newer and stays: another action's pending
        // line or result, an edit that was or was not saved.
        assert!(!completion_owns_status(Some(&keystore), &update));
        assert!(!completion_owns_status(Some(&busy_line(&keystore)), &update));
        assert!(!completion_owns_status(
            Some("Environment persistence stays off — the login keychain is locked"),
            &update
        ));
        assert!(!completion_owns_status(Some("Font size was not saved — disk full"), &update));
        assert!(!completion_owns_status(Some("Saved Font size."), &update));
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#A result does not replace a newer message]]
    #[test]
    fn a_waiting_line_is_recognised_only_while_its_action_runs() {
        use super::busy_line;

        let mut in_flight = ActionsInFlight::default();
        let update = action(CHECK_FOR_UPDATES_ACTION);
        assert!(!in_flight.is_running(ServerActionKind::UpdateCheck));
        assert!(!in_flight.is_waiting_line(&update.pending));

        in_flight.begin(&update).expect("nothing is running yet");
        assert!(in_flight.is_running(ServerActionKind::UpdateCheck));
        assert!(!in_flight.is_running(ServerActionKind::Keystore));
        assert!(in_flight.is_waiting_line(&update.pending));
        assert!(in_flight.is_waiting_line(&busy_line(&update.pending)));
        assert!(!in_flight.is_waiting_line("Saved Font size."));
        assert!(!in_flight.is_waiting_line(&ServerAction::keystore_probe().pending));

        in_flight.finish(ServerActionKind::UpdateCheck);
        assert!(!in_flight.is_waiting_line(&update.pending));
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#One action of a kind at a time]]
    #[test]
    fn only_server_backed_action_keys_claim_a_kind() {
        assert!(ServerAction::for_key(COPY_ANDROID_LINK_ACTION).is_none());
        assert!(ServerAction::for_key("workspaces.reset_badge_colors").is_none());
        assert_eq!(action(ENV_PREFLIGHT_ACTION).kind, ServerActionKind::Keystore);
        assert_eq!(action(CHECK_FOR_UPDATES_ACTION).kind, ServerActionKind::UpdateCheck);
        assert_eq!(action(ADD_CURRENT_NETWORK_ACTION).kind, ServerActionKind::Trust);
    }

    // @lat: [[test#GPUI Settings Window#Server actions run off the UI thread#A failed trust read is no state at all]]
    #[test]
    fn a_trust_refresh_without_both_governing_replies_yields_no_state() {
        let lan = || LanEnvOutcome { current_network_addable: true, ..LanEnvOutcome::default() };
        let networks = || TrustedNetworksOutcome { networks: Vec::new(), current_trusted: false };
        let tailnet = || RemoteEnvOutcome { tailscale_detected: true };

        let loaded = TrustState::compose(Ok(lan()), Ok(networks()), Vec::new(), tailnet())
            .expect("both governing replies arrived");
        assert!(loaded.loaded);
        assert!(loaded.remote.tailscale_detected);
        assert!(loaded.current_network_can_be_trusted());

        // Losing either reply must not produce a state that reads "addable and
        // not trusted": that is the shape that would offer Trust it.
        assert!(TrustState::compose(lost(), Ok(networks()), Vec::new(), tailnet()).is_none());
        assert!(TrustState::compose(Ok(lan()), lost(), Vec::new(), tailnet()).is_none());
        assert!(TrustState::compose(lost(), lost(), Vec::new(), tailnet()).is_none());

        // And a state that was never loaded offers nothing either.
        assert!(!TrustState::default().current_network_can_be_trusted());
        let trusted = TrustState::compose(
            Ok(lan()),
            Ok(TrustedNetworksOutcome { networks: Vec::new(), current_trusted: true }),
            Vec::new(),
            tailnet(),
        )
        .expect("loaded");
        assert!(!trusted.current_network_can_be_trusted());
        assert!(trusted.summary().ends_with("this network is trusted."));
    }
}
