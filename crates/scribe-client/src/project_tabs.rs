//! Path groups live inside a region. A tab's root shell owns its group;
//! focusing a split child must never shuffle the strip under the pointer.

use super::{
    App, CommandPaletteEntry, GroupBadge, HashMap, HashSet, PaletteAction, Path, PathBuf, Rect,
    SessionId, TAB_RUN_INSET, TabData, TerminalView, WorkspaceId, opaque_slot,
};
use scribe_common::config::workspace_project;
use std::ops::Range;
use std::time::Instant;

/// Freeze the runs on press. A release moves exactly the tabs the user saw.
pub struct ProjectDrag {
    sessions: Vec<SessionId>,
    runs: Vec<Range<usize>>,
    source: Range<usize>,
    pub(super) badge: GroupBadge,
    last_frame: Instant,
    scrolled: bool,
}

impl TerminalView {
    pub(super) fn scroll_project_drag(&mut self, window: &mut gpui::Window) {
        let Some(drag) = &mut self.project_drag else { return };
        let Some(first) = drag.sessions.first() else { return };
        let Some(pointer) = self.workspace_drag.pointer() else { return };
        let now = Instant::now();
        let elapsed = now.duration_since(drag.last_frame).as_secs_f32().min(0.05);
        drag.last_frame = now;
        if self.painted_tabs.scroll_at_edge(*first, pointer.x, 540.0 * elapsed) {
            drag.scrolled = true;
            window.request_animation_frame();
        }
    }

    pub(super) fn take_project_drag(&mut self) -> Option<ProjectDrag> {
        let drag = self.project_drag.take()?;
        if drag.scrolled
            && let Some(first) = drag.sessions.first()
        {
            self.painted_tabs.reveal_selection(*first);
        }
        Some(drag)
    }

    pub(super) fn project_drag_for(
        &self,
        id: WorkspaceId,
        session: SessionId,
        cx: &App,
    ) -> Option<ProjectDrag> {
        let tabs = self.rendered_tabs.region(id)?.tabs();
        let key =
            |tab: &scribe_client::tab_session::TabEntry| self.tab_projects.get(&tab.session_id);
        let mut runs = Vec::new();
        let mut start = 0;
        for group in tabs.chunk_by(|a, b| key(a) == key(b)) {
            runs.push(start..start + group.len());
            start += group.len();
        }
        if runs.len() < 2 {
            return None;
        }
        let index = tabs.iter().position(|tab| tab.session_id == session)?;
        let source = runs.iter().find(|run| run.contains(&index))?.clone();
        let badge = self
            .tab_projects
            .get(&session)
            .and_then(|root| self.project_badges.get(root))
            .cloned()
            .or_else(|| self.fallback_badge(id, true, cx))?;
        let sessions = tabs.iter().map(|tab| tab.session_id).collect();
        Some(ProjectDrag {
            sessions,
            runs,
            source,
            badge,
            last_frame: Instant::now(),
            scrolled: false,
        })
    }

    /// Dropping on a neighbour takes its position. The painted end of each
    /// run includes all preceding headers, even when the strip has scrolled.
    pub(super) fn project_drop(&self, cx: &App) -> Option<(usize, Rect)> {
        let drag = self.project_drag.as_ref()?;
        let id = self.workspace_drag.source_workspace_id()?;
        let pointer = self.workspace_drag.pointer()?;
        let bar = self.workspace_tab_bar_rect(id, cx)?;
        if self.workspace_drag_external.is_some() || !bar.contains(pointer.x, pointer.y) {
            return None;
        }
        let mut left = bar.x + TAB_RUN_INSET / 2.0;
        for run in &drag.runs {
            let last = drag.sessions.get(run.end - 1)?;
            let Some((tab_left, tab_width)) = self.painted_tabs.tab(*last) else {
                return Some((drag.source.start, Rect { width: 0.0, ..bar }));
            };
            let right = tab_left + tab_width + TAB_RUN_INSET / 2.0;
            if pointer.x >= right && run.end < drag.sessions.len() {
                left = right;
                continue;
            }
            let (slot, edge) =
                if run.start < drag.source.start { (run.start, left) } else { (run.end, right) };
            let x = edge.min(bar.x + bar.width - 2.0).max(bar.x);
            let width = if *run == drag.source { 0.0 } else { 2.0 };
            return Some((slot, Rect { x, width, ..bar }));
        }
        None
    }

    pub(super) fn finish_project_drop(
        &mut self,
        id: WorkspaceId,
        slot: usize,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(drag) = self.take_project_drag() else { return };
        self.workspace_drag.cancel();
        self.workspace_drag_bounds = None;
        self.workspace_drag_motion.clear();
        self.titlebar.update(cx, |bar, _| bar.end_workspace_drag());
        self.move_project_group(id, drag, slot, cx);
    }

    pub(super) fn append_group_moves(&self, entries: &mut Vec<CommandPaletteEntry>, cx: &App) {
        let Some(tab) = self.focused_tab_address(cx) else { return };
        let Some(group) = self.project_drag_for(tab.workspace_id, tab.session_id, cx) else {
            return;
        };
        for (direction, index) in
            [("left", group.source.start.checked_sub(1)), ("right", Some(group.source.end))]
        {
            let Some(&neighbor) = index.and_then(|i| group.sessions.get(i)) else { continue };
            entries.push(CommandPaletteEntry::new(
                format!("Move tab group {direction}: {}", group.badge.label),
                PaletteAction::MoveTabGroup { source: tab.session_id, neighbor },
            ));
        }
    }

    pub(super) fn move_adjacent_group(
        &mut self,
        source: SessionId,
        neighbor: SessionId,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(id) = self.rendered_tabs.region_of_tab(source) else { return };
        let Some(group) = self.project_drag_for(id, source, cx) else { return };
        let Some(slot) = group.runs.iter().find_map(|run| {
            if run.end == group.source.start && group.sessions.get(run.end - 1) == Some(&neighbor) {
                Some(run.start)
            } else if run.start == group.source.end
                && group.sessions.get(run.start) == Some(&neighbor)
            {
                Some(run.end)
            } else {
                None
            }
        }) else {
            return;
        };
        self.move_project_group(id, group, slot, cx);
    }

    fn move_project_group(
        &mut self,
        id: WorkspaceId,
        group: ProjectDrag,
        slot: usize,
        cx: &mut gpui::Context<Self>,
    ) {
        let changed = self
            .shared
            .tabs
            .lock()
            .is_ok_and(|mut tabs| tabs.move_group(id, &group.sessions, group.source, slot));
        self.sync_tabs(cx);
        if changed {
            self.report_workspace_tree(cx);
        }
        cx.notify();
    }

    /// Preview the same slot the destination's grouping pass will keep.
    pub(super) fn project_insertion_index(
        &self,
        region: WorkspaceId,
        index: usize,
        project: Option<&PathBuf>,
        incoming: bool,
    ) -> usize {
        let Some(tabs) = self.rendered_tabs.region(region).map(super::WorkspaceTabs::tabs) else {
            return index;
        };
        if !self.groups_enabled() || self.tab_projects.is_empty() {
            return index;
        }
        // A newly discovered named tab sorts after the group's existing members.
        let desired = if incoming && project.is_some() { tabs.len() } else { index };
        let key = |tab: &super::TabEntry| self.tab_projects.get(&tab.session_id);
        let mut start = 0;
        let mut boundary = desired;
        for group in tabs.chunk_by(|a, b| key(a) == key(b)) {
            let end = start + group.len();
            if group.first().and_then(key) == project {
                return desired.clamp(start, end);
            }
            if start < desired && desired < end {
                boundary = end;
            }
            start = end;
        }
        boundary
    }

    pub(super) fn groups_enabled(&self) -> bool {
        self.shared.remote_target.is_none() && !self.config.config().workspace_roots.is_empty()
    }

    /// Recompute only at a path, config or tab-order edge. During replay the
    /// restored order must first bind all its panes; during drag slots are live.
    pub(super) fn sync_projects(&mut self, tabs: &mut super::TabSessions, cx: &App) -> bool {
        if self.restore.is_replaying()
            || (self.project_drag.is_some() && self.workspace_drag.is_engaged())
            || self.tab_subtree_drag.is_some()
            || self.region_chrome.drag.is_some()
            || self.titlebar.read(cx).dragged_slot().is_some()
        {
            self.project_revision = None;
            return false;
        }
        let Ok(metadata) = self.shared.chrome_metadata.lock() else { return false };
        if self.project_revision == Some(metadata.cwd_revision)
            && self.rendered_tabs.addresses().eq(tabs.addresses())
        {
            return false;
        }
        self.project_revision = Some(metadata.cwd_revision);
        self.placed_tabs = tabs
            .entries()
            .map(|tab| tab.session_id)
            .filter(|id| metadata.session(*id).is_some_and(|chrome| chrome.cwd.is_some()))
            .collect();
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
        let changed = self.groups_enabled()
            && (!projects.is_empty() || !self.tab_projects.is_empty())
            && tabs.group_projects(&self.tab_projects, &projects);
        let roots: Vec<_> = tabs
            .entries()
            .filter_map(|tab| projects.get(&tab.session_id).map(|root| (root, tab.workspace_id)))
            .collect();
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
    ///
    /// A tab whose directory has not arrived yet names no project to differ
    /// from. A new tab is shown before its first report, and usually opens in
    /// the project already on screen, so the region keeps what it has until
    /// the directory settles it.
    pub(super) fn project_matches(&self, region: WorkspaceId, cx: &App) -> bool {
        !self.groups_enabled()
            || self.shell.region_shown_session(region).is_none_or(|tab| {
                self.tab_projects.get(&tab).map(PathBuf::as_path)
                    == self.shell.region_project_root(region, cx)
                    || !self.placed_tabs.contains(&tab)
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
                .or_else(|| self.focused_session_cwd(cx));
        }
        let cwd = self.focused_session_cwd(cx)?;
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
