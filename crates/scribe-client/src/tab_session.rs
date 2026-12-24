//! Per-region tab model backing the GPUI shell's tab strip.
//!
//! A window is a tree of workspace regions, and each region has its own ordered
//! tabs and its own tab on screen. This module stores exactly that: regions in
//! strip order, each owning its tabs and the index of the one it is showing.
//!
//! It deliberately holds no window-wide "active tab". Which region owns the
//! window's focus belongs to the shell (`PaneShell::focused_workspace_id`), and
//! the session the window is attached to is `Shared::focus` — keeping a
//! third copy here is what let a selection name a tab in one region and a pane
//! in another, so every method that needs a region takes it as an argument
//! instead. The previous shape was one flat `Vec` plus one cursor, written when
//! the GPUI shell owned a single workspace; everything that had to be layered on
//! top of it afterwards (strip-wide regrouping, titlebar-position translation,
//! two selection APIs, a cross-workspace adoption guard) existed to simulate the
//! partition this now stores directly.
//!
//! The IPC reader mutates it from server traffic (`SessionList`,
//! `SessionCreated`, `SessionExited`) and the key-dispatch path mutates it from
//! [`crate::keybindings::LayoutAction`] tab commands. Both share it behind a
//! mutex — which is why it stays a plain data structure rather than a GPUI
//! entity, the reader thread having no `App` to hold one in — so every mutator
//! returns the session that should now be attached (or `None` when nothing
//! changed) rather than reaching for the IPC sink itself.

use std::collections::HashMap;
use std::path::PathBuf;

use scribe_common::ids::{SessionId, WorkspaceId};
use scribe_common::protocol::active_tab_index_after_departure;

use crate::tab_bar::TabData;

/// One tab in the shell's strip: the session it renders and its label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    /// The server session this tab is attached to.
    pub session_id: SessionId,
    /// The workspace the session belongs to, used when spawning sibling tabs.
    pub workspace_id: WorkspaceId,
    /// Basename of the shell or command entrypoint.
    pub shell_name: String,
    /// Native application title from OSC 0/2, when one is active.
    pub terminal_title: Option<String>,
    /// Native icon/tab title from OSC 0/1, when one is active.
    pub icon_title: Option<String>,
    /// Provider task label, set while an AI tool is working on a named task.
    /// It is a fallback when the application has not set its own title and is
    /// dropped again when the provider clears it.
    pub task_label: Option<String>,
}

impl TabEntry {
    /// A tab with no provider task label yet.
    #[must_use]
    pub fn new(session_id: SessionId, workspace_id: WorkspaceId, shell_name: String) -> Self {
        Self {
            session_id,
            workspace_id,
            shell_name,
            terminal_title: None,
            icon_title: None,
            task_label: None,
        }
    }

    /// The label the strip renders: icon title, window title, AI, then shell.
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.icon_title
            .as_deref()
            .or(self.terminal_title.as_deref())
            .or(self.task_label.as_deref())
            .unwrap_or(&self.shell_name)
    }
}

/// One region's ordered tabs plus the index of the tab it is showing.
///
/// The active index is always a valid position while the region is non-empty;
/// an empty region is dropped rather than kept with a dangling cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTabs {
    /// The region these tabs belong to.
    pub workspace_id: WorkspaceId,
    tabs: Vec<TabEntry>,
    active: usize,
}

impl WorkspaceTabs {
    /// A region showing its only tab.
    fn seeded(entry: TabEntry) -> Self {
        Self { workspace_id: entry.workspace_id, tabs: vec![entry], active: 0 }
    }

    /// Borrow this region's ordered tabs.
    #[must_use]
    pub fn tabs(&self) -> &[TabEntry] {
        &self.tabs
    }

    /// The session this region is showing.
    #[must_use]
    pub fn active_session(&self) -> Option<SessionId> {
        self.tabs.get(self.active).map(|tab| tab.session_id)
    }

    /// Number of tabs in this region.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// `true` while this region holds no tabs.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Re-point `active` at `session_id`, falling back to the first tab.
    ///
    /// Every reorder runs through this rather than adjusting the index by hand:
    /// the tab on screen must not change because its neighbours moved.
    fn keep_showing(&mut self, session_id: Option<SessionId>) {
        self.active = session_id
            .and_then(|id| self.tabs.iter().position(|tab| tab.session_id == id))
            .unwrap_or(0);
    }

    /// Remove one tab while retaining this region's shown tab.
    ///
    /// A departure before the shown tab shifts its index left, while a shown
    /// tab's departure leaves its removal slot selected: the successor wins,
    /// or the predecessor when there is no successor.
    fn depart(&mut self, index: usize) -> TabEntry {
        let previously_active_index = self.active;
        let entry = self.tabs.remove(index);
        self.active =
            active_tab_index_after_departure(self.tabs.len(), index, previously_active_index);
        entry
    }

    /// Refresh surviving entries from a `SessionList`, departing the rest.
    fn refresh_from(&mut self, incoming: &[TabEntry]) {
        let mut index = 0;
        while let Some((session_id, workspace_id)) =
            self.tabs.get(index).map(|tab| (tab.session_id, tab.workspace_id))
        {
            let Some(fresh) = incoming
                .iter()
                .find(|fresh| fresh.session_id == session_id && fresh.workspace_id == workspace_id)
                .cloned()
            else {
                self.depart(index);
                continue;
            };
            let Some(tab) = self.tabs.get_mut(index) else { break };
            *tab = fresh;
            index += 1;
        }
    }
}

/// Where one rendered tab lives: its region, its position inside that region,
/// and the session it renders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabAddress {
    /// The region the tab belongs to.
    pub workspace_id: WorkspaceId,
    /// The tab's position within that region — the index [`TabSessions::select`]
    /// and [`TabSessions::reorder`] take, never a window-global one.
    pub index: usize,
    /// The session the tab renders.
    pub session_id: SessionId,
}

/// The window's tabs, partitioned by region and ordered as the strip draws
/// them: regions left to right, tabs left to right inside each region.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabSessions {
    regions: Vec<WorkspaceTabs>,
    /// Sessions inside a tab's pane tree. They are live sessions, but never
    /// strip entries: only the tab's root session appears in `regions`.
    pane_sessions: std::collections::HashMap<SessionId, WorkspaceId>,
    /// Arrival order for all live sessions. Restore bindings use the same FIFO
    /// order as `CreateSession` answers, so a split pane cannot be reordered
    /// behind a later strip tab by the region-partitioned render model.
    live_order: Vec<SessionId>,
}

impl TabSessions {
    /// An empty strip (before the first `SessionList` arrives).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrow the regions in strip order.
    #[must_use]
    pub fn regions(&self) -> &[WorkspaceTabs] {
        &self.regions
    }

    /// Every tab in the window, in strip order.
    ///
    /// Region grouping is structural now, so this is simply the concatenation —
    /// there is no longer a regrouping pass that has to run before the strip can
    /// be drawn or reported.
    pub fn entries(&self) -> impl Iterator<Item = &TabEntry> {
        self.regions.iter().flat_map(|region| region.tabs.iter())
    }

    /// Total number of open tabs across every region.
    #[must_use]
    pub fn len(&self) -> usize {
        self.regions.iter().map(WorkspaceTabs::len).sum()
    }

    /// `true` while no session is open in any region.
    ///
    /// A region that runs out of tabs is dropped ([`Self::prune_empty`]), so an
    /// empty strip is an empty region list.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.pane_sessions.is_empty()
    }

    /// Borrow one region's tabs.
    #[must_use]
    pub fn region(&self, workspace_id: WorkspaceId) -> Option<&WorkspaceTabs> {
        self.regions.iter().find(|region| region.workspace_id == workspace_id)
    }

    /// The tab `workspace_id`'s region is showing.
    #[must_use]
    pub fn active_session_in(&self, workspace_id: WorkspaceId) -> Option<SessionId> {
        self.region(workspace_id).and_then(WorkspaceTabs::active_session)
    }

    /// The workspace a session is filed under, tab or pane, if it is open.
    #[must_use]
    pub fn workspace_of(&self, session_id: SessionId) -> Option<WorkspaceId> {
        self.region_of_tab(session_id).or_else(|| self.pane_sessions.get(&session_id).copied())
    }

    /// The workspace `session_id` holds a *strip tab* in, if it holds one.
    ///
    /// The narrow half of [`Self::workspace_of`]: a session inside a tab's pane
    /// tree is open and has a workspace, but no tab of its own.
    #[must_use]
    pub fn region_of_tab(&self, session_id: SessionId) -> Option<WorkspaceId> {
        self.entries().find(|tab| tab.session_id == session_id).map(|tab| tab.workspace_id)
    }

    /// Every live session, including panes that belong to a strip tab.
    #[must_use]
    pub fn live_session_ids(&self) -> Vec<SessionId> {
        self.live_order
            .iter()
            .copied()
            .filter(|session_id| self.workspace_of(*session_id).is_some())
            .collect()
    }

    /// Record a session that belongs inside a tab's pane tree rather than in
    /// the strip. The IPC reader calls this for a FIFO-matched pane create and
    /// reconnect seeds it from the server's per-tab pane trees.
    ///
    /// The pane trees are authoritative: a session they name gives up any strip
    /// entry it had, so a `SessionList` that arrived before the tree cannot
    /// leave the same session showing as both a tab and a pane.
    pub fn insert_pane(&mut self, session_id: SessionId, workspace_id: WorkspaceId) {
        if !self.pane_sessions.contains_key(&session_id) {
            self.remove(session_id);
        }
        self.pane_sessions.insert(session_id, workspace_id);
        self.record_live_session(session_id);
    }

    /// Turn a pane session into its region's newest strip tab.
    ///
    /// The reverse of [`Self::insert_pane`], for the one case that needs it: the
    /// session a tab was keyed by exits while its split panes keep running, so a
    /// survivor has to become the tab or the strip loses every one of them.
    pub fn promote_pane(&mut self, session_id: SessionId, shell_name: String) -> bool {
        let Some(workspace_id) = self.pane_sessions.remove(&session_id) else { return false };
        self.push(TabEntry::new(session_id, workspace_id, shell_name));
        true
    }

    /// Fold an authoritative `SessionList` into the strip, keeping the order the
    /// strip already has.
    ///
    /// The list says which sessions exist and what they are called; it does not
    /// say what order the user put them in. Overwriting the strip with the
    /// list's order threw away every drag-reorder on the next list and, because
    /// the server's list is grouped by a `HashMap` of workspaces, reshuffled a
    /// multi-region window's tabs on every reconnect. Order is client state: it
    /// is restored from the server's workspace tree (see [`Self::order_by`]) and
    /// reported back on it.
    ///
    /// Surviving tabs keep their position and take the list's fresh metadata,
    /// sessions the list no longer names are dropped, genuinely new ones are
    /// appended to their own region in list order, and each region keeps
    /// showing the tab it was showing. Returns the session the window should be
    /// attached to: `attached` when it survived the list, else the tab its own
    /// region now shows, so the keyboard stays in the region the user was in,
    /// else the first region's shown tab.
    pub fn reconcile(
        &mut self,
        incoming: Vec<TabEntry>,
        attached: Option<SessionId>,
    ) -> Option<SessionId> {
        // Read before the list is folded in: afterwards a session the list
        // dropped is filed nowhere.
        let attached_region = attached.and_then(|session_id| self.workspace_of(session_id));
        // Regions keep their strip order and lose only the tabs the list
        // dropped; a tab that moved workspace is re-filed by the append pass
        // below, so it is removed here too. A tab the list still names keeps
        // its slot and takes the list's fresh metadata.
        for region in &mut self.regions {
            // An authoritative re-file is a source-region departure, so it
            // uses the same successor-then-predecessor clamp as an optimistic
            // MoveSession or an exit.
            region.refresh_from(&incoming);
        }
        // Capture the selection after departures and before append selects any
        // new tab. This preserves the shown tab by identity, including the
        // successor chosen when the list re-filed the shown source tab.
        let showing: Vec<(WorkspaceId, Option<SessionId>)> = self
            .regions
            .iter()
            .map(|region| (region.workspace_id, region.active_session()))
            .collect();
        self.pane_sessions
            .retain(|session_id, _| incoming.iter().any(|fresh| fresh.session_id == *session_id));
        for fresh in incoming {
            if self.pane_sessions.contains_key(&fresh.session_id)
                || self.entries().any(|tab| tab.session_id == fresh.session_id)
            {
                continue;
            }
            self.record_live_session(fresh.session_id);
            self.push(fresh);
        }
        let live: std::collections::HashSet<SessionId> = self
            .entries()
            .map(|tab| tab.session_id)
            .chain(self.pane_sessions.keys().copied())
            .collect();
        self.live_order.retain(|session_id| live.contains(session_id));
        // Every region is re-pointed, not just the ones that already existed:
        // the append pass shows each tab it pushes (correct for a user opening
        // one, wrong for a rebuild), so a region the list introduces has to fall
        // back to its first tab rather than keep whichever tab landed last.
        for region in &mut self.regions {
            let previous = showing
                .iter()
                .find(|(workspace_id, _)| *workspace_id == region.workspace_id)
                .and_then(|(_, session_id)| *session_id);
            region.keep_showing(previous);
        }
        self.prune_empty();
        attached
            .filter(|id| {
                self.entries().any(|tab| tab.session_id == *id)
                    || self.pane_sessions.contains_key(id)
            })
            .or_else(|| attached_region.and_then(|region| self.active_session_in(region)))
            .or_else(|| self.regions.first().and_then(WorkspaceTabs::active_session))
    }

    /// Append a session to its own region and show it there, matching the
    /// legacy client's behaviour of switching to a freshly created tab.
    ///
    /// Returns `false` — leaving the strip untouched — when the session is
    /// already open, as a tab *or* as a pane inside one. The server re-announces
    /// `SessionCreated` as its acknowledgement of every `AttachSessions`, so a
    /// caller that attached on each announcement would loop forever; this makes
    /// the insert the only event that means "a new tab appeared". Focusing a
    /// split pane attaches it, so without the pane half of that guard the echo
    /// would promote the split back into the strip the frame after it was made.
    pub fn insert_active(&mut self, entry: TabEntry) -> bool {
        if self.pane_sessions.contains_key(&entry.session_id)
            || self.entries().any(|tab| tab.session_id == entry.session_id)
        {
            return false;
        }
        self.record_live_session(entry.session_id);
        self.push(entry);
        true
    }

    /// Append `entry` to its region, creating the region at the end of the
    /// strip when this is its first tab, and show it.
    fn push(&mut self, entry: TabEntry) {
        match self.regions.iter_mut().find(|region| region.workspace_id == entry.workspace_id) {
            Some(region) => {
                region.tabs.push(entry);
                region.active = region.tabs.len() - 1;
            }
            None => self.regions.push(WorkspaceTabs::seeded(entry)),
        }
    }

    /// Drop a session (it exited or its tab was closed).
    ///
    /// Returns the tab its region should now show, or `None` when the removed
    /// tab was not the one on screen or its region emptied out. The refocus
    /// cannot leave the region: a region's tabs are its own, so the "next tab
    /// wins, else the previous one" rule is just a clamp inside that region and
    /// no strip-adjacent tab from another region is reachable.
    pub fn remove(&mut self, session_id: SessionId) -> Option<SessionId> {
        if self.pane_sessions.remove(&session_id).is_some() {
            self.live_order.retain(|id| *id != session_id);
            return None;
        }
        let region = self
            .regions
            .iter_mut()
            .find(|region| region.tabs.iter().any(|tab| tab.session_id == session_id))?;
        let index = region.tabs.iter().position(|tab| tab.session_id == session_id)?;
        let was_active = index == region.active;
        region.depart(index);
        self.live_order.retain(|id| *id != session_id);
        if region.tabs.is_empty() {
            self.prune_empty();
            return None;
        }
        was_active.then(|| region.active_session()).flatten()
    }

    /// Show the next tab of `workspace_id`'s region, wrapping at the end.
    ///
    /// Returns the newly shown session, or `None` when the selection did not
    /// move (fewer than two tabs in the region) so the caller skips a redundant
    /// attach. The walk stays inside the region — with a window-global strip it
    /// stepped off the end into a neighbouring region's tabs, which is a switch
    /// no pane could honour without dragging the session across the boundary.
    pub fn focus_next(&mut self, workspace_id: WorkspaceId) -> Option<SessionId> {
        self.step(workspace_id, 1)
    }

    /// Show the previous tab of `workspace_id`'s region, wrapping at the start.
    pub fn focus_prev(&mut self, workspace_id: WorkspaceId) -> Option<SessionId> {
        self.step(workspace_id, -1)
    }

    /// Show the `index`-th tab (0-based) of `workspace_id`'s region, ignoring
    /// out-of-range positions the way the legacy `select_tab_N` shortcuts did.
    ///
    /// This is the only selection entry point. The window-global variant it
    /// replaces is what let a `select_tab_N` digit, a titlebar click, or a strip
    /// fallback name a tab outside the region it was aimed at.
    pub fn select(&mut self, workspace_id: WorkspaceId, index: usize) -> Option<SessionId> {
        let region = self.region_mut(workspace_id)?;
        if index >= region.tabs.len() || index == region.active {
            return None;
        }
        region.active = index;
        region.active_session()
    }

    /// Show `session_id` in its own region, whichever region that is.
    ///
    /// Returns the session when this changed what its region shows, and `None`
    /// when it was already showing (or is not open) so the caller skips a
    /// redundant attach — the same contract as [`Self::select`], which is what
    /// lets both feed `switch_tab`. Callers name a session rather than a
    /// position because a click, a notification, a pane focus, a reconnect
    /// adoption, and a strip fallback all know *which session*; with a flat
    /// strip each had to look up a window-global index first, and that lookup
    /// is what carried the selection out of the region it was aimed at.
    pub fn show(&mut self, session_id: SessionId) -> Option<SessionId> {
        let region = self
            .regions
            .iter_mut()
            .find(|region| region.tabs.iter().any(|tab| tab.session_id == session_id))?;
        let index = region.tabs.iter().position(|tab| tab.session_id == session_id)?;
        if index == region.active {
            return None;
        }
        region.active = index;
        Some(session_id)
    }

    /// Move a tab inside its own region, keeping the same tab on screen.
    ///
    /// Both positions are region-local, so a drag cannot carry a tab out of its
    /// region — the strip offset arithmetic that used to translate them is gone
    /// with the flat model. Returns `false` for an out-of-range or unchanged
    /// move so callers can skip a redundant redraw.
    pub fn reorder(&mut self, workspace_id: WorkspaceId, from: usize, to: usize) -> bool {
        let Some(region) = self.region_mut(workspace_id) else { return false };
        if from >= region.tabs.len() || to >= region.tabs.len() || from == to {
            return false;
        }
        let showing = region.active_session();
        let moved = region.tabs.remove(from);
        region.tabs.insert(to, moved);
        region.keep_showing(showing);
        true
    }

    /// Move a contiguous group to a boundary in the original strip. A session
    /// arriving, leaving or changing position during the gesture cancels it.
    pub fn move_group(
        &mut self,
        workspace_id: WorkspaceId,
        original: &[SessionId],
        group: std::ops::Range<usize>,
        boundary: usize,
    ) -> bool {
        let Some(region) = self.region_mut(workspace_id) else { return false };
        if group.is_empty()
            || group.end > region.len()
            || region.tabs.iter().map(|tab| tab.session_id).ne(original.iter().copied())
        {
            return false;
        }
        let showing = region.active_session();
        if boundary < group.start {
            let Some(tabs) = region.tabs.get_mut(boundary..group.end) else { return false };
            tabs.rotate_right(group.len());
        } else if boundary > group.end {
            let Some(tabs) = region.tabs.get_mut(group.start..boundary) else { return false };
            tabs.rotate_left(group.len());
        } else {
            return false;
        }
        region.keep_showing(showing);
        true
    }

    /// Keep each project's tabs together without changing the shown session,
    /// physical region or the launch FIFO. Arrivals follow existing members.
    pub fn group_projects(
        &mut self,
        previous: &HashMap<SessionId, PathBuf>,
        projects: &HashMap<SessionId, PathBuf>,
    ) -> bool {
        let mut changed = false;
        for region in &mut self.regions {
            let mut groups = HashMap::new();
            let moved = |tab: &TabEntry| {
                !previous.is_empty()
                    && previous.get(&tab.session_id) != projects.get(&tab.session_id)
            };
            // Surviving groups keep their places even when the first tab
            // changes directory. Only a genuinely new group goes to the end.
            for tab in region.tabs.iter().filter(|tab| !moved(tab)).chain(&region.tabs) {
                let rank = groups.len();
                groups.entry(projects.get(&tab.session_id)).or_insert(rank);
            }
            let key =
                |tab: &TabEntry| (groups.get(&projects.get(&tab.session_id)).copied(), moved(tab));
            if !region.tabs.is_sorted_by_key(key) {
                let shown = region.active_session();
                region.tabs.sort_by_key(key);
                region.keep_showing(shown);
                changed = true;
            }
        }
        changed
    }

    /// Order regions, and the tabs inside each, to match `order`.
    ///
    /// Used after a reconnect adoption: `order` is the adopted layout's
    /// left-to-right, top-to-bottom session order, so each region lands where
    /// its own region sits in the window and its tabs come back in the order the
    /// user left them. Sessions the order does not name keep their relative
    /// position at the end.
    pub fn order_by(&mut self, order: &[SessionId]) {
        let rank = |session_id: SessionId| {
            order.iter().position(|id| *id == session_id).unwrap_or(usize::MAX)
        };
        for region in &mut self.regions {
            let showing = region.active_session();
            region.tabs.sort_by_key(|tab| rank(tab.session_id));
            region.keep_showing(showing);
        }
        self.regions.sort_by_key(|region| {
            region.tabs.iter().map(|tab| rank(tab.session_id)).min().unwrap_or(usize::MAX)
        });
    }

    /// Set or reset a session's native title, returning `true` on change.
    pub fn set_title(&mut self, session_id: SessionId, title: Option<String>) -> bool {
        let title = title.filter(|title| !title.trim().is_empty());
        let Some(tab) = self.entry_mut(session_id) else { return false };
        if tab.terminal_title == title {
            return false;
        }
        tab.terminal_title = title;
        true
    }

    /// Set or reset a session's OSC 0/1 icon title.
    pub fn set_icon_title(&mut self, session_id: SessionId, title: Option<String>) -> bool {
        let title = title.filter(|title| !title.trim().is_empty());
        let Some(tab) = self.entry_mut(session_id) else { return false };
        if tab.icon_title == title {
            return false;
        }
        tab.icon_title = title;
        true
    }

    /// Re-file a session under another region, returning `true` when it moved.
    ///
    /// A session's workspace is the server's to own, but the client learns of a
    /// move first: a pane in a freshly split region adopts a session that was
    /// created through the previous region's workspace, and the client sends
    /// `ClientMessage::MoveSession` to say so. Recording it here keeps the strip
    /// in step with the region the user is actually in.
    ///
    /// The tab is appended to the target region and shown there, because the
    /// only thing that moves a session between regions is a pane in the target
    /// adopting it. Its source uses the same departure clamp as an exit or an
    /// authoritative `SessionList` re-file. A source region left empty is
    /// dropped.
    pub fn set_workspace(&mut self, session_id: SessionId, workspace_id: WorkspaceId) -> bool {
        if let Some(source) = self.pane_sessions.get_mut(&session_id) {
            if *source == workspace_id {
                return false;
            }
            *source = workspace_id;
            return true;
        }
        let Some(source) = self
            .regions
            .iter_mut()
            .find(|region| region.tabs.iter().any(|tab| tab.session_id == session_id))
        else {
            return false;
        };
        if source.workspace_id == workspace_id {
            return false;
        }
        let Some(index) = source.tabs.iter().position(|tab| tab.session_id == session_id) else {
            return false;
        };
        let mut entry = source.depart(index);
        entry.workspace_id = workspace_id;
        self.push(entry);
        self.prune_empty();
        true
    }

    /// Set or clear a session's provider task label, returning `true` when the
    /// strip changed.
    ///
    /// A blank label is treated as no label at all, matching the winit client's
    /// rule that a provider must not be able to blank a tab down to nothing.
    pub fn set_task_label(&mut self, session_id: SessionId, label: Option<&str>) -> bool {
        let label = label.map(str::trim).filter(|label| !label.is_empty());
        let Some(tab) = self.entry_mut(session_id) else { return false };
        if tab.task_label.as_deref() == label {
            return false;
        }
        tab.task_label = label.map(ToOwned::to_owned);
        true
    }

    /// Every tab's address, in the same order as [`Self::to_tab_data`].
    ///
    /// The titlebar and the in-region bars are flat rows of pixels, so a click
    /// arrives as a position in a row and has to be resolved back to a tab.
    /// Pairing the render model with these addresses is what makes that
    /// resolution total: a row position names a region and a position inside
    /// it, never a window-global index that a neighbouring region also answers
    /// to.
    pub fn addresses(&self) -> impl Iterator<Item = TabAddress> {
        self.regions.iter().flat_map(|region| {
            region.tabs.iter().enumerate().map(move |(index, tab)| TabAddress {
                workspace_id: region.workspace_id,
                index,
                session_id: tab.session_id,
            })
        })
    }

    /// Lower the strip into the titlebar's render model, in strip order.
    ///
    /// `shown` marks the tab each region is *showing* (the `Shown` tier),
    /// not one tab for the whole window: every region paints its own bar,
    /// independent of which region holds the window's focus. The client
    /// promotes the focused region's shown tab to `Focused` when it
    /// partitions the strip.
    #[must_use]
    pub fn to_tab_data(&self) -> Vec<TabData> {
        self.regions
            .iter()
            .flat_map(|region| {
                region.tabs.iter().enumerate().map(move |(index, tab)| {
                    let mut data = TabData::new(tab.display_title().to_owned());
                    data.session_id = Some(tab.session_id);
                    data.accessibility_id = tab.session_id.to_string();
                    data.shown = crate::tab_bar::TabShown::from_active(index == region.active);
                    data
                })
            })
            .collect()
    }

    /// Borrow one region mutably.
    fn region_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut WorkspaceTabs> {
        self.regions.iter_mut().find(|region| region.workspace_id == workspace_id)
    }

    /// Borrow one session's tab mutably, wherever it is filed.
    fn entry_mut(&mut self, session_id: SessionId) -> Option<&mut TabEntry> {
        self.regions
            .iter_mut()
            .flat_map(|region| region.tabs.iter_mut())
            .find(|tab| tab.session_id == session_id)
    }

    fn record_live_session(&mut self, session_id: SessionId) {
        if !self.live_order.contains(&session_id) {
            self.live_order.push(session_id);
        }
    }

    /// Drop regions that have run out of tabs, so an empty region can never be
    /// carried with a dangling cursor.
    fn prune_empty(&mut self) {
        self.regions.retain(|region| !region.tabs.is_empty());
    }

    /// Move a region's shown tab by `delta` with wraparound.
    fn step(&mut self, workspace_id: WorkspaceId, delta: isize) -> Option<SessionId> {
        let region = self.region_mut(workspace_id)?;
        let len = region.tabs.len();
        if len < 2 {
            return None;
        }
        let len_i = isize::try_from(len).unwrap_or(isize::MAX);
        let current = isize::try_from(region.active).unwrap_or(0);
        region.active = usize::try_from((current + delta).rem_euclid(len_i)).unwrap_or(0);
        region.active_session()
    }
}

#[cfg(test)]
mod tests;
