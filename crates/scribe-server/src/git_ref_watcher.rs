use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use notify::{
    Config, Event, EventKind, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher as _,
};
use thiserror::Error;
use tokio::sync::broadcast::{Receiver, Sender};
use tracing::{debug, warn};

const DEBOUNCE: Duration = Duration::from_millis(250);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// How long one `git` invocation may run. Every call made here is a local
/// read that takes milliseconds; one that takes this long is stuck, typically
/// on a stalled network or FUSE mount, and whoever waits on it gets an error
/// back instead of a thread that never returns.
const GIT_DEADLINE: Duration = Duration::from_secs(10);
/// How long a command killed at its deadline is given to actually end before
/// its caller stops waiting for it. A kill normally takes effect at once.
const KILL_GRACE: Duration = Duration::from_millis(500);
/// How long stopping the watcher waits for its worker. An idle worker ends at
/// once; one inside `git` ends when that call does.
const WORKER_STOP_GRACE: Duration = Duration::from_secs(2);

/// How long the worker waits before it takes a repository's baseline again,
/// given how many attempts have failed so far; `None` once it gives up and
/// the repository is released. The first failure is usually a registration
/// that ran out of time on a cold cache, which the next attempt does not.
fn baseline_retry_delay(failures: u32) -> Option<Duration> {
    match failures {
        0 => Some(Duration::ZERO),
        1 => Some(Duration::from_secs(1)),
        2 => Some(Duration::from_secs(5)),
        3 => Some(Duration::from_secs(30)),
        _ => None,
    }
}

/// The configured remote whose tracking ref moved to a local branch tip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteRepository {
    pub remote_name: String,
    pub push_url: String,
}

/// Server-internal gate for the later GitHub Actions polling window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PushDetected {
    pub repository_root: PathBuf,
    pub head_sha: String,
    pub remote_repository: RemoteRepository,
    pub same_oid_generation: bool,
}

#[derive(Debug, Error)]
pub enum GitRefWatchError {
    #[error("failed to run git {operation} in {cwd}")]
    GitSpawn {
        operation: &'static str,
        cwd: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("git {operation} failed in {cwd}: {stderr}")]
    GitFailed { operation: &'static str, cwd: PathBuf, stderr: Box<str> },
    #[error("git {operation} in {cwd} was stopped after {} s without finishing", limit.as_secs())]
    GitTimedOut { operation: &'static str, cwd: PathBuf, limit: Duration },
    #[error("git {operation} returned non-UTF-8 output")]
    GitEncoding {
        operation: &'static str,
        #[source]
        source: std::string::FromUtf8Error,
    },
    #[error("git repository discovery returned incomplete paths for {0}")]
    IncompleteDiscovery(PathBuf),
    #[error("failed to watch {path}")]
    Watch {
        path: PathBuf,
        #[source]
        source: Box<notify::Error>,
    },
    #[error("failed to construct git ref watcher")]
    WatchSetup(#[source] Box<notify::Error>),
    #[error("failed to start git ref watcher worker")]
    WorkerSpawn(#[source] std::io::Error),
}

#[derive(Clone, Debug)]
struct Worktree {
    git_dir: PathBuf,
    last_registration: u64,
}

#[derive(Clone, Debug)]
struct Repository {
    // Keyed by canonical worktree root.
    worktrees: BTreeMap<PathBuf, Worktree>,
    common_dir: PathBuf,
}

impl Repository {
    fn discover(cwd: &Path) -> Result<Option<Self>, GitRefWatchError> {
        let output = execute_git(
            cwd,
            "repository discovery",
            [
                "rev-parse",
                "--show-toplevel",
                "--absolute-git-dir",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        )?;
        if !output.status.success() {
            return Ok(None);
        }
        let output = decode_git_output(cwd, "repository discovery", output)?;
        let mut lines = output.lines();
        let Some(root) = lines.next().filter(|line| !line.is_empty()) else {
            return Err(GitRefWatchError::IncompleteDiscovery(cwd.to_path_buf()));
        };
        let Some(git_dir) = lines.next().filter(|line| !line.is_empty()) else {
            return Err(GitRefWatchError::IncompleteDiscovery(cwd.to_path_buf()));
        };
        let Some(common_dir) = lines.next().filter(|line| !line.is_empty()) else {
            return Err(GitRefWatchError::IncompleteDiscovery(cwd.to_path_buf()));
        };
        Ok(Some(Self::from_resolved_paths(root.into(), git_dir.into(), common_dir.into())))
    }

    fn from_resolved_paths(root: PathBuf, git_dir: PathBuf, common_dir: PathBuf) -> Self {
        let worktree = Worktree { git_dir, last_registration: 0 };
        Self { worktrees: BTreeMap::from([(root, worktree)]), common_dir }
    }
}

struct RemoteMapping {
    name: String,
    push_url: Option<String>,
    fetch_specs: String,
}

impl RemoteMapping {
    // Invert the fetch destination to recover the branch on the remote. Git's
    // for-each-ref patterns alone also match subdirectories of exact names.
    fn source_for(&self, name: &str) -> Option<String> {
        self.fetch_specs.lines().find_map(|spec| {
            let (source, destination) = spec.trim_start_matches('+').split_once(':')?;
            let matched = refspec_match(destination, name)?;
            let source = source.replace('*', matched);
            let excluded = self
                .fetch_specs
                .lines()
                .filter_map(|s| s.strip_prefix('^'))
                .any(|pattern| refspec_match(pattern, &source).is_some());
            (!excluded).then_some(source)
        })
    }
}

fn refspec_match<'a>(pattern: &str, name: &'a str) -> Option<&'a str> {
    pattern.split_once('*').map_or_else(
        || (name == pattern).then_some(""),
        |(prefix, suffix)| name.strip_prefix(prefix)?.strip_suffix(suffix),
    )
}

struct LogicalSnapshot {
    // OID -> local branch ref -> checkout path (empty for unchecked-out branches).
    local_heads: BTreeMap<String, BTreeMap<String, PathBuf>>,
    local_tags: BTreeMap<String, String>,
    refs: BTreeMap<String, String>,
    remotes: Vec<RemoteMapping>,
}

fn logical_snapshot(repository: &Repository) -> Result<LogicalSnapshot, GitRefWatchError> {
    let root = repository
        .worktrees
        .keys()
        .find(|root| root.join(".git").exists())
        .ok_or_else(|| GitRefWatchError::IncompleteDiscovery(repository.common_dir.clone()))?;
    let mut local_heads = BTreeMap::<String, BTreeMap<String, PathBuf>>::new();
    let mut refs = BTreeMap::new();
    let output = git_output(
        root,
        "branch and tracking ref snapshot",
        ["for-each-ref", "--format=%(refname)%00%(objectname)%00%(symref)%00%(worktreepath)"],
    )?;
    for line in output.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(oid), Some(""), Some(path)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if name.starts_with("refs/heads/") {
            local_heads.entry(oid.to_owned()).or_default().insert(name.to_owned(), path.into());
        } else if !name.starts_with("refs/tags/") {
            refs.insert(name.to_owned(), oid.to_owned());
        }
    }
    let tag_output = git_output(
        root,
        "local tag snapshot",
        [
            "for-each-ref",
            "--format=%(refname)%00%(if)%(*objectname)%(then)%(*objectname)%(else)%(objectname)%(end)",
            "refs/tags",
        ],
    )?;
    let local_tags = tag_output
        .lines()
        .filter_map(|line| line.split_once('\0'))
        .map(|(name, oid)| (name.to_owned(), oid.to_owned()))
        .collect();

    let mut remotes = Vec::new();
    let remote_names = git_output(root, "remote list", ["remote"])?;
    for name in remote_names.lines().filter(|name| !name.is_empty()) {
        let key = format!("remote.{name}.fetch");
        let fetch_specs =
            git_optional_output(root, "remote fetch refspecs", ["config", "--get-all", &key])?;
        if fetch_specs.is_empty() {
            continue;
        }
        // A broken remote still counts toward ambiguous ownership. Git's
        // stderr may include credentials, so never log the get-url error.
        let urls = git_output(
            root,
            "remote push URL",
            ["remote", "get-url", "--push", "--all", "--", name],
        )
        .ok();
        let push_url = urls.as_deref().and_then(|urls| {
            urls.lines()
                .next()
                .filter(|url| !url.is_empty() && urls.lines().all(|other| other == *url))
        });
        if push_url.is_none() {
            debug!("could not resolve a unique Git push URL; skipping this remote");
        }
        remotes.push(RemoteMapping {
            name: name.to_owned(),
            push_url: push_url.map(str::to_owned),
            fetch_specs,
        });
    }
    Ok(LogicalSnapshot { local_heads, local_tags, refs, remotes })
}

fn push_root<'a>(
    repository: &'a Repository,
    branches: &'a BTreeMap<String, PathBuf>,
    source: Option<&str>,
) -> Option<&'a PathBuf> {
    if let Some(root) = source.and_then(|name| branches.get(name))
        && !root.as_os_str().is_empty()
    {
        return repository.worktrees.contains_key(root).then_some(root);
    }
    let mut observed = branches.values().filter(|root| repository.worktrees.contains_key(*root));
    if let Some(root) = observed.next() {
        return observed.next().is_none().then_some(root);
    }
    // An explicit push of an unchecked-out branch has no checkout to identify it.
    if repository.worktrees.len() == 1 && branches.values().all(|path| path.as_os_str().is_empty())
    {
        return repository.worktrees.keys().next();
    }
    None
}

fn detect_pushes(
    repository: &Repository,
    before: &LogicalSnapshot,
    after: &LogicalSnapshot,
    changed_paths: Option<&BTreeSet<PathBuf>>,
) -> Vec<PushDetected> {
    let loose_paths = changed_paths.filter(|paths| {
        !paths.contains(&repository.common_dir.join("packed-refs"))
            && !paths.iter().any(|path| path.starts_with(repository.common_dir.join("reftable")))
    });
    let touched = |name: &str| {
        loose_paths.is_some_and(|paths| paths.contains(&repository.common_dir.join(name)))
    };
    let mut pushes = BTreeMap::new();
    let mut emit =
        |remote: &RemoteMapping, oid: &String, source: Option<&str>, same_oid_generation| {
            let Some(push_url) = &remote.push_url else { return };
            let Some(branches) = after.local_heads.get(oid) else { return };
            let Some(root) = push_root(repository, branches, source) else { return };
            pushes.entry((remote.name.clone(), oid.clone(), root.clone())).or_insert_with(|| {
                PushDetected {
                    repository_root: root.clone(),
                    head_sha: oid.clone(),
                    remote_repository: RemoteRepository {
                        remote_name: remote.name.clone(),
                        push_url: push_url.clone(),
                    },
                    same_oid_generation,
                }
            });
        };
    for (name, oid) in &after.refs {
        let unchanged = before.refs.get(name) == Some(oid);
        if unchanged && !touched(name) {
            continue;
        }
        let mut owners =
            after.remotes.iter().filter_map(|remote| Some((remote, remote.source_for(name)?)));
        if let Some((remote, source)) = owners.next()
            && owners.next().is_none()
        {
            emit(remote, oid, Some(&source), unchanged);
        }
    }
    // A local tag carries no destination. Multiple matching refs on one remote
    // are fine, but a fork and upstream sharing a tip are not distinguishable.
    for (name, oid) in &after.local_tags {
        if !touched(name) {
            continue;
        }
        let mut owners = after.remotes.iter().filter(|remote| {
            after
                .refs
                .iter()
                .any(|(tracking, tip)| tip == oid && remote.source_for(tracking).is_some())
        });
        if let Some(remote) = owners.next()
            && owners.next().is_none()
        {
            emit(remote, oid, None, true);
        }
    }
    pushes.into_values().collect()
}

fn watch_paths(repository: &Repository, native: bool) -> Vec<(PathBuf, RecursiveMode)> {
    let mut paths = BTreeMap::new();
    if native {
        paths.extend(
            repository
                .worktrees
                .values()
                .map(|tree| (tree.git_dir.clone(), RecursiveMode::NonRecursive)),
        );
        paths.insert(repository.common_dir.clone(), RecursiveMode::NonRecursive);
    } else {
        // Content polling the parent would also hash each worktree's index.
        let packed = repository.common_dir.join("packed-refs");
        if packed.is_file() {
            paths.insert(packed, RecursiveMode::NonRecursive);
        }
    }
    let refs = repository.common_dir.join("refs");
    if refs.is_dir() {
        paths.insert(refs, RecursiveMode::Recursive);
    }
    let reftable = repository.common_dir.join("reftable");
    if reftable.is_dir() {
        paths.insert(reftable, RecursiveMode::NonRecursive);
    }
    paths.into_iter().collect()
}

enum WorkerEvent {
    Changed {
        repository: PathBuf,
        paths: Vec<PathBuf>,
    },
    /// A registration could not take this repository's baseline; the worker
    /// is to take it.
    Baseline {
        repository: PathBuf,
    },
    Fallback {
        repository: PathBuf,
        reason: String,
    },
    Stop,
}

enum WatchHandle {
    Native(RecommendedWatcher),
    Poll(PollWatcher),
}

struct WatchBackend {
    handle: WatchHandle,
    paths: BTreeMap<PathBuf, RecursiveMode>,
}

impl WatchBackend {
    fn native(
        repository: &Repository,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<Self, GitRefWatchError> {
        let key = repository.common_dir.clone();
        let mut watcher = RecommendedWatcher::new(
            notify_handler(key, worker.clone()),
            Config::default().with_follow_symlinks(false),
        )
        .map_err(|source| GitRefWatchError::WatchSetup(Box::new(source)))?;
        let paths = watch_paths(repository, true);
        add_paths(&mut watcher, &paths)?;
        Ok(Self { handle: WatchHandle::Native(watcher), paths: paths.into_iter().collect() })
    }

    fn poll(
        repository: &Repository,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<Self, GitRefWatchError> {
        let key = repository.common_dir.clone();
        // PollWatcher compares mtimes at second resolution, so rapid pushes
        // can otherwise replace a ref without changing its observed timestamp.
        let config = Config::default()
            .with_poll_interval(POLL_INTERVAL)
            .with_follow_symlinks(false)
            .with_compare_contents(true);
        let mut watcher = PollWatcher::new(notify_handler(key, worker.clone()), config)
            .map_err(|source| GitRefWatchError::WatchSetup(Box::new(source)))?;
        let paths = watch_paths(repository, false);
        add_paths(&mut watcher, &paths)?;
        Ok(Self { handle: WatchHandle::Poll(watcher), paths: paths.into_iter().collect() })
    }

    fn is_native(&self) -> bool {
        matches!(self.handle, WatchHandle::Native(_))
    }

    fn unwatch(&mut self, path: &Path) {
        let WatchHandle::Native(watcher) = &mut self.handle else { return };
        self.paths.remove(path);
        if let Err(error) = watcher.unwatch(path) {
            debug!(%error, path = %path.display(), "git dir watch already gone");
        }
    }

    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> Result<(), GitRefWatchError> {
        let result = match &mut self.handle {
            WatchHandle::Native(watcher) => watcher.watch(path, mode),
            WatchHandle::Poll(watcher) => watcher.watch(path, mode),
        };
        result.map_err(|source| GitRefWatchError::Watch {
            path: path.to_path_buf(),
            source: Box::new(source),
        })?;
        self.paths.insert(path.to_path_buf(), mode);
        Ok(())
    }
}

fn notify_handler(
    repository: PathBuf,
    worker: std::sync::mpsc::Sender<WorkerEvent>,
) -> impl FnMut(notify::Result<Event>) + Send + 'static {
    move |result| {
        let message = match result {
            Ok(event) if event.need_rescan() => WorkerEvent::Fallback {
                repository: repository.clone(),
                reason: String::from("native watcher requested a full rescan"),
            },
            // Git's own snapshot reads generate Linux OPEN events. Even an
            // empty Changed message would schedule the next snapshot forever.
            Ok(event) if event.kind.is_access() => return,
            Ok(event) => {
                let mut paths = event.paths;
                paths.retain(|path| {
                    path.starts_with(repository.join("refs"))
                        || path.starts_with(repository.join("reftable"))
                        || path == &repository.join("packed-refs")
                        || matches!(
                            path.file_name().and_then(OsStr::to_str),
                            Some("HEAD" | "config" | "config.worktree")
                        )
                });
                if paths.is_empty() {
                    return;
                }
                if !matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                ) {
                    paths.clear();
                }
                WorkerEvent::Changed { repository: repository.clone(), paths }
            }
            Err(error) => {
                WorkerEvent::Fallback { repository: repository.clone(), reason: error.to_string() }
            }
        };
        drop(worker.send(message));
    }
}

fn add_paths<W: notify::Watcher>(
    watcher: &mut W,
    paths: &[(PathBuf, RecursiveMode)],
) -> Result<(), GitRefWatchError> {
    for (path, mode) in paths {
        watcher.watch(path, *mode).map_err(|source| GitRefWatchError::Watch {
            path: path.clone(),
            source: Box::new(source),
        })?;
    }
    Ok(())
}

struct WatchedRepository {
    repository: Repository,
    /// The refs as of the last look. `None` from registration until the
    /// baseline, which is taken with the repository map released, is in.
    snapshot: Option<LogicalSnapshot>,
    /// How many times the baseline could not be taken. Zero with no snapshot
    /// means the registration that entered the repository is still taking
    /// it; above zero, the worker is retrying it.
    baseline_failures: u32,
    backend: WatchBackend,
    /// Tells this registration from an earlier one of the same repository, so
    /// a snapshot taken for one is never installed into the other.
    registration: u64,
}

/// What a rescan snapshots once the repository map is released.
struct RescanPlan {
    repository: Repository,
    registration: u64,
}

impl WatchedRepository {
    /// Install the watches for a repository seen for the first time. The
    /// baseline follows in [`GitRefWatcher::install_baseline`]: watches first,
    /// baseline second, so registration has no blind spot.
    fn register(
        repository: Repository,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
        registration: u64,
    ) -> Result<Self, GitRefWatchError> {
        let backend = match WatchBackend::native(&repository, worker) {
            Ok(backend) => backend,
            Err(error) => {
                warn!(%error, repository = %repository.common_dir.display(), "native git ref watcher unavailable; using polling fallback");
                WatchBackend::poll(&repository, worker)?
            }
        };
        Ok(Self { repository, snapshot: None, baseline_failures: 0, backend, registration })
    }

    fn retain_roots(&mut self, roots: &BTreeSet<PathBuf>, cutoff: u64) -> bool {
        self.repository.worktrees.retain(|root, tree| {
            let keep = tree.last_registration >= cutoff || roots.contains(root);
            if !keep && tree.git_dir != self.repository.common_dir {
                self.backend.unwatch(&tree.git_dir);
            }
            keep
        });
        !self.repository.worktrees.is_empty()
    }

    fn ensure_paths(
        &mut self,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<(), GitRefWatchError> {
        let missing: Vec<_> = watch_paths(&self.repository, self.backend.is_native())
            .into_iter()
            .filter(|(path, _)| !self.backend.paths.contains_key(path))
            .collect();
        for (path, mode) in missing {
            if let Err(error) = self.backend.watch(&path, mode) {
                return self.recover_watch_error(error, worker);
            }
        }
        Ok(())
    }

    fn recover_watch_error(
        &mut self,
        error: GitRefWatchError,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<(), GitRefWatchError> {
        if !self.backend.is_native() {
            return Err(error);
        }
        warn!(%error, repository = %self.repository.common_dir.display(), "native git ref watcher failed; using polling fallback");
        self.backend = WatchBackend::poll(&self.repository, worker)?;
        Ok(())
    }

    fn use_polling(
        &mut self,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<(), GitRefWatchError> {
        if self.backend.is_native() {
            self.backend = WatchBackend::poll(&self.repository, worker)?;
        }
        Ok(())
    }

    /// First half of a rescan, under the repository map: make sure every path
    /// is watched and say what to snapshot. `None` while a registration is
    /// still taking the baseline; the change is looked at again once it is in.
    /// A baseline that registration failed to take is the worker's to retry,
    /// and is planned like any rescan.
    fn begin_rescan(
        &mut self,
        worker: &std::sync::mpsc::Sender<WorkerEvent>,
    ) -> Result<Option<RescanPlan>, GitRefWatchError> {
        if self.snapshot.is_none() && self.baseline_failures == 0 {
            return Ok(None);
        }
        self.ensure_paths(worker)?;
        Ok(Some(RescanPlan {
            repository: self.repository.clone(),
            registration: self.registration,
        }))
    }

    /// Second half, under the repository map again: report what moved between
    /// the last look and `next`, and keep `next` as the last look. When `next`
    /// is the baseline, taken late by the worker, it is compared with itself:
    /// the refs touched since the watches went in are what it reports, as for
    /// a change made while a registration was taking the baseline.
    fn finish_rescan(
        &mut self,
        next: LogicalSnapshot,
        changed_paths: Option<&BTreeSet<PathBuf>>,
    ) -> Vec<PushDetected> {
        let before = self.snapshot.as_ref().unwrap_or(&next);
        let events = detect_pushes(&self.repository, before, &next, changed_paths);
        self.snapshot = Some(next);
        self.baseline_failures = 0;
        events
    }

    /// A snapshot could not be taken. For a repository that has a baseline
    /// that is the end of this rescan. For one that does not, the failure is
    /// counted and the answer is when to try again, or to give up.
    fn snapshot_failed(&mut self) -> FailedSnapshot {
        if self.snapshot.is_some() {
            return FailedSnapshot::OfAWatchedRepository;
        }
        self.baseline_failures = self.baseline_failures.saturating_add(1);
        baseline_retry_delay(self.baseline_failures)
            .map_or(FailedSnapshot::LastBaselineAttempt, FailedSnapshot::RetryBaseline)
    }
}

/// What a snapshot that could not be taken means for its repository.
enum FailedSnapshot {
    /// The repository has a baseline; one rescan is lost.
    OfAWatchedRepository,
    /// It has none yet: try again after this long.
    RetryBaseline(Duration),
    /// It has none and never got one.
    LastBaselineAttempt,
}

/// What one due rescan came to.
enum Rescan {
    Events(Vec<PushDetected>),
    /// Not answerable yet: the repository's baseline is still being taken, or
    /// it was registered afresh while Git ran. Looked at again shortly.
    Later,
    /// The repository has no baseline yet and taking it failed again. Tried
    /// once more after this long.
    RetryBaseline(Duration),
    Unregistered,
}

/// Rescan `key`, holding the repository map only before and after Git runs:
/// a registration, the sweep and a stop must never queue behind a `git`
/// subprocess.
fn rescan(
    repositories: &RepositoryMap,
    worker: &std::sync::mpsc::Sender<WorkerEvent>,
    key: &Path,
    changed_paths: Option<&BTreeSet<PathBuf>>,
) -> Result<Rescan, GitRefWatchError> {
    let plan = match lock_repositories(repositories).get_mut(key) {
        Some(watched) => watched.begin_rescan(worker)?,
        None => return Ok(Rescan::Unregistered),
    };
    let Some(plan) = plan else {
        return Ok(Rescan::Later);
    };
    let snapshot = logical_snapshot(&plan.repository);
    let mut repositories = lock_repositories(repositories);
    let entered = repositories.contains_key(key);
    let Some(watched) =
        repositories.get_mut(key).filter(|entry| entry.registration == plan.registration)
    else {
        // Released, or released and registered again, while Git ran. A new
        // registration has its own baseline, which this snapshot may predate.
        return match snapshot {
            Err(error) => Err(error),
            Ok(_) if entered => Ok(Rescan::Later),
            Ok(_) => Ok(Rescan::Unregistered),
        };
    };
    let error = match snapshot {
        Ok(next) => return Ok(Rescan::Events(watched.finish_rescan(next, changed_paths))),
        Err(error) => error,
    };
    match watched.snapshot_failed() {
        FailedSnapshot::RetryBaseline(delay) => Ok(Rescan::RetryBaseline(delay)),
        // No baseline after every retry: release it, as a registration that
        // fails outright does. The next session there registers anew.
        FailedSnapshot::LastBaselineAttempt => {
            repositories.remove(key);
            Err(error)
        }
        FailedSnapshot::OfAWatchedRepository => Err(error),
    }
}

type RepositoryMap = Arc<Mutex<HashMap<PathBuf, WatchedRepository>>>;

/// Owns Git ref-state watchers. Construction is absent when the feature is off.
///
/// The repository map is held for bookkeeping only, never across a `git`
/// subprocess: discovery, the baseline and every rescan snapshot run with it
/// released.
pub struct GitRefWatcher {
    repositories: RepositoryMap,
    registrations: AtomicU64,
    sweeping: AtomicBool,
    worker_tx: std::sync::mpsc::Sender<WorkerEvent>,
    worker: Option<JoinHandle<()>>,
    /// Disconnects when the worker thread ends, however it ends. Behind a
    /// mutex only because a receiver cannot be shared between threads.
    worker_done: Mutex<std::sync::mpsc::Receiver<()>>,
}

/// What entering a discovered repository into the map found.
enum Registered {
    /// Already watched; `grew` says whether this added a worktree.
    Known { grew: bool },
    /// Newly entered, watches installed, baseline still to be taken.
    New(PendingBaseline),
}

/// A repository entered into the map whose baseline snapshot is outstanding.
struct PendingBaseline {
    repository: Repository,
    registration: u64,
}

pub type PushEventReceiver = Receiver<PushDetected>;
pub type StartedGitRefWatcher = (GitRefWatcher, PushEventReceiver);

struct RunningGitRefWatcher {
    /// Shared so a caller can clone it out and release `running` before it
    /// runs Git or waits for the repository map.
    watcher: Arc<GitRefWatcher>,
    events: Option<PushEventReceiver>,
}

/// Server-owned live enable/disable handle for Git ref watching.
///
/// `running` is only ever held for a field read or a swap, never across a
/// `git` subprocess or the repository map, because async code asks
/// [`is_running`](Self::is_running) and takes the event receiver on Tokio
/// workers.
// @lat: [[server#Sessions#Git Push Detection]]
pub struct GitRefWatcherControl {
    running: Mutex<Option<RunningGitRefWatcher>>,
    changes: tokio::sync::watch::Sender<u64>,
}

impl GitRefWatcherControl {
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        let (changes, _) = tokio::sync::watch::channel(0);
        Self { running: Mutex::new(Self::start(enabled)), changes }
    }

    /// Reconcile the live watcher with the setting and report whether it changed.
    pub fn set_enabled(&self, enabled: bool) -> bool {
        let previous = {
            let mut running = self.lock();
            if enabled == running.is_some() {
                return false;
            }
            std::mem::replace(&mut *running, Self::start(enabled))
        };
        // Stopping a watcher waits for its worker, which may be inside a `git`
        // subprocess, for at most `WORKER_STOP_GRACE`. That wait happens here,
        // with `running` released.
        drop(previous);
        self.changes.send_modify(|generation| *generation = generation.wrapping_add(1));
        true
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.lock().is_some()
    }

    /// Discover a session CWD only while the live setting is enabled.
    pub fn watch_cwd(&self, cwd: &Path) -> Result<bool, GitRefWatchError> {
        self.watcher().map_or(Ok(false), |watcher| watcher.watch_cwd(cwd))
    }

    /// Drop watches no longer covered by a session. Run on the blocking pool;
    /// this canonicalizes paths but never invokes Git.
    ///
    /// Take the registration cutoff before asking for session paths: a root
    /// registered or revisited after that point may be missing from the list.
    /// The paths are resolved with the repository map released. Resolving
    /// one touches the filesystem, and on a mount that has stopped answering
    /// it does not return; done under the map, that parked every registration
    /// and rescan behind the sweep. A sweep that is still resolving when the
    /// next one is due makes that one a no-op, so a dead mount parks one
    /// blocking thread and not one more every half minute.
    pub fn retain_cwds(&self, session_cwds: impl FnOnce() -> Vec<PathBuf>) {
        let Some(watcher) = self.watcher() else { return };
        if watcher.sweeping.swap(true, Ordering::Acquire) {
            debug!("the previous git watch sweep is still resolving paths; skipping this one");
            return;
        }
        let cutoff = watcher.registrations.load(Ordering::Relaxed);
        if lock_repositories(&watcher.repositories).is_empty() {
            watcher.sweeping.store(false, Ordering::Release);
            return;
        }
        // A stalled mount must not keep a disabled watcher and its worker alive.
        let weak = Arc::downgrade(&watcher);
        drop(watcher);
        let resolved: Vec<_> =
            session_cwds().into_iter().filter_map(|cwd| cwd.canonicalize().ok()).collect();
        if let Some(active) = weak.upgrade() {
            active.retain_resolved(&resolved, cutoff);
            active.sweeping.store(false, Ordering::Release);
        }
    }

    /// Transfer the internal push stream to its single server-side consumer.
    pub fn take_event_receiver(&self) -> Option<PushEventReceiver> {
        self.lock().as_mut().and_then(|running| running.events.take())
    }

    /// Subscribe to live enable/disable transitions so the tracker can drop or
    /// reacquire the single-consumer push stream without polling.
    pub fn subscribe_changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    fn start(enabled: bool) -> Option<RunningGitRefWatcher> {
        match GitRefWatcher::start(enabled) {
            Ok(Some((watcher, events))) => {
                Some(RunningGitRefWatcher { watcher: Arc::new(watcher), events: Some(events) })
            }
            Ok(None) => None,
            Err(error) => {
                warn!(%error, "Git ref watcher could not start; local push detection disabled");
                None
            }
        }
    }

    /// The live watcher, cloned out so `running` is released before the
    /// caller runs Git or waits for the repository map. A watcher stopped in
    /// the meantime is torn down once the last such caller lets go of it.
    fn watcher(&self) -> Option<Arc<GitRefWatcher>> {
        self.lock().as_ref().map(|running| Arc::clone(&running.watcher))
    }

    fn lock(&self) -> MutexGuard<'_, Option<RunningGitRefWatcher>> {
        self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl GitRefWatcher {
    /// Start the detector only when `enabled`; `false` allocates no watcher or worker.
    pub fn start(enabled: bool) -> Result<Option<StartedGitRefWatcher>, GitRefWatchError> {
        if !enabled {
            return Ok(None);
        }
        let repositories = RepositoryMap::default();
        let (worker_tx, worker_rx) = std::sync::mpsc::channel();
        let (push_tx, push_rx) = tokio::sync::broadcast::channel(16);
        let worker_repositories = Arc::clone(&repositories);
        let worker_sender = worker_tx.clone();
        let (ended, worker_done) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name(String::from("scribe-git-ref-watcher"))
            .spawn(move || {
                // Held to the end of the thread, so its drop is the signal.
                let _ended = ended;
                worker_loop(&worker_rx, &worker_sender, &worker_repositories, &push_tx);
            })
            .map_err(GitRefWatchError::WorkerSpawn)?;
        let watcher = Self {
            repositories,
            registrations: AtomicU64::new(0),
            sweeping: AtomicBool::new(false),
            worker_tx,
            worker: Some(worker),
            worker_done: Mutex::new(worker_done),
        };
        Ok(Some((watcher, push_rx)))
    }

    /// Discover and watch the repository containing a session CWD.
    pub fn watch_cwd(&self, cwd: &Path) -> Result<bool, GitRefWatchError> {
        let Some(repository) = Repository::discover(cwd)? else {
            return Ok(false);
        };
        match self.register(repository)? {
            Registered::Known { grew } => Ok(grew),
            Registered::New(pending) => self.install_baseline(&pending).map(|()| true),
        }
    }

    /// Prune worktrees not covered by a resolved session path or a registration
    /// since the cutoff. No session path lookup runs under the repository map.
    fn retain_resolved(&self, cwds: &[PathBuf], cutoff: u64) {
        let mut repositories = lock_repositories(&self.repositories);
        let roots: BTreeSet<_> = repositories
            .values()
            .flat_map(|watched| watched.repository.worktrees.keys().map(PathBuf::as_path))
            .collect();
        let retained = cwds
            .iter()
            .filter_map(|cwd| {
                cwd.ancestors().find(|ancestor| roots.contains(*ancestor)).map(Path::to_path_buf)
            })
            .collect();
        repositories.retain(|_, watched| watched.retain_roots(&retained, cutoff));
    }

    /// Under the repository map, without Git: add the worktree to a repository
    /// already watched, or install the watches for a new one and enter it with
    /// its baseline outstanding. Entering it first is what keeps a ref change
    /// made while the baseline is taken: the worker finds the repository,
    /// sees the baseline is not in, and looks again once it is.
    fn register(&self, mut repository: Repository) -> Result<Registered, GitRefWatchError> {
        let key = repository.common_dir.clone();
        let mut repositories = lock_repositories(&self.repositories);
        let registration = self.registrations.fetch_add(1, Ordering::Relaxed);
        for tree in repository.worktrees.values_mut() {
            tree.last_registration = registration;
        }
        if let Some(watched) = repositories.get_mut(&key) {
            let count = watched.repository.worktrees.len();
            watched.repository.worktrees.extend(repository.worktrees);
            watched.ensure_paths(&self.worker_tx)?;
            return Ok(Registered::Known { grew: count != watched.repository.worktrees.len() });
        }
        let watched =
            WatchedRepository::register(repository.clone(), &self.worker_tx, registration)?;
        repositories.insert(key, watched);
        Ok(Registered::New(PendingBaseline { repository, registration }))
    }

    /// With the repository map released: take the baseline of a repository
    /// [`register`](Self::register) just entered, then install it.
    ///
    /// A baseline that cannot be taken does not remove the entry. Other
    /// sessions in the same repository may have registered against it while
    /// Git ran and been told it is watched; removing it left the repository
    /// unwatched until one of them changed directory. The entry is handed to
    /// the worker, which takes the baseline itself after a pause, a few times
    /// before giving up ([`baseline_retry_delay`]). This caller is still told
    /// of the failure.
    fn install_baseline(&self, pending: &PendingBaseline) -> Result<(), GitRefWatchError> {
        let baseline = logical_snapshot(&pending.repository);
        let key = &pending.repository.common_dir;
        let mut repositories = lock_repositories(&self.repositories);
        // Released by the sweep, or released and registered again, while Git
        // ran: then there is nothing of this registration left to finish.
        let Some(watched) =
            repositories.get_mut(key).filter(|entry| entry.registration == pending.registration)
        else {
            return baseline.map(|_| ());
        };
        match baseline {
            Ok(snapshot) => {
                watched.snapshot = Some(snapshot);
                Ok(())
            }
            Err(error) => {
                watched.baseline_failures = 1;
                drop(repositories);
                drop(self.worker_tx.send(WorkerEvent::Baseline { repository: key.clone() }));
                Err(error)
            }
        }
    }
}

impl Drop for GitRefWatcher {
    fn drop(&mut self) {
        lock_repositories(&self.repositories).clear();
        drop(self.worker_tx.send(WorkerEvent::Stop));
        let Some(worker) = self.worker.take() else { return };
        let done = self.worker_done.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        match join_within(worker, done, WORKER_STOP_GRACE) {
            WorkerStop::Ended => {}
            WorkerStop::Panicked => warn!("git ref watcher worker panicked during shutdown"),
            WorkerStop::LeftRunning => {
                warn!("git ref watcher worker is still inside git; leaving it to finish alone");
            }
        }
    }
}

/// How stopping a worker thread went.
#[derive(Debug, PartialEq, Eq)]
enum WorkerStop {
    Ended,
    Panicked,
    /// It had not ended within the grace period and was let go. It holds
    /// nothing the stop needs: the repository map is already empty, so what
    /// it is doing comes to nothing, and it ends at its next look for work.
    LeftRunning,
}

/// Join `worker` if it ends within `grace`, as `done` disconnecting says it
/// has; otherwise leave it running. Stopping the watcher runs under a config
/// reload, which must not wait on a worker inside a `git` that cannot be
/// killed yet.
fn join_within(
    worker: JoinHandle<()>,
    done: &std::sync::mpsc::Receiver<()>,
    grace: Duration,
) -> WorkerStop {
    if matches!(done.recv_timeout(grace), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
        return WorkerStop::LeftRunning;
    }
    if worker.join().is_err() { WorkerStop::Panicked } else { WorkerStop::Ended }
}

fn lock_repositories(
    repositories: &RepositoryMap,
) -> MutexGuard<'_, HashMap<PathBuf, WatchedRepository>> {
    repositories.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn worker_loop(
    receiver: &std::sync::mpsc::Receiver<WorkerEvent>,
    worker: &std::sync::mpsc::Sender<WorkerEvent>,
    repositories: &RepositoryMap,
    pushes: &Sender<PushDetected>,
) {
    let mut pending = HashMap::<PathBuf, (Instant, Option<BTreeSet<PathBuf>>)>::new();
    loop {
        let message = pending.values().map(|(deadline, _)| deadline).min().map_or_else(
            || receiver.recv().ok(),
            |deadline| match receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(message) => Some(message),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Some(WorkerEvent::Stop),
            },
        );
        match message {
            Some(WorkerEvent::Changed { repository, paths }) => {
                let deadline = Instant::now() + DEBOUNCE;
                let entry =
                    pending.entry(repository).or_insert_with(|| (deadline, Some(BTreeSet::new())));
                entry.0 = deadline;
                if let Some(changed_paths) = &mut entry.1 {
                    changed_paths.extend(paths);
                }
            }
            Some(WorkerEvent::Baseline { repository }) => {
                let retry = Instant::now() + baseline_retry_delay(1).unwrap_or(DEBOUNCE);
                // Paths already gathered for it are kept: they are what the
                // late baseline reports.
                pending.entry(repository).or_insert_with(|| (retry, Some(BTreeSet::new()))).0 =
                    retry;
            }
            Some(WorkerEvent::Fallback { repository, reason }) => {
                let mut repositories = lock_repositories(repositories);
                let Some(watched) =
                    repositories.get_mut(&repository).filter(|entry| entry.backend.is_native())
                else {
                    continue;
                };
                warn!(repository = %repository.display(), %reason, "git ref watcher overflow or error; switching to polling fallback");
                if let Err(error) = watched.use_polling(worker) {
                    warn!(repository = %repository.display(), %error, "git ref polling fallback failed");
                }
                pending.insert(repository, (Instant::now() + DEBOUNCE, None));
            }
            Some(WorkerEvent::Stop) => return,
            None => {}
        }

        let now = Instant::now();
        let due: Vec<_> = pending
            .iter()
            .filter_map(|(repository, (deadline, _))| {
                (*deadline <= now).then_some(repository.clone())
            })
            .collect();
        for repository in due {
            let changed_paths = pending.remove(&repository).and_then(|(_, paths)| paths);
            match rescan(repositories, worker, &repository, changed_paths.as_ref()) {
                Ok(Rescan::Events(events)) => {
                    send_push_events(pushes, events);
                }
                Ok(Rescan::Later) => {
                    pending.insert(repository, (Instant::now() + DEBOUNCE, changed_paths));
                }
                Ok(Rescan::RetryBaseline(delay)) => {
                    debug!(repository = %repository.display(), ?delay, "git ref baseline failed again; retrying");
                    pending.insert(repository, (Instant::now() + delay, changed_paths));
                }
                Err(error) => {
                    warn!(repository = %repository.display(), %error, "git ref rescan failed");
                }
                Ok(Rescan::Unregistered) => {
                    debug!(repository = %repository.display(), "git ref event for unregistered repository");
                }
            }
        }
    }
}

fn send_push_events(pushes: &Sender<PushDetected>, events: Vec<PushDetected>) {
    for event in events {
        drop(pushes.send(event));
    }
}

fn git_output<I, S>(
    cwd: &Path,
    operation: &'static str,
    args: I,
) -> Result<String, GitRefWatchError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    decode_git_output(cwd, operation, execute_git(cwd, operation, args)?)
}

fn git_optional_output<I, S>(
    cwd: &Path,
    operation: &'static str,
    args: I,
) -> Result<String, GitRefWatchError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = execute_git(cwd, operation, args)?;
    if output.status.code() == Some(1) {
        return Ok(String::new());
    }
    decode_git_output(cwd, operation, output)
}

fn execute_git<I, S>(
    cwd: &Path,
    operation: &'static str,
    args: I,
) -> Result<Output, GitRefWatchError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = git_command();
    command.arg("-C").arg(cwd).args(args);
    match output_within(command, GIT_DEADLINE) {
        Ok(Some(output)) => Ok(output),
        Ok(None) => Err(GitRefWatchError::GitTimedOut {
            operation,
            cwd: cwd.to_path_buf(),
            limit: GIT_DEADLINE,
        }),
        Err(source) => {
            Err(GitRefWatchError::GitSpawn { operation, cwd: cwd.to_path_buf(), source })
        }
    }
}

/// `Command::output` with a deadline: the command's output, or `None` when it
/// was still running after `limit` and has been killed. The command runs in
/// its own process group, so the kill also ends anything it started.
fn output_within(mut command: Command, limit: Duration) -> std::io::Result<Option<Output>> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn()?;
    let collected = collect_output(&mut child, Instant::now() + limit);
    if !matches!(collected, Ok(Some(_))) {
        end_overdue(child, KILL_GRACE);
    }
    collected
}

/// Read both pipes to their end and then the exit status, giving up with
/// `None` at `deadline`. The pipes are read on their own threads so that this
/// one is free to keep the time, and a full pipe cannot wedge the command.
fn collect_output(child: &mut Child, deadline: Instant) -> std::io::Result<Option<Output>> {
    let stdout = read_pipe(child.stdout.take())?;
    let stderr = read_pipe(child.stderr.take())?;
    let remaining = || deadline.saturating_duration_since(Instant::now());
    let Ok(stdout) = stdout.recv_timeout(remaining()) else {
        return Ok(None);
    };
    let Ok(stderr) = stderr.recv_timeout(remaining()) else {
        return Ok(None);
    };
    // Both pipes are closed, so the command is on its way out; its status
    // follows within microseconds unless it closed them and kept running.
    let mut pause = Duration::from_micros(100);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(pause);
        pause = pause.saturating_mul(2).min(Duration::from_millis(20));
    };
    Ok(Some(Output { status, stdout: stdout?, stderr: stderr? }))
}

/// Read `pipe` to its end on a thread of its own and hand the bytes back
/// through the returned channel.
fn read_pipe<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> std::io::Result<std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let Some(mut pipe) = pipe else {
        drop(sender.send(Ok(Vec::new())));
        return Ok(receiver);
    };
    std::thread::Builder::new().name(String::from("scribe-git-output")).spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.read_to_end(&mut bytes).map(|_| bytes);
        drop(sender.send(read));
    })?;
    Ok(receiver)
}

/// What ending an overdue command needs of it. The real one is a [`Child`];
/// a test supplies one that cannot be killed.
trait Overdue: Send + 'static {
    /// Kill the command and everything in its process group.
    fn kill_group(&mut self);
    /// Whether it has not ended yet. Reaps it when it has.
    fn still_running(&mut self) -> bool;
    /// Block until it has ended, and reap it.
    fn wait_for_end(&mut self);
}

impl Overdue for Child {
    fn kill_group(&mut self) {
        // Only while the child is unreaped is its id certain to still be its own.
        #[cfg(unix)]
        if matches!(self.try_wait(), Ok(None))
            && let Ok(pid) = i32::try_from(self.id())
            && let Err(error) = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(-pid),
                nix::sys::signal::Signal::SIGKILL,
            )
        {
            debug!(%error, "git process group was already gone");
        }
        drop(self.kill());
    }

    fn still_running(&mut self) -> bool {
        matches!(self.try_wait(), Ok(None))
    }

    fn wait_for_end(&mut self) {
        drop(self.wait());
    }
}

/// End a command that ran out of time, without waiting on it for longer than
/// `grace`.
///
/// A kill is not always immediate. A process blocked in a filesystem request
/// the kernel cannot interrupt (a FUSE mount whose daemon has taken the
/// request and stopped answering, which is what a dropped network does to
/// sshfs) stays alive, unkillable, until that request is answered. Waiting
/// for it here would turn the deadline back into no deadline at all, for the
/// caller and for whatever is waiting on the caller. So after `grace` the
/// command is handed to a thread of its own that waits for it to be reaped,
/// however long that takes; the pipe readers end with it.
fn end_overdue<C: Overdue>(mut command: C, grace: Duration) {
    command.kill_group();
    let deadline = Instant::now() + grace;
    while command.still_running() {
        if Instant::now() >= deadline {
            hand_to_reaper(command);
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Leave a killed command that has not ended to a thread that does nothing
/// but wait for it.
fn hand_to_reaper<C: Overdue>(mut command: C) {
    let reaper = std::thread::Builder::new()
        .name(String::from("scribe-git-reaper"))
        .spawn(move || command.wait_for_end());
    match reaper {
        Ok(_detached) => warn!("git did not end when killed; a reaper thread waits for it"),
        Err(error) => warn!(%error, "git did not end when killed and cannot be waited for"),
    }
}

fn git_command() -> Command {
    let mut command = Command::new("git");
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        command.env_remove(name);
    }
    command
}

fn decode_git_output(
    cwd: &Path,
    operation: &'static str,
    output: Output,
) -> Result<String, GitRefWatchError> {
    if !output.status.success() {
        return Err(GitRefWatchError::GitFailed {
            operation,
            cwd: cwd.to_path_buf(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().into(),
        });
    }
    String::from_utf8(output.stdout)
        .map_err(|source| GitRefWatchError::GitEncoding { operation, source })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use notify::event::AccessKind;
    use notify::{Event, EventKind, RecursiveMode};

    use std::process::Command;

    use super::{
        DEBOUNCE, GIT_DEADLINE, GitRefWatcher, GitRefWatcherControl, Overdue, Registered,
        Repository, RepositoryMap, Rescan, WatchedRepository, WorkerEvent, WorkerStop,
        baseline_retry_delay, detect_pushes, end_overdue, git_command, join_within,
        lock_repositories, logical_snapshot, notify_handler, output_within, watch_paths,
    };

    struct Fixture {
        base: PathBuf,
        work: PathBuf,
        remote: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir()
                .join(format!("scribe-git-ref-watcher-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&base).expect("create fixture root");
            let base = base.canonicalize().expect("canonical fixture root");
            let work = base.join("work");
            let remote = base.join("remote.git");
            run(&base, ["init", "--bare", remote.to_str().expect("utf-8 temp path")]);
            run(&base, ["init", work.to_str().expect("utf-8 temp path")]);
            run(&work, ["config", "user.email", "scribe@example.com"]);
            run(&work, ["config", "user.name", "Scribe Test"]);
            run(&work, ["config", "core.hooksPath", ".git-hooks-disabled"]);
            fs::write(work.join("tracked.txt"), "one\n").expect("write first revision");
            run(&work, ["add", "tracked.txt"]);
            run(&work, ["commit", "-m", "first"]);
            run(&work, ["branch", "-M", "main"]);
            run(&work, ["remote", "add", "origin", remote.to_str().expect("utf-8 temp path")]);
            run(&work, ["push", "-u", "origin", "main"]);
            Self { base, work, remote }
        }

        fn commit(&self, contents: &str) -> String {
            fs::write(self.work.join("tracked.txt"), contents).expect("write revision");
            run(&self.work, ["add", "tracked.txt"]);
            run(&self.work, ["commit", "-m", "next"]);
            run(&self.work, ["rev-parse", "HEAD"])
        }

        fn push(&self) {
            run(&self.work, ["push", "origin", "main"]);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.base).expect("remove fixture");
        }
    }

    fn run<I, S>(cwd: &Path, args: I) -> String
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = git_command().arg("-C").arg(cwd).args(args).output().expect("run git");
        assert!(
            output.status.success(),
            "git failed in {}: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("git output is utf-8").trim().to_owned()
    }

    fn detected_after_push(fixture: &Fixture) -> Vec<super::PushDetected> {
        let repo = Repository::discover(&fixture.work)
            .expect("discover repository")
            .expect("fixture is a repository");
        let before = logical_snapshot(&repo).expect("snapshot before push");
        let head = fixture.commit("two\n");
        fixture.push();
        let after = logical_snapshot(&repo).expect("snapshot after push");
        let detected = detect_pushes(&repo, &before, &after, None);
        assert_eq!(detected[0].head_sha, head);
        detected
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Access events do not mimic generations]]
    #[test]
    fn access_event_paths_cannot_gate_same_oid_generations() {
        let repository = PathBuf::from("/tmp/repository/.git");
        let tag = repository.join("refs/tags/release");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut handler = notify_handler(repository.clone(), tx);

        for access in [AccessKind::Read, AccessKind::Open(notify::event::AccessMode::Any)] {
            handler(Ok(Event::new(EventKind::Access(access)).add_path(tag.clone())));
        }
        handler(Ok(Event::new(EventKind::Create(notify::event::CreateKind::File))
            .add_path(repository.join("index.lock"))));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
        handler(Ok(Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)));
        assert!(matches!(rx.try_recv(), Ok(WorkerEvent::Fallback { .. })));
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Loose tags mark same-OID generations]]
    #[test]
    fn loose_tag_path_marks_a_same_oid_generation() {
        let fixture = Fixture::new();
        run(&fixture.work, ["tag", "release"]);
        let repository = Repository::discover(&fixture.work)
            .expect("discover repository")
            .expect("fixture is a repository");
        let snapshot = logical_snapshot(&repository).expect("logical snapshot");
        let changed_paths = BTreeSet::from([repository.common_dir.join("refs/tags/release")]);

        let detected = detect_pushes(&repository, &snapshot, &snapshot, Some(&changed_paths));

        assert_eq!(detected.len(), 1);
        assert!(detected[0].same_oid_generation);
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Annotated tags mark same-OID generations]]
    #[test]
    fn annotated_tag_path_marks_a_same_oid_generation() {
        let fixture = Fixture::new();
        run(&fixture.work, ["tag", "-a", "v1.0.0", "-m", "release notes"]);
        let repository = Repository::discover(&fixture.work)
            .expect("discover repository")
            .expect("fixture is a repository");
        let snapshot = logical_snapshot(&repository).expect("logical snapshot");
        let changed_paths = BTreeSet::from([repository.common_dir.join("refs/tags/v1.0.0")]);

        let detected = detect_pushes(&repository, &snapshot, &snapshot, Some(&changed_paths));

        assert_eq!(detected.len(), 1, "annotated tag at the pushed head inferred no generation");
        assert!(detected[0].same_oid_generation);
    }

    #[test]
    fn a_touched_tracking_ref_identifies_its_remote_but_a_shared_tag_does_not() {
        // The detector reports the push URL as Git resolves it, which applies
        // the developer's own `url.<base>.insteadOf` rules. Those commonly
        // rewrite github.com between SSH and HTTPS, so the URLs asserted on
        // here live on a reserved host no such rule names.
        const FETCH_URL: &str = "https://git.scribe-fixture.invalid/fork/example";
        const PUSH_URL: &str = "git@git.scribe-fixture.invalid:fork/pushed.git";
        const SECOND_PUSH_URL: &str = "git@git.scribe-fixture.invalid:other/repo";
        let fixture = Fixture::new();
        let work = &fixture.work;
        run(work, ["remote", "add", "fork", FETCH_URL]);
        run(work, ["remote", "set-url", "--push", "fork", PUSH_URL]);
        run(work, ["update-ref", "refs/remotes/fork/main", "HEAD"]);
        run(work, ["tag", "-a", "release", "-m", "release"]);
        let repo = Repository::discover(work).expect("discover").expect("repo");
        let snapshot = logical_snapshot(&repo).expect("snapshot");
        let mut paths = BTreeSet::from([repo.common_dir.join("refs/tags/release")]);
        assert!(detect_pushes(&repo, &snapshot, &snapshot, Some(&paths)).is_empty());

        paths.insert(repo.common_dir.join("refs/remotes/fork/main"));
        let events = detect_pushes(&repo, &snapshot, &snapshot, Some(&paths));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].remote_repository.remote_name, "fork");
        assert_eq!(events[0].remote_repository.push_url, PUSH_URL);
        assert!(events[0].same_oid_generation);

        run(work, ["remote", "set-url", "--add", "--push", "fork", SECOND_PUSH_URL]);
        let ambiguous = logical_snapshot(&repo).expect("multiple push URLs");
        assert!(detect_pushes(&repo, &snapshot, &ambiguous, Some(&paths)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_push_url_does_not_disable_the_other_remotes() {
        use std::os::unix::ffi::OsStrExt as _;

        let fixture = Fixture::new();
        run(&fixture.work, ["remote", "add", "broken", "https://github.com/fork/example"]);
        run(
            &fixture.work,
            [
                OsStr::new("config"),
                OsStr::new("remote.broken.pushurl"),
                OsStr::from_bytes(b"bad\xff"),
            ],
        );
        run(&fixture.work, ["update-ref", "refs/remotes/broken/main", "HEAD"]);
        run(&fixture.work, ["tag", "release"]);
        let repo = Repository::discover(&fixture.work).expect("discover").expect("repo");
        let snapshot = logical_snapshot(&repo).expect("snapshot with broken remote");
        let paths = BTreeSet::from([repo.common_dir.join("refs/tags/release")]);
        assert!(detect_pushes(&repo, &snapshot, &snapshot, Some(&paths)).is_empty());
        let events = detected_after_push(&fixture);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].remote_repository.remote_name, "origin");
    }

    #[test]
    fn mapped_tracking_refs_require_an_exact_unique_non_excluded_destination() {
        let fixture = Fixture::new();
        let work = &fixture.work;
        let repo = Repository::discover(work).expect("discover").expect("repo");
        let key = "remote.origin.fetch";
        run(work, ["config", key, "+refs/heads/main:refs/ci/exact"]);
        run(work, ["config", "--add", key, "+refs/heads/team-*:refs/ci/topic-*/tip"]);
        run(work, ["config", "--add", key, "^refs/heads/team-private*"]);
        let before = logical_snapshot(&repo).expect("baseline");
        for name in ["refs/ci/exact/child", "refs/ci/topic-private/tip", "refs/ci/topic-test/other"]
        {
            run(work, ["update-ref", name, "HEAD"]);
        }
        run(work, ["symbolic-ref", "refs/ci/topic-alias/tip", "refs/heads/main"]);
        let unrelated = logical_snapshot(&repo).expect("unrelated refs");
        assert!(detect_pushes(&repo, &before, &unrelated, None).is_empty());

        run(work, ["update-ref", "refs/ci/topic-test/tip", "HEAD"]);
        let mapped = logical_snapshot(&repo).expect("mapped ref");
        assert_eq!(detect_pushes(&repo, &unrelated, &mapped, None).len(), 1);
        run(work, ["remote", "add", "fork", "https://github.com/fork/example"]);
        run(work, ["config", "remote.fork.fetch", "+refs/heads/main:refs/ci/topic-test/tip"]);
        let overlapping = logical_snapshot(&repo).expect("overlapping mappings");
        assert!(detect_pushes(&repo, &unrelated, &overlapping, None).is_empty());
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Disabled construction creates no watcher]]
    #[test]
    fn disabled_feature_constructs_no_watcher_or_worker() {
        assert!(GitRefWatcher::start(false).expect("disabled start").is_none());
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Non-repository CWD is ignored]]
    #[test]
    fn non_repository_cwd_is_ignored() {
        let base = std::env::temp_dir()
            .join(format!("scribe-git-ref-watcher-non-repo-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).expect("create non-repository directory");
        let (watcher, _events) =
            GitRefWatcher::start(true).expect("start watcher").expect("enabled watcher");

        assert!(!watcher.watch_cwd(&base).expect("ignore non-repository"));
        fs::remove_dir_all(base).expect("remove non-repository directory");
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Live disable stops ref watching]]
    #[tokio::test]
    async fn live_disable_stops_ref_watching() {
        let fixture = Fixture::new();
        let control = GitRefWatcherControl::new(true);
        assert!(control.is_running());
        assert!(control.watch_cwd(&fixture.work).expect("watch repository"));
        let mut events = control.take_event_receiver().expect("push event receiver");

        assert!(control.set_enabled(false));
        assert!(!control.is_running());
        fixture.commit("two\n");
        fixture.push();
        assert!(events.recv().await.is_err(), "disabled watcher emitted a push event");
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Receiver reacquires after re-enable]]
    #[tokio::test]
    async fn live_reenable_notifies_consumer_and_offers_a_fresh_receiver() {
        let control = GitRefWatcherControl::new(true);
        let mut changes = control.subscribe_changes();
        assert!(control.take_event_receiver().is_some());

        assert!(control.set_enabled(false));
        changes.changed().await.expect("disable notification");
        assert!(control.take_event_receiver().is_none());

        assert!(control.set_enabled(true));
        changes.changed().await.expect("enable notification");
        assert!(control.take_event_receiver().is_some());
    }

    /// Answer `ask` on its own thread, or `None` if it is still waiting after
    /// five seconds.
    fn answered<T: Send + 'static>(ask: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || drop(tx.send(ask())));
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }

    /// A registration and the sweep can queue behind whoever holds the
    /// repository map, and neither may keep `running` while they wait: async
    /// code asks `is_running` and takes the receiver on Tokio workers.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Waiting on Git never holds the running check]]
    #[test]
    fn work_queued_behind_git_does_not_stall_the_running_check() {
        let fixture = Fixture::new();
        let control = Arc::new(GitRefWatcherControl::new(true));
        let repositories = Arc::clone(&control.watcher().expect("running").repositories);
        // Stand in for a holder of the map that is slow to let go.
        let busy = super::lock_repositories(&repositories);
        let (registering, sweeping) = (Arc::clone(&control), Arc::clone(&control));
        let work = fixture.work.clone();
        let registering = std::thread::spawn(move || registering.watch_cwd(&work));
        let sweeping = std::thread::spawn(move || sweeping.retain_cwds(Vec::new));
        // Long enough for both to have discovered the repository and queued.
        std::thread::sleep(Duration::from_millis(300));

        let asking = Arc::clone(&control);
        let reply = answered(move || (asking.is_running(), asking.take_event_receiver().is_some()));
        drop(busy);
        assert_eq!(reply, Some((true, true)), "the running check waited behind Git");
        registering.join().expect("join registration").expect("watch repository");
        sweeping.join().expect("join sweep");
    }

    /// Stopping the watcher waits for its worker and the repository map. The
    /// wait happens with `running` released, so the stop is visible at once.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Waiting on Git never holds the running check]]
    #[test]
    fn a_stop_waiting_on_git_does_not_stall_the_running_check() {
        let control = Arc::new(GitRefWatcherControl::new(true));
        let repositories = Arc::clone(&control.watcher().expect("running").repositories);
        let busy = super::lock_repositories(&repositories);
        let stopping = Arc::clone(&control);
        let stopping = std::thread::spawn(move || stopping.set_enabled(false));
        std::thread::sleep(Duration::from_millis(300));

        let asking = Arc::clone(&control);
        let reply = answered(move || asking.is_running());
        assert!(!stopping.is_finished(), "the stop waits for the repository map");
        drop(busy);
        assert_eq!(reply, Some(false), "the running check waited behind the stop");
        assert!(stopping.join().expect("join stop"));
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Live disable stops ref watching]]
    #[test]
    fn a_stalled_sweep_neither_keeps_a_disabled_watcher_alive_nor_blocks_its_replacement() {
        let fixture = Fixture::new();
        let control = GitRefWatcherControl::new(true);
        assert!(control.watch_cwd(&fixture.work).unwrap());
        let old = Arc::downgrade(&control.watcher().unwrap());

        control.retain_cwds(|| {
            assert!(control.set_enabled(false));
            assert!(old.upgrade().is_none(), "the sweep kept the disabled watcher alive");
            assert!(control.set_enabled(true));
            assert!(control.watch_cwd(&fixture.work).unwrap());
            control.retain_cwds(Vec::new);
            assert!(control.watch_cwd(&fixture.work).unwrap(), "the new sweep did not prune");
            Vec::new()
        });
        assert!(!control.watch_cwd(&fixture.work).unwrap(), "the old sweep pruned a new watch");
    }

    /// The sweep resolves session paths first and takes the repository map
    /// second. What runs under the map is given resolved paths and resolves
    /// nothing: handed a symlink to the checkout it does not follow it, where
    /// the sweep as a whole does.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[cfg(unix)]
    #[test]
    fn the_sweep_resolves_paths_before_it_takes_the_repository_map() {
        let fixture = Fixture::new();
        let link = fixture.base.join("link-to-work");
        std::os::unix::fs::symlink(&fixture.work, &link).expect("link to the checkout");
        let control = GitRefWatcherControl::new(true);
        let watched_count = || {
            let watcher = control.watcher().expect("running");
            lock_repositories(&watcher.repositories).len()
        };

        assert!(control.watch_cwd(&fixture.work).expect("watch repository"));
        control.retain_cwds(|| vec![link.clone()]);
        assert_eq!(watched_count(), 1, "the sweep did not resolve the session's path");

        let watcher = control.watcher().expect("running");
        let cutoff = watcher.registrations.load(super::Ordering::Relaxed);
        watcher.retain_resolved(std::slice::from_ref(&link), cutoff);
        assert_eq!(watched_count(), 0, "a path was resolved under the repository map");
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[test]
    fn sweep_preserves_new_and_revisited_worktrees_after_the_session_snapshot() {
        let main = Fixture::new();
        let other = Fixture::new();
        let linked = main.base.join("linked");
        run(&main.work, ["worktree", "add", "-b", "linked", linked.to_str().expect("path")]);
        let control = GitRefWatcherControl::new(true);
        assert!(control.watch_cwd(&main.work).expect("watch main"));
        assert!(control.watch_cwd(&linked).expect("watch linked"));

        control.retain_cwds(|| {
            let snapshot = vec![main.work.clone()];
            assert!(control.watch_cwd(&other.work).expect("enter another repository"));
            assert!(!control.watch_cwd(&linked).expect("return to watched worktree"));
            snapshot
        });
        let watcher = control.watcher().expect("running");
        let repositories = lock_repositories(&watcher.repositories);
        assert!(repositories.contains_key(&other.work.join(".git")), "new repository lost");
        let roots = &repositories[&main.work.join(".git")].repository.worktrees;
        assert!(roots.contains_key(&linked), "revisited worktree lost");
        assert!(roots.contains_key(&main.work), "snapshotted worktree lost");
        drop(repositories);

        control.retain_cwds(|| vec![main.work.clone()]);
        let remaining = lock_repositories(&watcher.repositories);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[&main.work.join(".git")].repository.worktrees.len(), 1);
    }

    /// A new repository is entered into the map before its baseline is taken,
    /// and the baseline is taken with the map released. A push landing in
    /// between reaches the worker while there is nothing to compare against;
    /// it must be looked at again once the baseline is in, not dropped.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[tokio::test]
    async fn a_push_during_registration_is_reported_once_the_baseline_is_in() {
        let fixture = Fixture::new();
        let (watcher, mut events) = GitRefWatcher::start(true).expect("start").expect("enabled");
        let repository =
            Repository::discover(&fixture.work).expect("discover").expect("repository");
        let Registered::New(pending) = watcher.register(repository).expect("register") else {
            panic!("the repository was already watched");
        };
        // The map is free while the baseline is outstanding.
        assert!(watcher.repositories.try_lock().is_ok());

        let head = fixture.commit("two\n");
        fixture.push();
        assert!(
            tokio::time::timeout(DEBOUNCE * 4, events.recv()).await.is_err(),
            "nothing can be reported before there is a baseline"
        );

        watcher.install_baseline(&pending).expect("baseline");
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("the push made during registration was dropped")
            .expect("watcher event channel closed");
        assert_eq!(event.head_sha, head);
        assert!(event.same_oid_generation, "the baseline already holds the pushed ref");
    }

    /// A baseline that outlived its registration is not installed into the
    /// one that replaced it.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[test]
    fn a_baseline_is_installed_only_into_the_registration_it_was_taken_for() {
        let fixture = Fixture::new();
        let (watcher, _events) = GitRefWatcher::start(true).expect("start").expect("enabled");
        let discover =
            || Repository::discover(&fixture.work).expect("discover").expect("repository");
        let key = fixture.work.join(".git");
        let baseline_outstanding = || {
            lock_repositories(&watcher.repositories).get(&key).map(|entry| entry.snapshot.is_none())
        };

        let Registered::New(first) = watcher.register(discover()).expect("register") else {
            panic!("the repository was already watched");
        };
        // The sweep releases it and a session registers it again before the
        // first baseline comes back.
        lock_repositories(&watcher.repositories).clear();
        let Registered::New(second) = watcher.register(discover()).expect("register again") else {
            panic!("the repository was still watched");
        };
        watcher.install_baseline(&first).expect("stale baseline");
        assert_eq!(baseline_outstanding(), Some(true), "a stale baseline was installed");
        watcher.install_baseline(&second).expect("baseline");
        assert_eq!(baseline_outstanding(), Some(false));
    }

    /// Several tabs in one repository are restored at once. The first
    /// registration enters it and the rest are told it is watched; then the
    /// first one's baseline fails, as it does when Git runs out of time on a
    /// cold cache. The repository stays entered, the worker takes the
    /// baseline, and a push is seen.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[tokio::test]
    async fn a_baseline_that_failed_is_taken_by_the_worker_for_everyone_registered() {
        let fixture = Fixture::new();
        let (watcher, mut events) = GitRefWatcher::start(true).expect("start").expect("enabled");
        let discover =
            || Repository::discover(&fixture.work).expect("discover").expect("repository");
        let key = fixture.work.join(".git");
        let Registered::New(mut first) = watcher.register(discover()).expect("register") else {
            panic!("the repository was already watched");
        };
        assert!(matches!(
            watcher.register(discover()).expect("register again"),
            Registered::Known { grew: false }
        ));

        // What the first registration snapshots is gone: its baseline fails.
        first.repository.worktrees.clear();
        assert!(watcher.install_baseline(&first).is_err());
        let failures = || {
            let repositories = lock_repositories(&watcher.repositories);
            repositories.get(&key).map(|entry| (entry.snapshot.is_some(), entry.baseline_failures))
        };
        assert_eq!(failures(), Some((false, 1)), "the repository the others rely on was released");

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while failures() != Some((true, 0)) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(failures(), Some((true, 0)), "the worker never took the baseline");

        let head = fixture.commit("two\n");
        fixture.push();
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("the repository is not watched")
            .expect("watcher event channel closed");
        assert_eq!(event.head_sha, head);
    }

    /// The worker does not retry for ever. Each failure waits longer, and
    /// after the last the repository is released for a later session to
    /// register afresh. A repository that already has a baseline is not
    /// released over one failed rescan.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git runs outside the repository map]]
    #[test]
    fn a_baseline_that_keeps_failing_is_retried_with_longer_waits_and_then_given_up() {
        let waits: Vec<_> = (1..=4).map(baseline_retry_delay).collect();
        let secs = |secs| Some(Duration::from_secs(secs));
        assert_eq!(waits, [secs(1), secs(5), secs(30), None]);

        // No worker here: the rescans below are the only ones, so the count
        // of failures is exactly what this test makes it.
        let fixture = Fixture::new();
        let repository =
            Repository::discover(&fixture.work).expect("discover").expect("repository");
        let key = fixture.work.join(".git");
        let (events, _unread) = std::sync::mpsc::channel();
        let mut watched =
            WatchedRepository::register(repository.clone(), &events, 0).expect("install watches");
        watched.snapshot = Some(logical_snapshot(&repository).expect("baseline"));
        let repositories = RepositoryMap::default();
        lock_repositories(&repositories).insert(key.clone(), watched);
        // The checkout loses its `.git`: every snapshot from here on fails
        // at once, before Git is run.
        fs::rename(&key, fixture.work.join(".git-away")).expect("move the git dir away");
        let rescan = || super::rescan(&repositories, &events, &key, None);
        let entered = || lock_repositories(&repositories).contains_key(&key);

        assert!(rescan().is_err(), "a failed rescan of a watched repository is an error");
        assert!(entered(), "one failed rescan released a repository that has a baseline");

        // The same repository as a registration left it: no baseline, one failure.
        if let Some(entry) = lock_repositories(&repositories).get_mut(&key) {
            entry.snapshot = None;
            entry.baseline_failures = 1;
        }
        assert!(matches!(rescan(), Ok(Rescan::RetryBaseline(wait)) if wait.as_secs() == 5));
        assert!(matches!(rescan(), Ok(Rescan::RetryBaseline(wait)) if wait.as_secs() == 30));
        assert!(entered());
        assert!(rescan().is_err());
        assert!(!entered(), "a repository whose baseline never came stayed entered");
    }

    /// A command that does not end when it is killed: still running whenever
    /// it is asked, and its wait returns only when the test lets it.
    struct Unkillable {
        killed: std::sync::mpsc::Sender<()>,
        reaped: std::sync::mpsc::Sender<()>,
        let_go: std::sync::mpsc::Receiver<()>,
    }

    impl Overdue for Unkillable {
        fn kill_group(&mut self) {
            self.killed.send(()).ok();
        }

        fn still_running(&mut self) -> bool {
            true
        }

        fn wait_for_end(&mut self) {
            self.let_go.recv().ok();
            self.reaped.send(()).ok();
        }
    }

    /// A process blocked in a filesystem request the kernel cannot interrupt
    /// does not die when it is killed. Ending it must still return, or the
    /// deadline bounds nothing: the wait moves to a thread of its own.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git has a deadline]]
    #[test]
    fn ending_a_command_that_cannot_be_killed_yet_does_not_wait_for_it() {
        let (killed, was_killed) = std::sync::mpsc::channel();
        let (reaped, was_reaped) = std::sync::mpsc::channel();
        let (let_go, held) = std::sync::mpsc::channel();
        let command = Unkillable { killed, reaped, let_go: held };

        let started = std::time::Instant::now();
        end_overdue(command, Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(5), "ending it waited for it");
        assert!(was_killed.try_recv().is_ok(), "it was never killed");
        assert!(was_reaped.try_recv().is_err(), "nothing can have reaped it yet");

        // The request is answered at last: the reaper thread is there to wait.
        let_go.send(()).expect("the reaper is waiting");
        assert!(was_reaped.recv_timeout(Duration::from_secs(5)).is_ok(), "nobody reaped it");
    }

    /// Stopping the watcher joins its worker only if the worker ends in time.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git has a deadline]]
    #[test]
    fn stopping_does_not_wait_for_a_worker_that_is_stuck() {
        /// A thread standing in for the worker, and what its end disconnects.
        fn worker(
            body: impl FnOnce() + Send + 'static,
        ) -> (std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<()>) {
            let (ended, done) = std::sync::mpsc::channel::<()>();
            let handle = std::thread::spawn(move || {
                let _ended = ended;
                body();
            });
            (handle, done)
        }

        let (let_go, held) = std::sync::mpsc::channel::<()>();
        let (stuck, stuck_done) = worker(move || {
            held.recv().ok();
        });
        let started = std::time::Instant::now();
        let stopped = join_within(stuck, &stuck_done, Duration::from_millis(100));
        assert_eq!(stopped, WorkerStop::LeftRunning);
        assert!(started.elapsed() < Duration::from_secs(5));
        let_go.send(()).expect("the stuck thread is still there");

        let (prompt, prompt_done) = worker(|| {});
        assert_eq!(join_within(prompt, &prompt_done, Duration::from_secs(5)), WorkerStop::Ended);

        let (failing, failing_done) = worker(|| panic!("worker panic under test"));
        let failed = join_within(failing, &failing_done, Duration::from_secs(5));
        assert_eq!(failed, WorkerStop::Panicked);
    }

    /// More than a pipe holds, on both streams at once, and a nonzero status.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git has a deadline]]
    #[cfg(unix)]
    #[test]
    fn a_command_within_its_deadline_returns_what_it_printed() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2; exit 3"]);
        let output =
            output_within(command, Duration::from_secs(30)).expect("run sh").expect("in time");
        assert_eq!(
            (output.status.code(), output.stdout.len(), output.stderr.len()),
            (Some(3), 200_000, 200_000)
        );
        assert!(output_within(Command::new("/nonexistent/scribe-git"), GIT_DEADLINE).is_err());
    }

    /// The shell starts a second process that inherits both pipes and waits
    /// for it. Killing the shell alone would leave that process running.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Git has a deadline]]
    #[cfg(target_os = "linux")]
    #[test]
    fn a_command_past_its_deadline_is_killed_with_everything_it_started() {
        let base =
            std::env::temp_dir().join(format!("scribe-git-deadline-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&base).expect("create scratch dir");
        let pid_file = base.join("started.pid");
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 60 & echo $! > \"$0\"; wait"]).arg(&pid_file);

        let started = std::time::Instant::now();
        let output = output_within(command, Duration::from_millis(500)).expect("run sh");
        assert!(output.is_none(), "a command that never ends reported output");
        assert!(started.elapsed() < Duration::from_secs(10), "the deadline did not hold");

        let pid = fs::read_to_string(&pid_file).expect("read the started pid");
        let stat = PathBuf::from(format!("/proc/{}/stat", pid.trim()));
        // Gone, or dead and waiting to be reaped by whatever adopted it.
        let ended = || fs::read_to_string(&stat).map_or(true, |stat| stat.contains(") Z "));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ended() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ended(), "the process the command started outlived the deadline");
        fs::remove_dir_all(base).expect("remove scratch dir");
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Loose refs emit pushed head]]
    #[test]
    fn loose_remote_tracking_ref_change_emits_pushed_head_and_target() {
        let fixture = Fixture::new();
        let detected = detected_after_push(&fixture);

        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].repository_root, fixture.work);
        assert_eq!(detected[0].remote_repository.remote_name, "origin");
        assert_eq!(detected[0].remote_repository.push_url, fixture.remote.to_string_lossy());
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Packed refs use logical state]]
    #[test]
    fn packed_remote_tracking_ref_change_uses_git_logical_state() {
        let fixture = Fixture::new();
        run(&fixture.work, ["pack-refs", "--all"]);
        assert!(fixture.work.join(".git/packed-refs").is_file());
        assert!(!fixture.work.join(".git/refs/remotes/origin/main").exists());

        let detected = detected_after_push(&fixture);
        assert_eq!(detected.len(), 1);
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Packed ref rewrites do not mimic pushes]]
    #[test]
    fn packing_refs_without_an_oid_change_emits_nothing() {
        let fixture = Fixture::new();
        let repo = Repository::discover(&fixture.work)
            .expect("discover repository")
            .expect("fixture is a repository");
        let before = logical_snapshot(&repo).expect("snapshot before pack");
        run(&fixture.work, ["pack-refs", "--all"]);
        assert!(
            watch_paths(&repo, false)
                .contains(&(repo.common_dir.join("packed-refs"), RecursiveMode::NonRecursive))
        );
        let after = logical_snapshot(&repo).expect("snapshot after pack");

        assert!(detect_pushes(&repo, &before, &after, None).is_empty());
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Linked worktrees resolve indirection]]
    #[test]
    fn linked_worktree_gitfile_resolves_private_and_common_dirs() {
        let fixture = Fixture::new();
        let linked = fixture.base.join("linked");
        run(
            &fixture.work,
            ["worktree", "add", "-b", "linked", linked.to_str().expect("utf-8 temp path")],
        );
        let repo = Repository::discover(&linked)
            .expect("discover linked worktree")
            .expect("fixture is a linked worktree");

        assert!(linked.join(".git").is_file());
        let git_dir = &repo.worktrees[&linked].git_dir;
        assert_ne!(git_dir, &repo.common_dir);
        assert_eq!(repo.common_dir, fixture.work.join(".git"));
        assert!(watch_paths(&repo, true).contains(&(git_dir.clone(), RecursiveMode::NonRecursive)));

        let before = logical_snapshot(&repo).expect("snapshot linked worktree");
        fs::write(linked.join("linked.txt"), "linked\n").expect("write linked revision");
        run(&linked, ["add", "linked.txt"]);
        run(&linked, ["commit", "-m", "linked"]);
        let head = run(&linked, ["rev-parse", "HEAD"]);
        run(&linked, ["push", "origin", "HEAD:main"]);
        let after = logical_snapshot(&repo).expect("snapshot linked push");
        let detected = detect_pushes(&repo, &before, &after, None);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].repository_root, linked);
        assert_eq!(detected[0].head_sha, head);
        assert_eq!(detected[0].remote_repository.remote_name, "origin");
    }

    #[test]
    fn a_shared_tip_without_a_matching_branch_cannot_identify_a_worktree() {
        let fixture = Fixture::new();
        let linked = fixture.base.join("linked");
        run(&fixture.work, ["worktree", "add", "-b", "linked", linked.to_str().expect("path")]);
        run(&fixture.work, ["tag", "release"]);
        let mut repo = Repository::discover(&fixture.work).expect("discover").expect("main");
        let before = logical_snapshot(&repo).expect("baseline");
        run(&linked, ["push", "origin", "linked"]);
        let after = logical_snapshot(&repo).expect("linked push");
        assert!(detect_pushes(&repo, &before, &after, None).is_empty(), "unobserved checkout");

        repo.worktrees
            .extend(Repository::discover(&linked).expect("discover").expect("linked").worktrees);
        let tags = BTreeSet::from([repo.common_dir.join("refs/tags/release")]);
        assert!(detect_pushes(&repo, &after, &after, Some(&tags)).is_empty(), "ambiguous checkout");
        run(&linked, ["push", "origin", "HEAD:other"]);
        let other = logical_snapshot(&repo).expect("renamed push");
        assert!(detect_pushes(&repo, &after, &other, None).is_empty(), "ambiguous branch");
    }

    #[tokio::test]
    async fn shared_watches_follow_checked_out_branches_and_release_inactive_roots() {
        let fixture = Fixture::new();
        let linked = fixture.base.join("linked");
        let linked_path = linked.to_str().expect("fixture path");
        run(&fixture.work, ["worktree", "add", "-b", "linked", linked_path]);
        let linked_dir = PathBuf::from(run(&linked, ["rev-parse", "--absolute-git-dir"]));
        let control = GitRefWatcherControl::new(true);
        let mut events = control.take_event_receiver().expect("receiver");
        assert!(control.watch_cwd(&linked).expect("watch linked first"));
        assert!(control.watch_cwd(&fixture.work).expect("watch main"));
        assert!(!control.watch_cwd(&linked).expect("reuse watch"));
        // Both checkouts point at HEAD. The branch identifies the linked root.
        run(&linked, ["push", "origin", "linked"]);
        let linked_event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("push timeout")
            .expect("linked push");
        assert_eq!(linked_event.repository_root, linked);

        let subdir = fixture.work.join("subdir");
        fs::create_dir(&subdir).expect("create subdir");
        control.retain_cwds(|| vec![subdir]);
        {
            let running = control.lock();
            let watcher = &running.as_ref().expect("running").watcher;
            let repositories = super::lock_repositories(&watcher.repositories);
            assert_eq!(repositories.len(), 1);
            let entry = &repositories[&fixture.work.join(".git")];
            assert_eq!(entry.repository.worktrees.len(), 1);
            assert!(!entry.backend.paths.contains_key(&linked_dir));
        }
        run(&fixture.work, ["worktree", "remove", linked_path]);
        let head = fixture.commit("two\n");
        fixture.push();
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("push timeout")
            .expect("main push");
        assert_eq!(event.repository_root, fixture.work);
        assert_eq!(event.head_sha, head);
        control.retain_cwds(Vec::new);
        assert!(control.watch_cwd(&fixture.work).expect("watch was released"));
    }

    #[tokio::test]
    async fn polling_fallback_detects_a_ref_replaced_with_the_same_mtime() {
        let fixture = Fixture::new();
        let head = fixture.commit("two\n");
        let (watcher, mut events) = GitRefWatcher::start(true).expect("start").expect("enabled");
        watcher.watch_cwd(&fixture.work).expect("watch");
        let common = fixture.work.join(".git");
        let tracking = common.join("refs/remotes/origin/main");
        let mtime = fs::metadata(&tracking).expect("tracking ref").modified().expect("mtime");
        {
            let mut repositories = super::lock_repositories(&watcher.repositories);
            let entry = repositories.get_mut(&common).expect("repository");
            entry.use_polling(&watcher.worker_tx).expect("switch to polling");
            assert!(!entry.backend.paths.contains_key(&common));
            assert!(entry.backend.paths.contains_key(&common.join("refs")));
        }
        fixture.push();
        fs::File::open(&tracking)
            .expect("open tracking ref")
            .set_modified(mtime)
            .expect("restore mtime");
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("poll timeout")
            .expect("push");
        assert_eq!(event.head_sha, head);
    }

    // Host Git 2.43 cannot create reftable repositories. This synthetic fixture
    // verifies the researched storage path while logical reads remain Git-owned.
    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Reftable path fixture]]
    #[test]
    fn reftable_path_is_watched_when_host_git_cannot_create_a_real_fixture() {
        let base = std::env::temp_dir()
            .join(format!("scribe-reftable-watch-path-{}", uuid::Uuid::new_v4()));
        let git_dir = base.join("git-dir");
        let common_dir = base.join("common-dir");
        fs::create_dir_all(common_dir.join("refs")).expect("create refs");
        fs::create_dir_all(common_dir.join("reftable")).expect("create reftable");
        fs::create_dir_all(&git_dir).expect("create git dir");
        let repo =
            Repository::from_resolved_paths(base.clone(), git_dir.clone(), common_dir.clone());

        let paths = watch_paths(&repo, true);
        assert!(paths.contains(&(git_dir, RecursiveMode::NonRecursive)));
        assert!(paths.contains(&(common_dir.clone(), RecursiveMode::NonRecursive)));
        assert!(paths.contains(&(common_dir.join("refs"), RecursiveMode::Recursive)));
        assert!(paths.contains(&(common_dir.join("reftable"), RecursiveMode::NonRecursive)));
        fs::remove_dir_all(base).expect("remove synthetic fixture");
    }

    // @lat: [[test#GitHub CI Tracking#Git ref-state detection#Watcher debounces push events]]
    #[tokio::test]
    async fn watcher_debounces_ref_burst_into_one_push_event() {
        let fixture = Fixture::new();
        let (watcher, mut events) =
            GitRefWatcher::start(true).expect("start watcher").expect("enabled watcher");
        assert!(watcher.watch_cwd(&fixture.work).expect("watch repository"));

        let head = fixture.commit("two\n");
        fixture.push();
        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("push event timeout")
            .expect("watcher event channel closed");
        assert_eq!(event.repository_root, fixture.work);
        assert_eq!(event.head_sha, head);
        assert_eq!(event.remote_repository.remote_name, "origin");
        assert!(
            tokio::time::timeout(Duration::from_millis(600), events.recv()).await.is_err(),
            "one push burst emitted more than one event"
        );
    }
}
