//! Keep a desktop's CI bands in step with the roots its window can see.

use super::{
    Arc, CiRunDelta, CiViews, HashMap, IpcServerState, OutputSink, Path, PathBuf, RwLock,
    ServerMessage, SharedCiViews, SharedWriter, WindowId, WindowShares, WorkspaceManager,
    ci_time_is_up, epoch_secs,
};
use scribe_common::protocol::CiRunState;

/// A capable participant becomes a subscriber after Welcome. Keep only the
/// names needed to clear a root on departure, never copies of its workflows.
pub(super) struct CiSubscription {
    views: SharedCiViews,
    queue: OutputSink,
    sent: HashMap<PathBuf, Vec<String>>,
}

impl CiSubscription {
    pub(super) fn new(views: SharedCiViews, queue: OutputSink) -> Self {
        Self { views, queue, sent: HashMap::new() }
    }

    fn send(&self, root: &Path, delta: CiRunDelta) {
        self.queue.enqueue(&ServerMessage::CiRunState { repo_root: root.to_owned(), delta });
    }

    fn forget(&mut self, root: &Path) {
        if let Some(heads) = self.sent.remove(root) {
            for head_sha in heads {
                self.send(root, CiRunDelta::Cleared { head_sha });
            }
        }
    }

    fn replay(&mut self, root: &Path, heads: &[CiRunState]) {
        let now = epoch_secs();
        let mut sent = Vec::new();
        // show_ci_head inserts at the front. Replay oldest first without
        // retiring finished heads as a newly pushed head normally would.
        for head in heads.iter().rev().filter(|head| !ci_time_is_up(head, now)) {
            let mut state = head.clone();
            state.replay = true;
            sent.push(state.head_sha.clone());
            self.send(root, CiRunDelta::Set(state));
        }
        if !sent.is_empty() {
            self.sent.insert(root.to_owned(), sent);
        }
    }

    fn update(&mut self, root: &Path, views: &CiViews, delta: &CiRunDelta) {
        match delta {
            CiRunDelta::Set(_) => {
                let Some(heads) = views.shown.get(root) else { return };
                // A poll may win the race with the workspace-change callback.
                if heads.len() > 1 && !self.sent.contains_key(root) {
                    self.replay(root, heads);
                    return;
                }
                self.sent.insert(
                    root.to_owned(),
                    heads.iter().map(|head| head.head_sha.clone()).collect(),
                );
            }
            CiRunDelta::Cleared { head_sha } => {
                let empty = self.sent.get_mut(root).is_some_and(|sent| {
                    sent.retain(|sha| sha != head_sha);
                    sent.is_empty()
                });
                if empty {
                    self.sent.remove(root);
                }
            }
        }
        self.send(root, delta.clone());
    }

    fn reconcile(&mut self, views: &CiViews, wm: &WorkspaceManager, window: WindowId) {
        let lost: Vec<_> = self
            .sent
            .keys()
            .filter(|root| !wm.window_contains_project_root(window, root))
            .cloned()
            .collect();
        for root in lost {
            self.forget(&root);
        }
        for (root, heads) in &views.shown {
            if !self.sent.contains_key(root) && wm.window_contains_project_root(window, root) {
                self.replay(root, heads);
            }
        }
    }
}

/// Use the same lock order for initial replay, changes of root and live
/// updates: views, shares, workspace manager. Enqueue never waits on I/O.
pub(super) async fn attach(server: &IpcServerState, window: WindowId, writer: &SharedWriter) {
    let queue = writer.lock().await.queue();
    let views = server.ci_views.read().await;
    let mut shares = server.window_shares.write().await;
    let Some(participant) =
        shares.get_mut(&window).and_then(|share| share.participant_for_writer_mut(writer))
    else {
        return;
    };
    let wm = server.workspace_manager.read().await;
    let mut ci = CiSubscription::new(Arc::clone(&server.ci_views), queue);
    ci.reconcile(&views, &wm, window);
    participant.ci = Some(ci);
}

pub(super) async fn refresh_window(server: &IpcServerState, window: WindowId) {
    refresh(&server.workspace_manager, &server.window_shares, window).await;
}

pub(super) async fn refresh(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    window: WindowId,
) {
    // CWD reports come from the PTY reader, which has the shares but no
    // server handle. All subscribers use the same process-wide view.
    let Some(views) = window_shares.read().await.get(&window).and_then(|share| {
        share.participants.values().find_map(|p| p.ci.as_ref().map(|ci| Arc::clone(&ci.views)))
    }) else {
        return;
    };
    let views = views.read().await;
    let mut shares = window_shares.write().await;
    let Some(share) = shares.get_mut(&window) else { return };
    let wm = workspace_manager.read().await;
    for ci in share.participants.values_mut().filter_map(|p| p.ci.as_mut()) {
        ci.reconcile(&views, &wm, window);
    }
}

/// Check before polling and again on delivery. Queue under both guards so a
/// move or takeover cannot revoke access between the check and enqueue.
pub async fn deliver_ci_details(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    writer: &SharedWriter,
    root: &Path,
    message: Option<&ServerMessage>,
) -> bool {
    let shares = window_shares.read().await;
    let Some((window, ci)) = shares.iter().find_map(|(window, share)| {
        Some((*window, share.participant_for_writer(writer)?.ci.as_ref()?))
    }) else {
        return false;
    };
    let wm = workspace_manager.read().await;
    wm.window_contains_project_root(window, root) && message.is_none_or(|msg| ci.queue.enqueue(msg))
}

/// The caller holds the views write lock through every enqueue, so a replay
/// can neither miss this change nor overwrite a newer clear.
pub(super) async fn publish(
    workspace_manager: &Arc<RwLock<WorkspaceManager>>,
    window_shares: &WindowShares,
    views: &CiViews,
    root: &Path,
    delta: CiRunDelta,
) {
    let mut shares = window_shares.write().await;
    let wm = workspace_manager.read().await;
    let windows = wm.windows_for_project_root(root);
    for (window, share) in shares.iter_mut() {
        for ci in share.participants.values_mut().filter_map(|p| p.ci.as_mut()) {
            if windows.contains(window) {
                ci.update(root, views, &delta);
            } else {
                ci.forget(root);
            }
        }
    }
}
