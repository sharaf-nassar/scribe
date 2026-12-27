//! Crash-recovery dump of the server's session and workspace state.
//!
//! The server's authoritative state — PTY scrollback, session metadata, and
//! per-window workspace trees — otherwise lives only in RAM plus the
//! `--upgrade` handoff socket, so a crash or an ordinary `systemctl stop`
//! loses every terminal's contents even though the client's own snapshots can
//! rebuild the layout. This module persists the same [`HandoffState`] the hot
//! handoff sends (minus the process-bound fds) to
//! disk on a dirty-gated interval and once more at graceful shutdown, and
//! loads it back on the next cold start so replayed panes come up with their
//! pre-crash scrollback instead of blank grids. (The dump drops only the fds,
//! which a live `SCM_RIGHTS` transfer alone can carry.)
//!
//! Recovery is content-only and self-gating: the loaded sessions are parked in
//! a map keyed by env-envelope id (== the client's launch id), and an entry is
//! consumed only when a cold-restart replay re-creates that exact launch
//! ([`crate::ipc_server`]'s `CreateSession` path). A window the user killed
//! has no snapshot, replays nothing, and its recovered content is never shown.
//! Workspace and window state in the dump is deliberately ignored on load —
//! the client's replay re-reports the layout — so the dump cannot fight the
//! client over topology.
//!
//! Terminal contents are as sensitive as env values (`cat ~/.ssh/id_rsa`), so
//! the dump takes the same at-rest posture as the env store: the `MessagePack`
//! payload is AEAD-sealed via [`crate::env_store::envelope`] with a dedicated
//! DEK in the OS keystore, and keystore failure stops dumping rather than
//! falling back to plaintext.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use scribe_common::app::current_state_dir;
use scribe_common::ids::SessionId;
use scribe_common::screen_replay::SessionReplay;
use tokio::sync::RwLock;
use tracing::{debug, info, warn};

use crate::env_store::envelope;
use crate::env_store::keystore::{self, Dek};
use crate::github_ci::GithubCiTrackerHandle;
use crate::handoff::{self, HandoffState};
use crate::ipc_server::LiveSessionRegistry;
use crate::workspace_manager::WorkspaceManager;
use crate::workspace_transfer::TransferGate;

/// How often the dump task samples the dirty generation.
///
/// A tick that finds new activity re-snapshots and re-encodes only the sessions
/// whose Term changed (see [`ReplayCache`]), then rewrites the whole file; 30 s
/// keeps that work off any hot path while bounding crash loss to well under a
/// scrollback's worth of context.
pub const DUMP_INTERVAL: Duration = Duration::from_secs(30);

/// Serialized dumps above this are skipped, mirroring the handoff receiver's
/// 256 MiB `MAX_STATE_SIZE` so a dump can never persist what a handoff would
/// refuse to accept.
const MAX_DUMP_BYTES: usize = 256 * 1024 * 1024;

/// Fixed keystore account for the dump's data-encryption key. One per install
/// flavor via [`keystore::service_identifier`]'s flavored service name.
const DUMP_DEK_ACCOUNT: &str = "state-dump-key";

/// File name a dump this build cannot use is moved to, beside the live dump.
const REJECTED_DUMP_FILE: &str = "server-state.rejected.envz";

/// How long a set-aside dump is kept, counted from when it was written.
///
/// Long enough to diagnose the failed upgrade that produced it, short enough
/// that sealed terminal contents nobody can replay do not stay on disk for
/// good.
const REJECTED_DUMP_RETENTION: Duration = Duration::from_hours(7 * 24);

#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
#[cfg(unix)]
const PRIVATE_FILE_MODE: u32 = 0o600;

/// Monotonic generation bumped by every state mutation worth persisting.
static DUMP_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Whether this process has dumped at least one live session. Gates the
/// zero-session file removal: a process that owned sessions clears its dump
/// when they are all gone (content hygiene), while a fresh idle server — whose
/// zero-session state says nothing about the previous process's dump — must
/// not delete a crash's recovery file before any client has replayed it.
static DUMPED_LIVE_SESSIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Note that server state changed since the last dump. Called for every Term
/// mutation ([`crate::ipc_server::TermCommit`]), hook ingress, the session
/// lifecycle funnels, and the workspace-manager mutators; one atomic increment,
/// which publishes the Term revision moved just before it to the dump task.
pub fn mark_dirty() {
    DUMP_GENERATION.fetch_add(1, Ordering::Release);
}

/// Each live session's last encoded replay, with the
/// [`TermCommit`](crate::ipc_server::TermCommit) revision it was taken at.
///
/// Owned by the dump task, so it stays in memory: terminal contents reach the
/// disk only inside the sealed dump.
pub type ReplayCache = HashMap<SessionId, (u64, Arc<SessionReplay>)>;

/// Recovered per-session content from a previous server process, keyed by
/// env-envelope id (the client's launch id). Shared with the `CreateSession`
/// path, which consumes entries as cold-restart replays re-create launches.
pub type RecoveredSessions = Arc<std::sync::Mutex<HashMap<String, SessionReplay>>>;

/// The dump file under the flavor's state dir.
fn dump_path() -> Option<PathBuf> {
    current_state_dir().map(|dir| dir.join("recovery").join("server-state.envz"))
}

/// Write one dump of the current server state; returns whether it succeeded.
///
/// A state with zero sessions removes the file instead: there is nothing to
/// recover, and stale ciphertext should not outlive the sessions it described.
///
/// With `replays`, only sessions whose Term changed since are re-encoded; with
/// `None`, every session is.
pub async fn dump_now(
    live_sessions: &LiveSessionRegistry,
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    github_ci_tracker: &GithubCiTrackerHandle,
    workspace_transfers: &TransferGate,
    replays: Option<&mut ReplayCache>,
) -> bool {
    let Some(path) = dump_path() else {
        return false;
    };
    if live_sessions.read().await.is_empty() {
        if let Some(replays) = replays {
            replays.clear();
        }
        remove_dump_of_ended_sessions(&path);
        return true;
    }
    DUMPED_LIVE_SESSIONS.store(true, Ordering::Relaxed);
    // Before any session is encoded: without a key nothing can be written.
    let Some(dek) = dump_dek_for_write().await else {
        if let Some(replays) = replays {
            replays.clear();
        }
        return false;
    };
    let (mut state, _fds) = if let Some(replays) = replays {
        handoff::serialize_state_for_dump(
            live_sessions,
            workspace_manager,
            github_ci_tracker,
            workspace_transfers,
            replays,
        )
        .await
    } else {
        handoff::serialize_state(
            live_sessions,
            workspace_manager,
            github_ci_tracker,
            workspace_transfers,
        )
        .await
    };
    // A pane's Program Resume token belongs to its live shell and to nothing
    // on disk; recovery is content-only and never reads it back.
    for session in &mut state.sessions {
        session.program_resume = crate::program_resume::ProgramResumeState::default();
    }
    if state.sessions.is_empty() {
        // The last one ended while the key was being read.
        remove_dump_of_ended_sessions(&path);
        return true;
    }
    let session_count = state.sessions.len();
    // The MessagePack encode walks every session's replay bytes, so it goes to
    // the blocking pool with the seal and the write instead of holding a
    // runtime worker for the whole payload.
    let written =
        tokio::task::spawn_blocking(move || encode_seal_and_write(&state, &dek, &path)).await;
    match written {
        Ok(Ok(bytes)) => {
            debug!(sessions = session_count, bytes, "state dump written");
            true
        }
        Ok(Err(DumpWriteError::Encode(error))) => {
            warn!(%error, "state dump encode failed");
            false
        }
        Ok(Err(DumpWriteError::TooLarge(bytes))) => {
            warn!(bytes, "state dump exceeds the handoff size cap; skipping");
            false
        }
        Ok(Err(DumpWriteError::Write(error))) => {
            warn!(%error, "state dump write failed");
            false
        }
        Err(error) => {
            warn!(%error, "state dump task panicked");
            false
        }
    }
}

/// Why one dump could not be written.
#[derive(Debug)]
enum DumpWriteError {
    Encode(rmp_serde::encode::Error),
    /// The encoded size, above [`MAX_DUMP_BYTES`].
    TooLarge(usize),
    Write(std::io::Error),
}

/// Encode `state`, seal it, and write it to `path`; returns the plaintext
/// size. Pure CPU plus file I/O, so [`dump_now`] runs it on the blocking pool.
fn encode_seal_and_write(
    state: &HandoffState,
    dek: &Dek,
    path: &Path,
) -> Result<usize, DumpWriteError> {
    let plaintext = rmp_serde::to_vec_named(state).map_err(DumpWriteError::Encode)?;
    if plaintext.len() > MAX_DUMP_BYTES {
        return Err(DumpWriteError::TooLarge(plaintext.len()));
    }
    let sealed = envelope::seal_bytes(&plaintext, dek)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        .map_err(DumpWriteError::Write)?;
    write_private_atomic(path, &sealed).map_err(DumpWriteError::Write)?;
    Ok(plaintext.len())
}

/// Run the dirty-gated dump loop until the server exits.
pub fn spawn_dump_task(
    live_sessions: LiveSessionRegistry,
    workspace_manager: Arc<RwLock<WorkspaceManager>>,
    github_ci_tracker: GithubCiTrackerHandle,
    workspace_transfers: TransferGate,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // One behind whatever the current generation is, so a server that
        // came up with restored (handoff) sessions writes its first dump on
        // the first tick even before new output arrives.
        let mut dumped_generation = DUMP_GENERATION.load(Ordering::Relaxed).wrapping_sub(1);
        let mut replays = ReplayCache::new();
        loop {
            tokio::time::sleep(DUMP_INTERVAL).await;
            // Every tick, dirty or not: a cold start is not the only time a
            // set-aside dump can come of age. A server that runs for weeks,
            // or is only ever upgraded hot, never passes through the load
            // path again, and the retention has to hold there too.
            expire_stale_rejected_dump();
            // Sampled before collection: a mutation landing mid-dump keeps the
            // generation ahead, so the next tick re-dumps rather than losing it.
            // Acquire pairs with `mark_dirty`, for the Term revisions read next.
            let generation = DUMP_GENERATION.load(Ordering::Acquire);
            if generation == dumped_generation {
                continue;
            }
            if dump_now(
                &live_sessions,
                &workspace_manager,
                &github_ci_tracker,
                &workspace_transfers,
                Some(&mut replays),
            )
            .await
            {
                dumped_generation = generation;
            }
        }
    })
}

/// Load the previous process's dump into the recovery map.
///
/// Every failure path degrades to an empty map: recovery is best-effort by
/// definition, and a server must never refuse to start over it. The file is
/// left in place — the next dirty dump supersedes it, and keeping it means a
/// server that crashes again before its first dump still recovers the same
/// content on the following start.
///
/// A dump this build cannot use is the exception: it is moved aside rather
/// than left where the next dump would overwrite it (see
/// [`set_aside_rejected_dump`]).
pub async fn load_recovered_sessions() -> HashMap<String, SessionReplay> {
    let Some(path) = dump_path() else {
        return HashMap::new();
    };
    expire_stale_rejected_dump();
    let sealed = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(error) => {
            warn!(%error, "state dump unreadable; skipping recovery");
            return HashMap::new();
        }
    };
    let dek = match keystore::get_named_dek(DUMP_DEK_ACCOUNT).await {
        Ok(dek) => dek,
        Err(error) => {
            warn!(%error, "state dump key unavailable; skipping recovery");
            return HashMap::new();
        }
    };
    let state = match decode_dump(&sealed, &dek) {
        Ok(state) => state,
        Err(rejection) => {
            discard_rejected_dump(&path, &rejection);
            return HashMap::new();
        }
    };
    let map = recovered_map_from_state(state);
    info!(sessions = map.len(), "recovered session content from the previous server");
    map
}

/// Why a sealed dump could not be loaded.
#[derive(Debug)]
enum DumpRejection {
    /// The envelope does not open under this install's key: sealed by someone
    /// else, or corrupt. Nothing in it can be read by any build.
    Unopenable,
    /// Authentic plaintext this build cannot use: its `HandoffState` does not
    /// decode, or declares a version outside the accepted range. The string
    /// says which, for the log.
    Unusable(String),
}

/// Open and decode a sealed dump, gating the payload's declared handoff
/// version exactly as an upgrade receiver would.
fn decode_dump(sealed: &[u8], dek: &Dek) -> Result<HandoffState, DumpRejection> {
    let plaintext = envelope::open_bytes(sealed, dek).map_err(|_| DumpRejection::Unopenable)?;
    let state: HandoffState = rmp_serde::from_slice(&plaintext).map_err(|error| {
        DumpRejection::Unusable(format!("handoff state decode failed: {error}"))
    })?;
    if !handoff::handoff_version_accepted(state.version, handoff::HANDOFF_VERSION) {
        return Err(DumpRejection::Unusable(format!(
            "handoff version {} outside the supported range",
            state.version
        )));
    }
    Ok(state)
}

/// Take a rejected dump out of the load path without losing what it can tell.
///
/// The dump decodes through the same types and version gate as the handoff,
/// so it is rejected exactly when a handoff between the same two builds
/// fails: the upgrade falls back to a cold restart, the old server writes its
/// final dump on the way out, and the new one cannot read it. Deleting that
/// file erased the only record of what the old server tried to hand over, so
/// an authentic but unusable dump is set aside instead. One that does not
/// even open under this install's key holds nothing readable and is removed.
fn discard_rejected_dump(path: &Path, rejection: &DumpRejection) {
    match rejection {
        DumpRejection::Unopenable => {
            warn!("state dump does not open under this install's key; discarding it");
            remove_dump_file(path);
        }
        DumpRejection::Unusable(reason) => set_aside_rejected_dump(path, reason),
    }
}

/// Where a rejected dump is kept: one slot beside the live dump.
fn rejected_dump_path(path: &Path) -> PathBuf {
    path.with_file_name(REJECTED_DUMP_FILE)
}

/// Move a dump this build cannot use to the rejected slot, replacing whatever
/// an earlier rejection left there.
///
/// Renamed rather than left in place because the next dirty dump overwrites
/// the live path within one [`DUMP_INTERVAL`] of the first session's output.
/// The file stays sealed, in the same private directory, and recovery never
/// reads the slot. If the rename fails the dump is left where it is, which
/// still beats deleting it.
fn set_aside_rejected_dump(path: &Path, reason: &str) {
    let kept = rejected_dump_path(path);
    match std::fs::rename(path, &kept) {
        Ok(()) => warn!(
            reason,
            kept = %kept.display(),
            "state dump rejected; no scrollback recovered, dump kept for diagnosis"
        ),
        Err(error) => warn!(reason, %error, "state dump rejected and could not be set aside"),
    }
}

/// Apply [`REJECTED_DUMP_RETENTION`] to this install's set-aside dump, if it
/// has one. One `stat` when there is nothing to do, so the dump task can call
/// it on every tick.
fn expire_stale_rejected_dump() {
    if let Some(path) = dump_path() {
        expire_rejected_dump(&rejected_dump_path(&path), std::time::SystemTime::now());
    }
}

/// Remove a set-aside dump once it has outlived [`REJECTED_DUMP_RETENTION`].
fn expire_rejected_dump(kept: &Path, now: std::time::SystemTime) {
    let Ok(written) = std::fs::metadata(kept).and_then(|meta| meta.modified()) else {
        return;
    };
    // A write time in the future (clock stepped back) reads as age zero.
    let age = now.duration_since(written).unwrap_or_default();
    if age > REJECTED_DUMP_RETENTION {
        debug!(kept = %kept.display(), "removing an expired rejected state dump");
        remove_dump_file(kept);
    }
}

/// Reduce a decoded dump to the per-launch replay map.
///
/// Only sessions carrying both an envelope id and a replay payload are
/// recoverable: the id is the only key a cold-restart replay presents, and
/// without a replay there is nothing to show.
fn recovered_map_from_state(state: HandoffState) -> HashMap<String, SessionReplay> {
    state
        .sessions
        .into_iter()
        .filter_map(|session| {
            Some((session.env_envelope_id?, Arc::unwrap_or_clone(session.session_replay?)))
        })
        .collect()
}

/// Get the dump DEK, minting and storing a fresh one on first use.
async fn dump_dek_for_write() -> Option<Dek> {
    match keystore::get_named_dek(DUMP_DEK_ACCOUNT).await {
        Ok(dek) => Some(dek),
        Err(keystore::KeystoreError::NotFound) => {
            let dek = keystore::generate_dek();
            match keystore::set_named_dek(DUMP_DEK_ACCOUNT, &dek).await {
                Ok(()) => Some(dek),
                Err(error) => {
                    warn!(%error, "state dump key mint failed; skipping dump");
                    None
                }
            }
        }
        Err(error) => {
            warn!(%error, "state dump key unavailable; skipping dump");
            None
        }
    }
}

/// Remove the dump of a process whose sessions have all ended.
fn remove_dump_of_ended_sessions(path: &Path) {
    if DUMPED_LIVE_SESSIONS.load(Ordering::Relaxed) {
        remove_dump_file(path);
    }
}

fn remove_dump_file(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(%error, "failed to remove the state dump"),
    }
}

/// Write `bytes` to `path` via a same-directory 0600 temp file, fsync, and
/// atomic rename, creating the 0700 parent first. Same pattern as the env
/// store's envelope writes; duplicated intentionally to keep this module free
/// of the env store's per-window path layout.
fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "dump path has no dir"))?;
    std::fs::create_dir_all(parent)?;
    set_private_dir_permissions(parent)?;
    let tmp = parent.join(format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("server-state"),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(PRIVATE_FILE_MODE);
    }
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        drop(std::fs::remove_file(&tmp));
    }
    result
}

#[cfg(unix)]
fn set_private_dir_permissions(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_DIR_MODE))
}

#[cfg(not(unix))]
fn set_private_dir_permissions(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dek() -> Dek {
        let mut key = [0u8; 32];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::try_from(i).unwrap_or(u8::MAX);
        }
        key
    }

    fn session(envelope_id: Option<&str>, replay: bool) -> crate::handoff::HandoffSession {
        crate::handoff::HandoffSession {
            child_pid: 1,
            cell_width: 8,
            cell_height: 16,
            session_replay: replay.then(|| {
                Arc::new(SessionReplay {
                    cols: 80,
                    rows: 24,
                    scrollback_rows: 0,
                    cursor_col: 0,
                    cursor_row: 0,
                    cursor_style: scribe_common::screen::CursorStyle::Block,
                    cursor_visible: true,
                    alt_screen: false,
                    replay_zstd: vec![1, 2, 3],
                })
            }),
            shell_name: String::from("bash"),
            env_envelope_id: envelope_id.map(str::to_owned),
            ..crate::handoff::HandoffSession::minimal(
                scribe_common::ids::SessionId::new(),
                scribe_common::ids::WorkspaceId::new(),
            )
        }
    }

    fn state(sessions: Vec<crate::handoff::HandoffSession>) -> HandoffState {
        let version = crate::handoff::handoff_state_version(&sessions);
        HandoffState {
            version,
            sessions,
            workspaces: Vec::new(),
            workspace_tree: None,
            windows: Vec::new(),
            ci_windows: Vec::new(),
            transfer_ledger: Vec::new(),
        }
    }

    // @lat: [[server#Server#Crash Recovery Dump#Dump round-trips through the sealed envelope]]
    #[test]
    fn dump_round_trips_through_the_sealed_envelope() {
        let dek = sample_dek();
        let original = state(vec![session(Some("launch-a"), true), session(None, true)]);
        let plaintext = rmp_serde::to_vec_named(&original).expect("encode");
        let sealed = envelope::seal_bytes(&plaintext, &dek).expect("seal");

        let decoded = decode_dump(&sealed, &dek).expect("decode");
        assert_eq!(decoded.version, original.version);
        assert_eq!(decoded.sessions.len(), 2);

        // Only the session with both an envelope id and a replay is
        // recoverable; the id-less one has no key a replay could present.
        let map = recovered_map_from_state(decoded);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("launch-a").map(|r| r.replay_zstd.clone()), Some(vec![1, 2, 3]));
    }

    // @lat: [[server#Server#Crash Recovery Dump#Dump round-trips through the sealed envelope]]
    #[test]
    fn a_written_dump_file_decodes_back() {
        let dek = sample_dek();
        let dir =
            std::env::temp_dir().join(format!("scribe-state-dump-write-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        let path = dir.join("recovery").join("server-state.envz");
        let original = state(vec![session(Some("launch-a"), true)]);

        let bytes = encode_seal_and_write(&original, &dek, &path).expect("write dump");

        assert_eq!(bytes, rmp_serde::to_vec_named(&original).expect("encode").len());
        let sealed = std::fs::read(&path).expect("read dump");
        let decoded = decode_dump(&sealed, &dek).expect("decode");
        assert_eq!(recovered_map_from_state(decoded).len(), 1);
        drop(std::fs::remove_dir_all(&dir));
    }

    // @lat: [[server#Server#Crash Recovery Dump#Dump rejects foreign versions and keys]]
    #[test]
    fn dump_rejects_foreign_versions_and_keys() {
        let dek = sample_dek();
        let mut future = state(vec![session(Some("launch-a"), true)]);
        future.version = crate::handoff::HANDOFF_VERSION + 1;
        let sealed = envelope::seal_bytes(&rmp_serde::to_vec_named(&future).expect("encode"), &dek)
            .expect("seal");
        assert!(decode_dump(&sealed, &dek).is_err(), "a future version must be refused");

        let mut wrong_dek = sample_dek();
        wrong_dek[0] ^= 1;
        let current = state(vec![session(Some("launch-a"), true)]);
        let sealed_current =
            envelope::seal_bytes(&rmp_serde::to_vec_named(&current).expect("encode"), &dek)
                .expect("seal");
        assert!(decode_dump(&sealed_current, &wrong_dek).is_err(), "a foreign key must fail AEAD");
    }

    /// A fresh private directory holding one sealed dump file.
    fn dump_dir(tag: &str, sealed: &[u8]) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("scribe-state-dump-{tag}-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("create dir");
        let path = dir.join("server-state.envz");
        std::fs::write(&path, sealed).expect("write dump");
        (dir, path)
    }

    // @lat: [[server#Server#Crash Recovery Dump#A dump this build cannot use is kept, not deleted]]
    #[test]
    fn an_undecodable_dump_is_set_aside_for_diagnosis_instead_of_deleted() {
        let dek = sample_dek();
        // Authentic, but not a `HandoffState` this build can decode: the same
        // skew that makes the handoff itself fail.
        let skewed = rmp_serde::to_vec_named(&std::collections::BTreeMap::from([(
            "version",
            "not-a-number",
        )]))
        .expect("encode");
        let sealed = envelope::seal_bytes(&skewed, &dek).expect("seal");
        let (dir, path) = dump_dir("undecodable", &sealed);

        let Err(rejection) = decode_dump(&sealed, &dek) else {
            panic!("a skewed payload must be refused");
        };
        assert!(matches!(rejection, DumpRejection::Unusable(_)), "{rejection:?}");
        discard_rejected_dump(&path, &rejection);

        assert!(!path.exists(), "a rejected dump must leave the load path");
        let kept = rejected_dump_path(&path);
        assert_eq!(std::fs::read(&kept).expect("kept dump"), sealed, "the evidence must survive");

        // A later rejection takes the single slot over rather than piling up.
        std::fs::write(&path, b"second").expect("write dump");
        discard_rejected_dump(&path, &rejection);
        assert_eq!(std::fs::read(&kept).expect("kept dump"), b"second");
        drop(std::fs::remove_dir_all(&dir));
    }

    // @lat: [[server#Server#Crash Recovery Dump#A dump this build cannot use is kept, not deleted]]
    #[test]
    fn a_dump_sealed_under_another_key_is_still_removed() {
        let dek = sample_dek();
        let mut wrong_dek = sample_dek();
        wrong_dek[0] ^= 1;
        let current = state(vec![session(Some("launch-a"), true)]);
        let sealed =
            envelope::seal_bytes(&rmp_serde::to_vec_named(&current).expect("encode"), &dek)
                .expect("seal");
        let (dir, path) = dump_dir("foreign-key", &sealed);

        let Err(rejection) = decode_dump(&sealed, &wrong_dek) else {
            panic!("a foreign key must fail");
        };
        assert!(matches!(rejection, DumpRejection::Unopenable), "{rejection:?}");
        discard_rejected_dump(&path, &rejection);

        assert!(!path.exists());
        assert!(!rejected_dump_path(&path).exists(), "unreadable ciphertext is not worth keeping");
        drop(std::fs::remove_dir_all(&dir));
    }

    // @lat: [[server#Server#Crash Recovery Dump#A dump this build cannot use is kept, not deleted]]
    #[test]
    fn a_set_aside_dump_expires_after_its_retention() {
        let (dir, path) = dump_dir("expiry", b"sealed");
        let kept = rejected_dump_path(&path);
        std::fs::rename(&path, &kept).expect("set aside");
        let written = std::fs::metadata(&kept).and_then(|meta| meta.modified()).expect("mtime");

        expire_rejected_dump(&kept, written + REJECTED_DUMP_RETENTION);
        assert!(kept.exists(), "a dump inside its retention must be kept");
        // A clock that stepped back must not expire it early either.
        expire_rejected_dump(&kept, written - Duration::from_mins(1));
        assert!(kept.exists());

        expire_rejected_dump(&kept, written + REJECTED_DUMP_RETENTION + Duration::from_secs(1));
        assert!(!kept.exists(), "a dump past its retention must be removed");
        drop(std::fs::remove_dir_all(&dir));
    }

    // @lat: [[server#Server#Crash Recovery Dump#Sessions without a replay or launch id are dropped]]
    #[test]
    fn sessions_without_a_replay_or_launch_id_are_dropped() {
        let decoded = state(vec![
            session(Some("launch-a"), false),
            session(None, false),
            session(Some("launch-b"), true),
        ]);
        let map = recovered_map_from_state(decoded);
        assert_eq!(map.into_keys().collect::<Vec<_>>(), vec![String::from("launch-b")]);
    }
}
