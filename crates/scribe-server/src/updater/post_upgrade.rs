//! What the surviving server owes after a zero-downtime upgrade.
//!
//! The process that performs a macOS update cannot report its own outcome: it
//! exits inside `install_update` when the handoff completes, so the terminal
//! `UpdateProgress` broadcast is never sent and its staging directory is never
//! dropped. A client is left showing "Downloading…" forever and ~20 MB leaks
//! under the runtime dir.
//!
//! Every established updater resolves this the same way — the process being
//! replaced never reports the outcome, the survivor does. Sparkle and
//! Squirrel.Mac relaunch the app and let the relaunched app be the signal;
//! nginx lets the new master own the report while the old master drains. This
//! module is that role for Scribe: the `--upgrade` server announces the
//! completion and reaps what its predecessor could not.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long after an upgrade a reconnecting client still gets the completion.
///
/// Clients reconnect a moment after the handoff, so the announcement cannot be
/// delivered synchronously. Bounded so a window opened much later is not told
/// about an upgrade it never witnessed.
pub const ANNOUNCE_WINDOW: Duration = Duration::from_mins(1);

/// A pending "the upgrade finished" message owed to reconnecting clients.
#[derive(Debug)]
pub struct UpgradeAnnouncement {
    version: String,
    expires_at: Instant,
}

impl UpgradeAnnouncement {
    /// Records that this process came up from an upgrade at `now`.
    #[must_use]
    pub fn new(version: String, now: Instant) -> Self {
        Self { version, expires_at: now + ANNOUNCE_WINDOW }
    }

    /// The version to announce to a client registering at `now`, if still owed.
    #[must_use]
    pub fn version_for(&self, now: Instant) -> Option<&str> {
        (now < self.expires_at).then_some(self.version.as_str())
    }
}

/// Set once, by an `--upgrade` process, at startup.
static ANNOUNCEMENT: OnceLock<UpgradeAnnouncement> = OnceLock::new();

/// Records that this process came up from an upgrade, so the first clients to
/// reconnect are told the update finished.
pub fn record_upgrade(version: &str) {
    drop(ANNOUNCEMENT.set(UpgradeAnnouncement::new(version.to_owned(), Instant::now())));
}

/// The version still owed to a reconnecting client, if any.
#[must_use]
pub fn pending_version() -> Option<String> {
    ANNOUNCEMENT.get()?.version_for(Instant::now()).map(str::to_owned)
}

/// Staging directories left behind by a predecessor that was replaced mid-install.
///
/// Any `update-*` directory present at startup is orphaned by definition: an
/// update is driven by a live server, and this process has not started one.
#[must_use]
pub fn orphaned_stage_dirs(runtime_entries: &[PathBuf]) -> Vec<PathBuf> {
    runtime_entries
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("update-"))
        })
        .cloned()
        .collect()
}

/// Removes the directories [`orphaned_stage_dirs`] identifies. Best-effort:
/// a failure here must never keep the server from starting.
pub fn reap_orphaned_stages(runtime_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(runtime_dir) else {
        return;
    };
    // Directories only. The Linux updater keeps two flag *files* under the
    // same `update-` prefix in this directory; they are not staging dirs, and
    // trying to remove one as a tree failed with a warning on every upgrade.
    let paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect();

    for stage in orphaned_stage_dirs(&paths) {
        match std::fs::remove_dir_all(&stage) {
            Ok(()) => tracing::info!(path = %stage.display(), "reaped orphaned update staging dir"),
            Err(e) => {
                tracing::warn!(path = %stage.display(), "could not reap update staging dir: {e}");
            }
        }
    }
}

/// Name of the file in the runtime dir through which an `--upgrade` server
/// tells its installer how far the takeover got.
///
/// Must not start with `update-`: [`orphaned_stage_dirs`] claims that prefix.
pub const UPGRADE_STATUS_FILE: &str = "upgrade-status";

/// Count admitted sessions before activation: a shell exiting after restore
/// is not a restoration failure.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RestoreCounts {
    pub restored: usize,
    pub offered: usize,
}

/// How far an `--upgrade` server has got, as the Debian `postinst` reads it.
///
/// The installer used to infer both facts from one `info!` line, so a log
/// level above `info`, a reworded message, or a restore slower than its
/// watchdog all read as "the handoff failed" and it killed the process that
/// held every PTY. The file says the same things independently of logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpgradePhase {
    /// The ACK is about to be sent. The installer must not signal this
    /// process from here on: it cannot tell whether the ACK has left, and a
    /// process stopped after it has is the loss of every session.
    Committing,
    /// The ACK is sent. The old server exits on it, so from here this process
    /// is the only owner of every handed-off session: stopping it loses them.
    Committed,
    /// Sessions are restored and the accept loop is about to start.
    Ready,
    /// Serving the surviving sessions. Keep the ready prefix for older watchdogs.
    Partial(RestoreCounts),
}

impl UpgradePhase {
    /// The word `postinst` matches. Renaming one breaks every installed
    /// package's upgrade path, so these are a compatibility surface.
    const fn word(self) -> &'static str {
        match self {
            Self::Committing => "committing",
            Self::Committed => "committed",
            Self::Ready | Self::Partial(_) => "ready",
        }
    }
}

/// The status file of one `--upgrade` process.
///
/// A value rather than free functions so the order of the three phases can be
/// driven against a scratch directory: the installer's whole decision hangs on
/// that order, and nothing else in the build would notice if a call went
/// missing.
#[derive(Debug)]
pub struct InstallerStatus {
    runtime_dir: PathBuf,
    pid: u32,
    /// Set once this process has acknowledged a handoff.
    acknowledged: AtomicBool,
}

impl InstallerStatus {
    /// A status file for process `pid` in `runtime_dir`.
    #[must_use]
    pub const fn new(runtime_dir: PathBuf, pid: u32) -> Self {
        Self { runtime_dir, pid, acknowledged: AtomicBool::new(false) }
    }

    /// Publishes that the ACK is about to be sent.
    ///
    /// Written before the ACK so that an installer which freezes this process
    /// and finds no marker knows the ACK has not left either: it may then stop
    /// the process without having stopped the owner of the sessions. A failed
    /// ACK after the marker ends in this process exiting, which the installer
    /// reads as a dead successor.
    pub fn committing(&self) -> std::io::Result<()> {
        write_upgrade_status(&self.runtime_dir, UpgradePhase::Committing, self.pid)
    }

    /// Publishes that this process acknowledged the handoff and owns its
    /// sessions.
    ///
    /// Called at the ACK itself, not once the caller has the result back: a
    /// blocking wait for the singleton lock sits between the two, and the
    /// installer retires a predecessor that is holding that lock only once it
    /// reads this.
    pub fn committed(&self) {
        self.acknowledged.store(true, Ordering::Release);
        self.publish(UpgradePhase::Committed);
    }

    /// Publishes that the server which took over a handoff is about to serve.
    /// A no-op for a process that never acknowledged one.
    pub fn serving(&self, counts: RestoreCounts) {
        if !self.acknowledged.load(Ordering::Acquire) {
            return;
        }
        if counts.restored == counts.offered {
            self.publish(UpgradePhase::Ready);
        } else {
            self.publish(UpgradePhase::Partial(counts));
        }
    }

    /// After the ACK we own the sessions and must keep serving even if the
    /// installer can only see the earlier `committing` marker.
    fn publish(&self, phase: UpgradePhase) {
        if let Err(error) = write_upgrade_status(&self.runtime_dir, phase, self.pid) {
            tracing::warn!(%error, phase = phase.word(), "could not publish the upgrade status file");
        }
    }
}

/// This process's status file, beside its IPC socket.
static INSTALLER_STATUS: OnceLock<InstallerStatus> = OnceLock::new();

/// The status file through which this process reports a handoff it receives.
pub fn installer_status() -> &'static InstallerStatus {
    INSTALLER_STATUS.get_or_init(|| {
        let socket = scribe_common::socket::server_socket_path();
        let runtime_dir = socket.parent().map(Path::to_path_buf).unwrap_or_default();
        InstallerStatus::new(runtime_dir, std::process::id())
    })
}

/// Replaces `<runtime_dir>/upgrade-status` with `<phase> <pid>` and, for a
/// partial restore only, ` partial <restored>/<offered>`.
///
/// Written beside the target and renamed over it, so a reader polling the
/// path sees the previous phase or this one and never a partial line.
pub fn write_upgrade_status(
    runtime_dir: &Path,
    phase: UpgradePhase,
    pid: u32,
) -> std::io::Result<()> {
    let path = runtime_dir.join(UPGRADE_STATUS_FILE);
    let temporary = runtime_dir.join(format!(".{UPGRADE_STATUS_FILE}.{pid}.tmp"));
    let line = match phase {
        UpgradePhase::Partial(RestoreCounts { restored, offered }) => {
            format!("ready {pid} partial {restored}/{offered}\n")
        }
        _ => format!("{} {pid}\n", phase.word()),
    };
    let result = std::fs::write(&temporary, line).and_then(|()| std::fs::rename(&temporary, &path));
    if result.is_err() {
        drop(std::fs::remove_file(&temporary));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory standing in for the runtime dir, removed on drop.
    struct RuntimeDir(PathBuf);

    impl RuntimeDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("scribe-upgrade-status-{tag}-{}", std::process::id()));
            drop(std::fs::remove_dir_all(&dir));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn status(&self) -> String {
            std::fs::read_to_string(self.0.join(UPGRADE_STATUS_FILE)).unwrap()
        }
    }

    impl Drop for RuntimeDir {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.0));
        }
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#Announces to a client reconnecting after the handoff]]
    #[test]
    fn announces_to_a_client_reconnecting_after_the_handoff() {
        let start = Instant::now();
        let announcement = UpgradeAnnouncement::new("0.1.5".to_owned(), start);

        assert_eq!(
            announcement.version_for(start + Duration::from_secs(2)),
            Some("0.1.5"),
            "a client reconnecting moments after the handoff is owed the completion"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#Stops announcing once the window closes]]
    #[test]
    fn stops_announcing_once_the_window_closes() {
        let start = Instant::now();
        let announcement = UpgradeAnnouncement::new("0.1.5".to_owned(), start);

        assert_eq!(
            announcement.version_for(start + ANNOUNCE_WINDOW + Duration::from_secs(1)),
            None,
            "a window opened much later never witnessed the upgrade"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#Orphaned staging dirs are identified by prefix]]
    #[test]
    fn orphaned_staging_dirs_are_identified_by_prefix() {
        let entries = vec![
            PathBuf::from("/run/scribe/update-6bcce7cd"),
            PathBuf::from("/run/scribe/server.sock"),
            PathBuf::from("/run/scribe/handoff.sock"),
            PathBuf::from("/run/scribe/update-0de19769"),
            PathBuf::from("/run/scribe/server.lock"),
        ];

        let orphans = orphaned_stage_dirs(&entries);

        assert_eq!(
            orphans,
            vec![
                PathBuf::from("/run/scribe/update-6bcce7cd"),
                PathBuf::from("/run/scribe/update-0de19769"),
            ],
            "only staging dirs are reaped — sockets and lock files must survive"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#Sockets are never reaped]]
    #[test]
    fn sockets_are_never_reaped() {
        let entries = vec![
            PathBuf::from("/run/scribe/server.sock"),
            PathBuf::from("/run/scribe/handoff.sock"),
            PathBuf::from("/run/scribe/settings.sock"),
        ];

        assert!(
            orphaned_stage_dirs(&entries).is_empty(),
            "reaping a live socket would strand every connected client"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#The reaper leaves the updater's flag files alone]]
    #[test]
    fn the_reaper_leaves_the_updaters_flag_files_alone() {
        let dir = RuntimeDir::new("reap");
        let stage = dir.0.join("update-6bcce7cd");
        std::fs::create_dir_all(stage.join("nested")).unwrap();
        let flags =
            ["update-defer-cold-restart", "update-restart-required", "update-takeover-unconfirmed"];
        for flag in flags {
            std::fs::write(dir.0.join(flag), "").unwrap();
        }

        reap_orphaned_stages(&dir.0);

        assert!(!stage.exists(), "an orphaned staging dir is still reaped");
        for flag in flags {
            assert!(dir.0.join(flag).is_file(), "{flag} is the updater's, not a staging dir");
        }
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#The status file names the phase and the owning process]]
    #[test]
    fn the_status_file_names_the_phase_and_the_owning_process() {
        let dir = RuntimeDir::new("phases");

        write_upgrade_status(&dir.0, UpgradePhase::Committed, 4242).unwrap();
        assert_eq!(dir.status(), "committed 4242\n", "postinst reads exactly `<phase> <pid>`");

        write_upgrade_status(&dir.0, UpgradePhase::Ready, 4242).unwrap();
        assert_eq!(
            dir.status(),
            "ready 4242\n",
            "readiness replaces the commit, it does not append to it"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#The phases are published in the order the installer relies on]]
    #[test]
    fn the_phases_are_published_in_the_order_the_installer_relies_on() {
        let dir = RuntimeDir::new("order");
        let status = InstallerStatus::new(dir.0.clone(), 4242);

        status.serving(RestoreCounts::default());
        assert!(
            !dir.0.join(UPGRADE_STATUS_FILE).exists(),
            "a server that acknowledged no handoff says nothing"
        );

        status.committing().unwrap();
        assert_eq!(dir.status(), "committing 4242\n", "before the ACK: do not signal me");
        status.committed();
        assert_eq!(dir.status(), "committed 4242\n", "after the ACK: the old server may go");
        status.serving(RestoreCounts::default());
        assert_eq!(dir.status(), "ready 4242\n");
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#The phases are published in the order the installer relies on]]
    #[test]
    fn a_partial_restore_keeps_the_ready_prefix_and_reports_survivors() {
        let dir = RuntimeDir::new("partial");
        let status = InstallerStatus::new(dir.0.clone(), 4242);
        status.committing().unwrap();
        status.committed();
        status.serving(RestoreCounts { restored: 2, offered: 3 });
        assert_eq!(dir.status(), "ready 4242 partial 2/3\n");
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#An ACK is never on the wire without its marker]]
    #[tokio::test]
    async fn an_ack_is_never_on_the_wire_without_its_marker() {
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;

        let dir = RuntimeDir::new("ack");
        let path = dir.0.join("server.sock");
        let _old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let status = InstallerStatus::new(dir.0.clone(), 4242);
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let status_path = dir.0.join(UPGRADE_STATUS_FILE);

        // What the installer may find the instant the old server has the ACK.
        let old_server = std::thread::spawn(move || {
            let mut ack = [0u8; 3];
            theirs.read_exact(&mut ack).unwrap();
            (ack, std::fs::read_to_string(status_path).unwrap_or_default())
        });
        let (successor, _takeover) =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &status, &path).unwrap();
        let (ack, seen_with_ack) = old_server.join().unwrap();

        assert_eq!(&ack, b"ACK");
        assert!(
            ["committing 4242\n", "committed 4242\n"].contains(&seen_with_ack.as_str()),
            "the ACK was readable while the status file said {seen_with_ack:?}"
        );
        assert_eq!(dir.status(), "committed 4242\n", "the commit is recorded once the ACK is sent");
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        successor.into_std().unwrap().accept().unwrap();
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#An ACK is never on the wire without its marker]]
    #[tokio::test]
    async fn an_unpublishable_marker_aborts_before_socket_takeover_or_ack() {
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;

        let dir = RuntimeDir::new("fail");
        let path = dir.0.join("server.sock");
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let status = InstallerStatus::new(dir.0.clone(), 4242);
        std::fs::create_dir(dir.0.join(UPGRADE_STATUS_FILE)).unwrap();
        let (ours, mut theirs) = std::os::unix::net::UnixStream::pair().unwrap();

        let error =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &status, &path).unwrap_err();
        assert!(error.to_string().contains("pre-ACK"));
        drop(ours);
        assert_eq!(theirs.read(&mut [0; 3]).unwrap(), 0, "no ACK without a marker");
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        old.set_nonblocking(true).unwrap();
        old.accept().unwrap();
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3, "only the lock also remains");
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#An ACK is never on the wire without its marker]]
    #[tokio::test]
    async fn a_competing_or_late_receiver_cannot_replace_the_installers_marker() {
        use std::os::fd::AsRawFd as _;

        let dir = RuntimeDir::new("late");
        let path = dir.0.join("server.sock");
        let current = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let publication = crate::handoff::lock_socket_publication(&path).unwrap();
        write_upgrade_status(&dir.0, UpgradePhase::Committed, 42).unwrap();
        let late = InstallerStatus::new(dir.0.clone(), 7);
        let (ours, sender) = std::os::unix::net::UnixStream::pair().unwrap();

        let error =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &late, &path).unwrap_err();
        assert!(error.to_string().contains("lock handoff publication"));
        assert_eq!(dir.status(), "committed 42\n");

        // Children between fork and exec may still hold both descriptors.
        sender.shutdown(std::net::Shutdown::Both).unwrap();
        publication.unlock().unwrap();
        let disconnected =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &late, &path).unwrap_err();
        assert!(disconnected.to_string().contains("old server gave up"));
        assert_eq!(dir.status(), "committed 42\n");
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        current.set_nonblocking(true).unwrap();
        current.accept().unwrap();
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#A failed ACK never reads as committed]]
    #[tokio::test]
    async fn a_failed_ack_never_reads_as_committed() {
        use std::os::fd::AsRawFd as _;

        let dir = RuntimeDir::new("no-ack");
        let path = dir.0.join("server.sock");
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let status = InstallerStatus::new(dir.0.clone(), 4242);
        let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        // Leave the sender visible to the final peek, but fail the actual ACK.
        ours.shutdown(std::net::Shutdown::Write).unwrap();

        let error =
            crate::handoff::acknowledge_handoff(ours.as_raw_fd(), &status, &path).unwrap_err();
        assert!(error.to_string().contains("sendmsg (ACK)"));
        let _client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        old.set_nonblocking(true).unwrap();
        old.accept().unwrap();
        assert_eq!(
            dir.status(),
            "committing 4242\n",
            "the old server never got an ACK, so nothing may retire it"
        );

        status.serving(RestoreCounts::default());
        assert_eq!(dir.status(), "committing 4242\n", "and this process never claims to serve");
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#A status update leaves nothing but the status file]]
    #[test]
    fn a_status_update_leaves_nothing_but_the_status_file() {
        let dir = RuntimeDir::new("replace");
        // A previous upgrade's leftover must be replaced, not merged with.
        std::fs::write(dir.0.join(UPGRADE_STATUS_FILE), "ready 1\n").unwrap();

        write_upgrade_status(&dir.0, UpgradePhase::Committed, 7).unwrap();

        let names: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![UPGRADE_STATUS_FILE.to_owned()], "the temp file was renamed away");
        assert_eq!(dir.status(), "committed 7\n");
        assert!(
            orphaned_stage_dirs(&[dir.0.join(UPGRADE_STATUS_FILE)]).is_empty(),
            "the staging reaper must never claim the status file"
        );
    }

    // @lat: [[test#Test Harness#Post-upgrade announcement#An unwritable runtime dir is an error, not a panic]]
    #[test]
    fn an_unwritable_runtime_dir_is_an_error_not_a_panic() {
        let dir = RuntimeDir::new("missing");

        assert!(
            write_upgrade_status(&dir.0.join("gone"), UpgradePhase::Ready, 7).is_err(),
            "the caller must be able to distinguish a failed write"
        );
    }
}
