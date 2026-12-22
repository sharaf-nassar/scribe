//! Path groups live inside a region. A tab's root shell owns its group;
//! focusing a split child must never shuffle the strip under the pointer.

use super::{
    App, GroupBadge, HashMap, HashSet, Path, PathBuf, SessionId, TabData, TerminalView,
    WorkspaceId, opaque_slot,
};
use scribe_common::config::workspace_project;

impl TerminalView {
    pub(super) fn groups_enabled(&self) -> bool {
        self.shared.remote_target.is_none() && !self.config.config().workspace_roots.is_empty()
    }

    /// Recompute only at a path, config or tab-order edge. During replay the
    /// restored order must first bind all its panes; during drag slots are live.
    pub(super) fn sync_projects(&mut self, cx: &App) -> bool {
        if self.restore.replaying
            || self.tab_subtree_drag.is_some()
            || self.region_chrome.drag.is_some()
            || self.titlebar.read(cx).dragged_slot().is_some()
        {
            self.project_revision = None;
            return false;
        }
        let Ok(mut tabs) = self.shared.tabs.lock() else { return false };
        let Ok(metadata) = self.shared.chrome_metadata.lock() else { return false };
        if self.project_revision == Some(metadata.cwd_revision)
            && self.rendered_tabs.addresses().eq(tabs.addresses())
        {
            return false;
        }
        self.project_revision = Some(metadata.cwd_revision);
        let projects: HashMap<_, _> = if self.groups_enabled() {
            tabs.entries()
                .filter_map(|tab| {
                    let cwd = metadata.session(tab.session_id)?.cwd.as_deref()?;
                    let (_, root) = workspace_project(cwd, &self.config.config().workspace_roots)?;
                    Some((tab.session_id, root))
                })
                .collect()
        } else {
            HashMap::new()
        };
        drop(metadata);
        let changed = !projects.is_empty() && tabs.group_projects(&self.tab_projects, &projects);
        let roots: Vec<_> = tabs
            .entries()
            .filter_map(|tab| projects.get(&tab.session_id).map(|root| (root, tab.workspace_id)))
            .collect();
        drop(tabs);
        // Do not recolor a surviving group when a palette collision disappears.
        let live: HashSet<_> = roots.iter().map(|(root, _)| *root).collect();
        self.project_badges.retain(|root, _| live.contains(root));
        let mut used: Vec<_> = self.project_badges.values().map(|badge| badge.accent).collect();
        let palette = &self.config.config().config.workspaces.badge_colors;
        let mut seen = HashSet::new();
        for (root, region) in roots {
            if !seen.insert(root) {
                continue;
            }
            let label = project_label(root, &projects);
            if let Some(badge) = self.project_badges.get_mut(root) {
                badge.label = label;
                continue;
            }
            let fallback = self.shell.workspace_accent(region, cx);
            let mut accent = Self::workspace_badge_accent(&label, palette, fallback);
            if used.contains(&accent)
                && let Some(free) = palette
                    .iter()
                    .filter_map(|hex| scribe_common::theme::hex_to_rgba(hex).ok().map(opaque_slot))
                    .find(|candidate| !used.contains(candidate))
            {
                accent = free;
            }
            used.push(accent);
            self.project_badges.insert(root.clone(), GroupBadge { label, accent, beads: false });
        }
        self.tab_projects = projects;
        changed
    }

    pub(super) fn shown_project(&self, region: WorkspaceId) -> Option<&GroupBadge> {
        let tab = self.shell.region_shown_session(region)?;
        self.project_badges.get(self.tab_projects.get(&tab)?)
    }

    /// Never let an outgoing project's controls act on the next project
    /// while the server is still acknowledging a selection or directory change.
    pub(super) fn project_matches(&self, region: WorkspaceId, cx: &App) -> bool {
        !self.groups_enabled()
            || self.shell.region_shown_session(region).is_none_or(|tab| {
                self.tab_projects.get(&tab).map(PathBuf::as_path)
                    == self.shell.region_project_root(region, cx)
            })
    }

    /// One projection feeds the top strip and lower bars. Only the group's
    /// first tab carries a header. Region geometry is a separate boundary.
    pub(super) fn decorate_projects(&mut self, data: &mut [TabData], cx: &App) {
        let edges = self.shell.region_left_edges(self.pane_viewport(), cx);
        let mut remembered = HashSet::new();
        let mut remaining = data;
        for region in self.rendered_tabs.regions() {
            let (cells, rest) = remaining.split_at_mut(region.len());
            remaining = rest;
            self.decorate_region(region, cells, &mut remembered, cx);
            if let Some(first) = cells.first_mut()
                && self.shell.region_count(cx) > 1
            {
                first.group_region_x = edges.get(&region.workspace_id).copied();
            }
        }
        self.project_selections = remembered;
    }

    fn decorate_region(
        &self,
        region: &super::WorkspaceTabs,
        data: &mut [TabData],
        remembered: &mut HashSet<SessionId>,
        cx: &App,
    ) {
        let mut offset = 0;
        let id = region.workspace_id;
        let shown = self.shell.region_shown_session(id);
        let tabs = region.tabs();
        let key =
            |tab: &scribe_client::tab_session::TabEntry| self.tab_projects.get(&tab.session_id);
        let multiple =
            tabs.first().is_some_and(|first| tabs.iter().any(|tab| key(tab) != key(first)));
        let beads = self.project_matches(id, cx)
            && self.shared.beads_boards.lock().is_ok_and(|boards| boards.detected(id));
        for group in tabs.chunk_by(|a, b| key(a) == key(b)) {
            let Some(first) = group.first() else { continue };
            let Some(cells) = data.get_mut(offset..offset + group.len()) else { break };
            let project = key(first).and_then(|root| self.project_badges.get(root));
            let active = group.iter().find(|tab| Some(tab.session_id) == shown);
            let target = active
                .or_else(|| {
                    group.iter().find(|tab| self.project_selections.contains(&tab.session_id))
                })
                .unwrap_or(first);
            remembered.insert(target.session_id);
            let mut badge = project.cloned().or_else(|| self.fallback_badge(id, multiple, cx));
            if let Some(badge) = &mut badge {
                badge.beads = beads && active.is_some();
            }
            let accent = badge
                .as_ref()
                .map_or_else(|| opaque_slot(self.muted_workspace_accent()), |badge| badge.accent);
            let name = badge.as_ref().map(|badge| gpui::SharedString::from(badge.label.clone()));
            for cell in &mut *cells {
                cell.group_accent = Some(accent);
                cell.group_name.clone_from(&name);
            }
            if let Some(cell) = cells.first_mut() {
                cell.badge = badge;
                cell.group_target = Some(target.session_id);
            }
            if let Some(cell) = cells.last_mut() {
                cell.group_end = true;
            }
            offset += group.len();
        }
    }

    fn fallback_badge(&self, id: WorkspaceId, multiple: bool, cx: &App) -> Option<GroupBadge> {
        let muted = opaque_slot(self.muted_workspace_accent());
        if multiple {
            return Some(GroupBadge { label: "Ungrouped".into(), accent: muted, beads: false });
        }
        Self::workspace_group_badge(
            self.workspace_name(id).as_deref(),
            &self.config.config().config.workspaces.badge_colors,
            self.shell.workspace_accent(id, cx),
            muted,
            self.shell.region_count(cx) > 1,
        )
    }

    pub(super) fn ai_tab_cwd(&self, cx: &App) -> Option<PathBuf> {
        if !self.groups_enabled() {
            return self
                .shell
                .focused_workspace_project_root(cx)
                .or_else(|| self.focused_session_cwd());
        }
        let cwd = self.focused_session_cwd()?;
        Some(
            workspace_project(&cwd, &self.config.config().workspace_roots)
                .map_or(cwd, |(_, root)| root),
        )
    }
}

/// Show the shortest distinguishing suffix for equal project basenames.
fn project_label(root: &Path, roots: &HashMap<SessionId, PathBuf>) -> String {
    let mut shortest = root;
    for parent in root.ancestors().skip(1) {
        let Ok(suffix) = root.strip_prefix(parent) else { break };
        if roots.values().all(|path| path == root || !path.ends_with(suffix)) {
            shortest = suffix;
            break;
        }
    }
    shortest.to_string_lossy().into_owned()
}
