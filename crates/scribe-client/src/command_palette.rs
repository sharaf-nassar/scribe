//! Command palette overlay for the GPUI client rebuild.
//!
//! The winit client split the palette across two files: a tiny `CommandPalette`
//! state struct (query, selection, open flag) plus a GPU painter, and
//! the entry/action machinery in `main.rs` — the base action list, the profile
//! rows, the conditional "update" row, and `execute_automation_action` routing.
//! This port folds all of that into one GPUI [`CommandPaletteView`] entity: the
//! pure entry assembly ([`base_entries`], [`profile_entries`], [`build_entries`])
//! and query filter ([`filter_entries`]) stay testable, while the box is drawn
//! with GPUI elements — rounded corners, a drop shadow, an input row, and
//! hover/selected item rows — instead of hand-placed quads. Confirming a row
//! emits its [`PaletteAction`] for the shell to route.

use gpui::{
    Context, EventEmitter, FocusHandle, Rgba, Role, ScrollHandle, StyledText, div, prelude::*, px,
    relative,
};
use scribe_common::config::KeybindingsConfig;
use scribe_common::ids::{SessionId, WindowId, WorkspaceId};
use scribe_common::protocol::{AutomationAction, WorkspaceMoveOperation, WorkspaceTreeEdge};
use scribe_common::theme::ChromeColors;

use crate::{
    keybindings::{Keybinding, key_cap_label},
    layout::FocusDirection,
    search::{FindInputAction, SingleLineEditor, find_caret_layer, find_editor_visual},
    tab_bar::srgba,
    titlebar::magnifier_icon,
    workspace_drag::swap_hint_text,
};

/// What a command-palette row does when confirmed. Most rows dispatch a shared
/// [`AutomationAction`]; feature 013 adds a client-local action that opens the
/// remote-connect picker without touching the wire protocol. Ported verbatim from
/// the winit `PaletteAction`.
#[derive(Clone, Debug)]
pub enum PaletteAction {
    /// Dispatch a shared automation action (the common case).
    Automation(AutomationAction),
    /// Pick a local directory as the working directory of a new tab.
    OpenWorkspaceFolder,
    /// Focus the tab that still owns this session when the row is confirmed.
    SwitchToTab(SessionId),
    /// Swap adjacent groups by member identity, never by a stale strip index.
    MoveTabGroup { source: SessionId, neighbor: SessionId },
    /// Open the feature-013 remote-connect picker (client-local, off-wire).
    OpenRemoteConnect,
    /// Confirm leaving only this remote window.
    DisconnectRemote,
    /// Move the focused workspace into a fresh window.
    MoveWorkspaceToNewWindow,
    /// Move the focused workspace to its nearest neighbour in one direction.
    MoveWorkspace(FocusDirection),
    /// Move the focused workspace into another connected window, either
    /// inserted beside a named destination region or exchanged with it.
    ///
    /// This is the non-pointer path to the same server transaction the drag
    /// commits, so it is reachable on every platform — including the ones where
    /// no cross-surface pointer delivery is promised.
    MoveWorkspaceToWindow {
        target_window: WindowId,
        target_workspace: WorkspaceId,
        operation: WorkspaceMoveOperation,
    },
    /// Tear the focused region's shown tab out into a fresh window.
    MoveTabToNewWindow,
    /// Move the focused region's shown tab into another connected window's
    /// named region, appended as its last tab and shown there.
    MoveTabToWindow { target_window: WindowId, target_workspace: WorkspaceId },
    /// Turn the palette to its window-manager page.
    OpenWindowManager,
    /// Raise this window, or open it here when this machine is not showing it.
    /// The shell resolves which against live state when the row is confirmed.
    /// `take_control` is what the row told the user: only a row that said it
    /// takes the window from another device may do so.
    SwitchToWindow { window: WindowId, take_control: bool },
}

// `AutomationAction` (frozen scribe-common) derives neither `PartialEq` nor
// `Eq`, so compare it structurally through its derived `Debug` form — enough for
// these value-like, string/enum-only variants and the event assertions.
impl PartialEq for PaletteAction {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SwitchToTab(a), Self::SwitchToTab(b)) => a == b,
            (
                Self::MoveTabGroup { source, neighbor },
                Self::MoveTabGroup { source: other_source, neighbor: other_neighbor },
            ) => source == other_source && neighbor == other_neighbor,
            (Self::OpenWorkspaceFolder, Self::OpenWorkspaceFolder)
            | (Self::OpenRemoteConnect, Self::OpenRemoteConnect)
            | (Self::DisconnectRemote, Self::DisconnectRemote)
            | (Self::MoveWorkspaceToNewWindow, Self::MoveWorkspaceToNewWindow)
            | (Self::MoveTabToNewWindow, Self::MoveTabToNewWindow)
            | (Self::OpenWindowManager, Self::OpenWindowManager) => true,
            (
                Self::SwitchToWindow { window: aw, take_control: at },
                Self::SwitchToWindow { window: bw, take_control: bt },
            ) => aw == bw && at == bt,
            (
                Self::MoveTabToWindow { target_window: aw, target_workspace: ar },
                Self::MoveTabToWindow { target_window: bw, target_workspace: br },
            ) => aw == bw && ar == br,
            (Self::MoveWorkspace(a), Self::MoveWorkspace(b)) => a == b,
            (
                Self::MoveWorkspaceToWindow {
                    target_window: aw,
                    target_workspace: ar,
                    operation: ao,
                },
                Self::MoveWorkspaceToWindow {
                    target_window: bw,
                    target_workspace: br,
                    operation: bo,
                },
            ) => aw == bw && ar == br && ao == bo,
            (Self::Automation(a), Self::Automation(b)) => format!("{a:?}") == format!("{b:?}"),
            _ => false,
        }
    }
}

impl Eq for PaletteAction {}

impl PaletteAction {
    /// Whether both rows stand for the same thing, even if what Enter does to
    /// it changed. A window row keeps the highlight when its state changes.
    fn same_target(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SwitchToWindow { window: a, .. }, Self::SwitchToWindow { window: b, .. }) => {
                a == b
            }
            _ => self == other,
        }
    }
}

/// A short state tag shown at a row's trailing edge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteBadge {
    /// The tag text, matched against the query like the detail line.
    pub text: String,
    /// Whether the tag takes the accent colour, for a state worth noticing.
    pub accent: bool,
}

/// A single command-palette row: its display label and the action it dispatches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandPaletteEntry {
    /// The row label shown in the list and matched against the query.
    pub label: String,
    /// One dimmed explanatory line under the label, for a row whose outcome the
    /// label alone cannot state. Carries the pointer preview's own wording so
    /// the keyboard path explains a swap exactly as the drag does.
    pub detail: Option<String>,
    /// The first usable configured chord, in display order.
    shortcut: Vec<String>,
    /// A state tag for a row that stands for a thing rather than a command.
    pub badge: Option<PaletteBadge>,
    /// What Enter does to this row, for the footer hint. `None` reads "Run".
    pub confirm: Option<&'static str>,
    /// The action confirmed when the row is selected.
    pub action: PaletteAction,
}

impl CommandPaletteEntry {
    /// Build a plain entry with no explanatory line.
    #[must_use]
    pub fn new(label: impl Into<String>, action: PaletteAction) -> Self {
        Self {
            label: label.into(),
            detail: None,
            shortcut: Vec::new(),
            badge: None,
            confirm: None,
            action,
        }
    }

    /// Add the explanatory line under the label.
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Resolve on open so a changed shortcut never requires a restart.
    pub fn set_shortcut(&mut self, keys: &KeybindingsConfig) {
        let PaletteAction::Automation(action) = &self.action else { return };
        let configured = match action {
            AutomationAction::OpenSettings => &keys.settings,
            AutomationAction::OpenFind => &keys.find,
            AutomationAction::NewTab => &keys.new_tab,
            AutomationAction::NewClaudeTab => &keys.new_claude_tab,
            AutomationAction::NewClaudeResumeTab => &keys.new_claude_resume_tab,
            AutomationAction::NewCodexTab => &keys.new_codex_tab,
            AutomationAction::NewCodexResumeTab => &keys.new_codex_resume_tab,
            AutomationAction::SplitVertical => &keys.split_vertical,
            AutomationAction::SplitHorizontal => &keys.split_horizontal,
            AutomationAction::ClosePane => &keys.close_pane,
            AutomationAction::CloseTab => &keys.close_tab,
            AutomationAction::NewWindow => &keys.new_window,
            _ => return,
        };
        self.shortcut = configured
            .as_slice()
            .iter()
            .find(|combo| Keybinding::parse(combo).is_some())
            .map(|combo| combo.split('+').map(|key| key_cap_label(key.trim())).collect())
            .unwrap_or_default();
    }

    /// Build an entry that dispatches a shared [`AutomationAction`].
    #[must_use]
    pub fn automation(label: impl Into<String>, action: AutomationAction) -> Self {
        Self::new(label, PaletteAction::Automation(action))
    }
}

/// One connected sibling window this window may move a workspace into, already
/// reduced to the single destination region the palette offers.
///
/// The destination is resolved by the caller (the shell knows which windows are
/// connected and which region each of them shows), so the row assembly below
/// stays pure and the offered targets are deterministic rather than
/// pointer-dependent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceMoveTarget {
    /// The destination window.
    pub window: WindowId,
    /// The destination region inside it.
    pub workspace: WorkspaceId,
    /// Its display name, when it has a usable one.
    pub workspace_name: Option<String>,
}

impl WorkspaceMoveTarget {
    fn label(&self) -> String {
        self.workspace_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| "workspace".to_owned(), ToOwned::to_owned)
    }
}

/// The per-window move rows: one deterministic edge insert and one centre swap
/// for every eligible destination, in the order the caller resolved them.
#[must_use]
pub fn workspace_move_entries(targets: &[WorkspaceMoveTarget]) -> Vec<CommandPaletteEntry> {
    targets
        .iter()
        .flat_map(|target| {
            let label = target.label();
            let window = target.window;
            let workspace = target.workspace;
            [
                CommandPaletteEntry::new(
                    format!("Move workspace right of {label} in {window}"),
                    PaletteAction::MoveWorkspaceToWindow {
                        target_window: window,
                        target_workspace: workspace,
                        operation: WorkspaceMoveOperation::InsertAtEdge {
                            edge: WorkspaceTreeEdge::Right,
                        },
                    },
                ),
                CommandPaletteEntry::new(
                    format!("Swap workspace with {label} in {window}"),
                    PaletteAction::MoveWorkspaceToWindow {
                        target_window: window,
                        target_workspace: workspace,
                        operation: WorkspaceMoveOperation::Swap,
                    },
                )
                // The same sentence the centre drop zone paints, so the two
                // paths cannot describe one operation differently.
                .with_detail(swap_hint_text(target.workspace_name.as_deref())),
            ]
        })
        .collect()
}

/// The tab-move rows offered once the server negotiated tab transfer: tear the
/// shown tab into a new window, then one "move into" row per eligible sibling
/// window's focused region. The non-pointer path to the same transactions the
/// tab drag commits, reachable on every platform.
#[must_use]
pub fn tab_move_entries(targets: &[WorkspaceMoveTarget]) -> Vec<CommandPaletteEntry> {
    std::iter::once(CommandPaletteEntry::new(
        "Move tab to new window",
        PaletteAction::MoveTabToNewWindow,
    ))
    .chain(targets.iter().map(|target| {
        CommandPaletteEntry::new(
            format!("Move tab to {} in {}", target.label(), target.window),
            PaletteAction::MoveTabToWindow {
                target_window: target.window,
                target_workspace: target.workspace,
            },
        )
    }))
    .collect()
}

/// Names the verbs a user may search by, since the label names only the noun.
const WINDOW_MANAGER_DETAIL: &str = "Switch, open, or take over any window on this machine";

/// The fixed base command-palette rows, in display order. Ported verbatim from
/// the winit `base_command_palette_entries`, including the feature-013
/// client-local "Connect to remote machine…" row.
#[must_use]
pub fn base_entries() -> Vec<CommandPaletteEntry> {
    vec![
        CommandPaletteEntry::automation("Open Settings", AutomationAction::OpenSettings),
        CommandPaletteEntry::automation("Find in Scrollback", AutomationAction::OpenFind),
        CommandPaletteEntry::automation("New Tab", AutomationAction::NewTab),
        CommandPaletteEntry::automation("New Claude Tab", AutomationAction::NewClaudeTab),
        CommandPaletteEntry::automation("Resume Claude Tab", AutomationAction::NewClaudeResumeTab),
        CommandPaletteEntry::automation("New Codex Tab", AutomationAction::NewCodexTab),
        CommandPaletteEntry::automation("Resume Codex Tab", AutomationAction::NewCodexResumeTab),
        CommandPaletteEntry::automation("Split Pane Vertical", AutomationAction::SplitVertical),
        CommandPaletteEntry::automation("Split Pane Horizontal", AutomationAction::SplitHorizontal),
        CommandPaletteEntry::automation("Close Pane", AutomationAction::ClosePane),
        CommandPaletteEntry::automation("Close Tab", AutomationAction::CloseTab),
        CommandPaletteEntry::automation("New Window", AutomationAction::NewWindow),
        CommandPaletteEntry::new("Window manager…", PaletteAction::OpenWindowManager)
            .with_detail(WINDOW_MANAGER_DETAIL),
        CommandPaletteEntry::new(
            "Move workspace to new window",
            PaletteAction::MoveWorkspaceToNewWindow,
        ),
        CommandPaletteEntry::new(
            "Move workspace left",
            PaletteAction::MoveWorkspace(FocusDirection::Left),
        ),
        CommandPaletteEntry::new(
            "Move workspace right",
            PaletteAction::MoveWorkspace(FocusDirection::Right),
        ),
        CommandPaletteEntry::new(
            "Move workspace up",
            PaletteAction::MoveWorkspace(FocusDirection::Up),
        ),
        CommandPaletteEntry::new(
            "Move workspace down",
            PaletteAction::MoveWorkspace(FocusDirection::Down),
        ),
        CommandPaletteEntry::new("Connect to remote machine…", PaletteAction::OpenRemoteConnect),
    ]
}

/// The "Switch Profile" rows for `profile_names`, tagging the active one. Ported
/// from the winit `profile_command_palette_entries` with the global profile
/// lookup lifted to the caller so the assembly stays pure and testable.
#[must_use]
pub fn profile_entries(
    profile_names: &[String],
    active_profile: Option<&str>,
) -> Vec<CommandPaletteEntry> {
    profile_names
        .iter()
        .map(|name| {
            let mut label = format!("Switch Profile: {name}");
            if active_profile == Some(name.as_str()) {
                label.push_str(" (active)");
            }
            CommandPaletteEntry::automation(
                label,
                AutomationAction::SwitchProfile { name: name.clone() },
            )
        })
        .collect()
}

/// Assemble the full entry list: the base rows, the per-window move rows for
/// every eligible destination, then the conditional "Update Scribe to
/// v{version}" row when an update is available, then the profile rows.
/// Ported from the winit `command_palette_entries`.
#[must_use]
pub fn build_entries(
    update_available: Option<&str>,
    profile_names: &[String],
    active_profile: Option<&str>,
    move_targets: &[WorkspaceMoveTarget],
) -> Vec<CommandPaletteEntry> {
    let mut entries = base_entries();
    entries.extend(workspace_move_entries(move_targets));
    if let Some(version) = update_available {
        entries.push(CommandPaletteEntry::automation(
            format!("Update Scribe to v{version}"),
            AutomationAction::OpenUpdateDialog,
        ));
    }
    entries.extend(profile_entries(profile_names, active_profile));
    entries
}

/// Preserve literal matches first, then offer commands matching all query words.
#[must_use]
pub fn filter_entries(entries: &[CommandPaletteEntry], query: &str) -> Vec<CommandPaletteEntry> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return entries.to_vec();
    }
    let words: Vec<_> = needle.split_whitespace().collect();
    let mut direct = Vec::new();
    let mut partial = Vec::new();
    for entry in entries {
        let label = entry.label.to_lowercase();
        if label.contains(&needle) {
            direct.push(entry.clone());
        } else {
            let badge = entry.badge.as_ref().map_or("", |badge| badge.text.as_str());
            let detail =
                format!("{} {badge}", entry.detail.as_deref().unwrap_or_default()).to_lowercase();
            if words.iter().all(|word| label.contains(word) || detail.contains(word)) {
                partial.push(entry.clone());
            }
        }
    }
    direct.extend(partial);
    direct
}

/// What the palette is listing. One view serves both, so the window manager
/// keeps the palette's search field, navigation and key handling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PalettePage {
    /// Every command, tab and profile.
    #[default]
    Commands,
    /// The window manager: every window the server holds.
    Windows,
}

impl PalettePage {
    const fn placeholder(self) -> &'static str {
        match self {
            Self::Commands => "Search commands, tabs, and profiles",
            Self::Windows => "Search windows by workspace, device, or state",
        }
    }

    /// The plural noun for what the list holds.
    const fn noun(self) -> &'static str {
        match self {
            Self::Commands => "commands",
            Self::Windows => "windows",
        }
    }
}

/// Events the command palette emits for the shell to act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandPaletteEvent {
    /// A row was confirmed; route its [`PaletteAction`].
    Execute(PaletteAction),
    /// The palette was dismissed (Escape or backdrop click) without a choice.
    Dismissed,
}

/// Resolved GPUI colours for the palette box.
#[derive(Clone, Copy)]
pub struct CommandPaletteColors {
    /// Box background.
    pub bg: Rgba,
    /// Input field background.
    pub input_bg: Rgba,
    /// Border / accent colour.
    pub border: Rgba,
    /// Header text.
    pub header_fg: Rgba,
    /// Query text.
    pub query_fg: Rgba,
    /// Placeholder text (dimmed).
    pub placeholder_fg: Rgba,
    /// Item text.
    pub item_fg: Rgba,
    /// Selected-row background.
    pub selection_bg: Rgba,
    /// Selected-row text.
    pub selection_fg: Rgba,
    /// Hovered-row background.
    pub hover_bg: Rgba,
}

impl From<&ChromeColors> for CommandPaletteColors {
    fn from(chrome: &ChromeColors) -> Self {
        let ink = srgba(chrome.tab_text_active);
        let accent = srgba(chrome.accent);
        Self {
            bg: with_alpha(srgba(chrome.tab_bar_active_bg), 1.0),
            input_bg: with_alpha(ink, 0.035),
            border: accent,
            header_fg: with_alpha(ink, 0.76),
            query_fg: ink,
            placeholder_fg: with_alpha(ink, 0.70),
            item_fg: with_alpha(ink, 0.92),
            selection_bg: with_alpha(accent, 0.19),
            selection_fg: ink,
            hover_bg: with_alpha(ink, 0.075),
        }
    }
}

/// The command palette view: an entry list, a live query filter, a highlighted
/// selection, and keyboard/click confirmation. Ported from the winit
/// `CommandPalette` state plus the `main.rs` entry/routing machinery.
pub struct CommandPaletteView {
    colors: CommandPaletteColors,
    page: PalettePage,
    /// The full, unfiltered entry list (rebuilt when the palette opens).
    entries: Vec<CommandPaletteEntry>,
    editor: SingleLineEditor,
    /// Both rendering and confirmation index this same list.
    matches: Vec<CommandPaletteEntry>,
    scroll: ScrollHandle,
    /// Index of the highlighted row within the filtered list.
    selected: usize,
    focus_handle: FocusHandle,
}

impl EventEmitter<CommandPaletteEvent> for CommandPaletteView {}

impl gpui::Focusable for CommandPaletteView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CommandPaletteView {
    /// Build a palette over `entries` with an empty query.
    pub fn new(
        colors: CommandPaletteColors,
        page: PalettePage,
        entries: Vec<CommandPaletteEntry>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            colors,
            page,
            matches: entries.clone(),
            entries,
            editor: SingleLineEditor::default(),
            selected: 0,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        }
    }

    /// Replace the entry list and reset the query/selection (called on open).
    pub fn set_entries(&mut self, entries: Vec<CommandPaletteEntry>, cx: &mut Context<Self>) {
        self.entries = entries;
        self.clear_query(cx);
    }

    /// Replace the entry list under an open palette, keeping the query and the
    /// highlighted row.
    ///
    /// The window manager lists live state, so its rows change while it is
    /// open. The highlight follows its row by action rather than by index: a
    /// window appearing above it must not change what Enter is about to do.
    pub fn refresh_entries(&mut self, entries: Vec<CommandPaletteEntry>, cx: &mut Context<Self>) {
        if entries == self.entries {
            return;
        }
        let selected = self.matches.get(self.selected).map(|entry| entry.action.clone());
        self.entries = entries;
        self.matches = filter_entries(&self.entries, self.query());
        let index = selected
            .and_then(|action| {
                self.matches.iter().position(|entry| entry.action.same_target(&action))
            })
            .unwrap_or_else(|| self.selected.min(self.matches.len().saturating_sub(1)));
        self.select(index, cx);
    }

    /// Which list this palette shows.
    #[must_use]
    pub const fn page(&self) -> PalettePage {
        self.page
    }

    /// Highlight the row at `index` in the filtered list, clamped to its end.
    pub fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select(index.min(self.matches.len().saturating_sub(1)), cx);
    }

    /// The current query string.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.editor.text
    }

    /// The rows matching the current query (the visible list).
    #[must_use]
    pub fn filtered(&self) -> Vec<CommandPaletteEntry> {
        self.matches.clone()
    }

    /// The highlighted index within the filtered list.
    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// Append a typed character to the query and reset the selection.
    pub fn push_char(&mut self, c: char, cx: &mut Context<Self>) {
        self.push_str(c.encode_utf8(&mut [0; 4]), cx);
    }

    /// Append pasted text, dropping control characters so a multi-line clipboard
    /// payload collapses into the filter string. Ported from the winit
    /// `push_str`.
    pub fn push_str(&mut self, s: &str, cx: &mut Context<Self>) {
        if self.editor.replace_selection(s) {
            self.refilter(cx);
        }
    }

    /// Remove the last query character and reset the selection.
    pub fn pop_char(&mut self, cx: &mut Context<Self>) {
        self.edit(FindInputAction::Backspace { word: false }, cx);
    }

    pub fn clear_query(&mut self, cx: &mut Context<Self>) {
        self.editor = SingleLineEditor::default();
        self.refilter(cx);
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        self.matches = filter_entries(&self.entries, self.query());
        self.select(0, cx);
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    /// Use the find field's editing rules, without starting a scrollback search.
    pub fn edit(&mut self, action: FindInputAction, cx: &mut Context<Self>) {
        let changed = match action {
            FindInputAction::Backspace { word } => self.editor.backspace(word),
            FindInputAction::Delete { word } => self.editor.delete(word),
            FindInputAction::DeleteToStart => self.editor.delete_to_start(),
            FindInputAction::DeleteToEnd => self.editor.delete_to_end(),
            FindInputAction::Insert(text) => self.editor.replace_selection(&text),
            _ => {
                let moved = match action {
                    FindInputAction::MoveLeft(m) => self.editor.move_left(m),
                    FindInputAction::MoveRight(m) => self.editor.move_right(m),
                    FindInputAction::MoveStart { extend } => self.editor.move_to(0, extend),
                    FindInputAction::MoveEnd { extend } => {
                        self.editor.move_to(self.editor.text.len(), extend)
                    }
                    FindInputAction::SelectAll => self.editor.select_all(),
                    _ => false,
                };
                if moved {
                    cx.notify();
                }
                return;
            }
        };
        if changed {
            self.refilter(cx);
        }
    }

    pub fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) -> Option<String> {
        if !cut {
            return self.editor.selected_text().map(str::to_owned);
        }
        let text = self.editor.cut()?;
        self.refilter(cx);
        Some(text)
    }

    /// Move the selection to the next row (wrapping), within the filtered list.
    pub fn next_item(&mut self, cx: &mut Context<Self>) {
        self.select((self.selected + 1) % self.matches.len().max(1), cx);
    }

    /// Move the selection to the previous row (wrapping), within the filtered
    /// list.
    pub fn prev_item(&mut self, cx: &mut Context<Self>) {
        let count = self.matches.len().max(1);
        self.select((self.selected + count - 1) % count, cx);
    }

    /// Confirm the highlighted row, emitting [`CommandPaletteEvent::Execute`].
    /// A no-op when the filtered list is empty.
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.matches.get(self.selected) {
            cx.emit(CommandPaletteEvent::Execute(entry.action.clone()));
        }
    }

    /// Dismiss the palette without a choice, clearing the query and selection so
    /// a later reopen starts fresh.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        self.clear_query(cx);
        cx.emit(CommandPaletteEvent::Dismissed);
    }

    fn render_item(
        &self,
        index: usize,
        entry: &CommandPaletteEntry,
        show_keys: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let colors = self.colors;
        let selected = index == self.selected;
        let label = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(div().child(entry.label.clone()))
            .children(
                entry
                    .detail
                    .clone()
                    .map(|detail| div().text_xs().text_color(colors.placeholder_fg).child(detail)),
            );
        div()
            .id(("palette-item", index))
            .role(Role::ListBoxOption)
            .aria_label(entry.label.clone())
            .aria_selected(selected)
            .when_some(entry.detail.clone(), gpui::StatefulInteractiveElement::aria_description)
            .when(!entry.shortcut.is_empty(), |row| row.aria_keyshortcuts(entry.shortcut.join("+")))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .min_h(px(38.0))
            .py_1()
            .px_3()
            .rounded(px(3.0))
            .border_l_2()
            .border_color(Rgba::default())
            .cursor_pointer()
            .text_sm()
            .text_color(colors.item_fg)
            .when(selected, |row| {
                row.aria_active_descendant()
                    .bg(colors.selection_bg)
                    .border_color(colors.border)
                    .text_color(colors.selection_fg)
            })
            .when(!selected, |row| row.hover(move |s| s.bg(colors.hover_bg)))
            .active(move |s| s.bg(colors.selection_bg))
            .child(label)
            .when_some(entry.badge.as_ref(), |row, badge| {
                // The accent tag is the one thing in the list that says "this
                // window is not on your screen", so it keeps full strength.
                let ink = if badge.accent { colors.border } else { colors.header_fg };
                row.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(with_alpha(ink, if badge.accent { 0.55 } else { 0.22 }))
                        .text_xs()
                        .text_color(ink)
                        .child(badge.text.clone()),
                )
            })
            .when(show_keys && !entry.shortcut.is_empty(), |row| {
                row.child(
                    div()
                        .flex_none()
                        .flex()
                        .gap_1()
                        .children(entry.shortcut.iter().map(|key| keycap(key.clone(), colors))),
                )
            })
            // Confirms the row that was pressed, not whichever row holds this
            // index by the time the click lands: a live list can refresh between
            // the press and the release.
            .on_click(cx.listener({
                let action = entry.action.clone();
                move |_, _, _win, ctx| ctx.emit(CommandPaletteEvent::Execute(action.clone()))
            }))
            .into_any_element()
    }

    fn search_bar(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let colors = self.colors;
        let empty = self.query().is_empty();
        let placeholder = self.page.placeholder();
        let visual = find_editor_visual(&self.editor, colors.border);
        let text = StyledText::new(if empty { placeholder } else { self.query() }.to_owned())
            .with_highlights(visual.highlights);
        let layout = text.layout().clone();
        let input = div()
            .id("palette-query")
            .role(Role::SearchInput)
            .aria_label(match self.page {
                PalettePage::Commands => "Command search",
                PalettePage::Windows => "Window search",
            })
            .aria_value(self.query().to_owned())
            .aria_placeholder(placeholder)
            .relative()
            .flex_1()
            .min_w_0()
            .truncate()
            .cursor_text()
            .text_color(if empty { colors.placeholder_fg } else { colors.query_fg })
            .child(text)
            .when_some(visual.caret, |input, caret| {
                input.child(find_caret_layer(layout, caret, colors.border))
            });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .h(px(54.0))
            .bg(colors.input_bg)
            .border_b_1()
            .border_color(with_alpha(colors.item_fg, 0.14))
            .child(magnifier_icon(colors.border))
            // Names the page, so a list of windows is not mistaken for commands.
            .when(self.page == PalettePage::Windows, |bar| {
                bar.child(keycap("Windows".into(), colors))
            })
            .child(input)
            .child(
                div()
                    .id("palette-dismiss")
                    .role(Role::Button)
                    .aria_label("Dismiss command palette")
                    .aria_keyshortcuts("Escape")
                    .cursor_pointer()
                    .rounded(px(3.0))
                    .hover(move |s| s.bg(colors.hover_bg))
                    .child(keycap("Esc".into(), colors))
                    .on_click(cx.listener(|this, _, _, ctx| this.dismiss(ctx))),
            )
            .into_any_element()
    }

    fn results(&self, show_keys: bool, cx: &Context<Self>) -> gpui::AnyElement {
        if self.matches.is_empty() {
            return div()
                .id("palette-empty")
                .role(Role::Status)
                .p_4()
                .flex()
                .items_center()
                .justify_between()
                .text_sm()
                .text_color(self.colors.item_fg)
                .child(format!("No matching {}", self.page.noun()))
                .child(
                    div()
                        .id("clear-query")
                        .role(Role::Button)
                        .cursor_pointer()
                        .text_color(self.colors.border)
                        .hover(gpui::Styled::underline)
                        .child("Clear search")
                        .on_click(cx.listener(|this, _, _, ctx| this.clear_query(ctx))),
                )
                .into_any_element();
        }
        div()
            .id("palette-results")
            .role(Role::ListBox)
            .aria_label(match self.page {
                PalettePage::Commands => "Commands",
                PalettePage::Windows => "Windows",
            })
            .flex()
            .flex_col()
            .min_h_0()
            .max_h(px(304.0))
            .my_1p5()
            .mx_1p5()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(
                self.matches
                    .iter()
                    .enumerate()
                    .map(|(i, entry)| self.render_item(i, entry, show_keys, cx)),
            )
            .into_any_element()
    }

    fn footer(&self) -> gpui::AnyElement {
        let colors = self.colors;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .h(px(40.0))
            .text_xs()
            .text_color(colors.header_fg)
            .bg(colors.input_bg)
            .border_t_1()
            .border_color(with_alpha(colors.item_fg, 0.14))
            .child(keycap("↑ ↓".into(), colors))
            .child("Select")
            .child(div().ml_2().child(keycap("Enter".into(), colors)))
            // A window row says what Enter does to that window, which differs
            // by where it is open; taking control must never read as "Run".
            .child(self.matches.get(self.selected).and_then(|entry| entry.confirm).unwrap_or("Run"))
            .child(div().flex_1())
            .child(format!("{} of {}", self.selected + 1, self.matches.len()))
            .into_any_element()
    }
}

fn keycap(label: String, colors: CommandPaletteColors) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(21.0))
        .min_w(px(21.0))
        .px_1p5()
        .rounded(px(3.0))
        .border_1()
        .border_color(with_alpha(colors.item_fg, 0.16))
        .bg(with_alpha(colors.item_fg, 0.045))
        .text_xs()
        .text_color(colors.header_fg)
        .child(label)
}

impl Render for CommandPaletteView {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size = window.viewport_size();
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .bg(Rgba { a: 0.45, ..Rgba::default() })
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, _, ctx| {
                    ctx.stop_propagation();
                    this.dismiss(ctx);
                }),
            )
            .child(
                div()
                    .id("command-palette")
                    .track_focus(&self.focus_handle)
                    .role(Role::Dialog)
                    .aria_label(match self.page {
                        PalettePage::Commands => "Command palette",
                        PalettePage::Windows => "Window manager",
                    })
                    .mt(size.height * 0.12)
                    .w(px(600.0))
                    .max_w(relative(0.94))
                    .max_h(relative(0.82))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(self.colors.bg)
                    .border_1()
                    .border_color(with_alpha(self.colors.item_fg, 0.23))
                    .rounded(px(5.0))
                    .on_mouse_down(gpui::MouseButton::Left, |_, _, ctx| ctx.stop_propagation())
                    .child(self.search_bar(cx))
                    .child(self.results(size.width >= px(460.0), cx))
                    .when(!self.matches.is_empty(), |panel| panel.child(self.footer())),
            )
    }
}

/// Return `color` with a replaced alpha channel.
fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

#[cfg(test)]
mod tests;
