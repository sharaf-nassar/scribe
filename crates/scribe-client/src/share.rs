//! What this window shows about the other devices using it.
//!
//! A window shared across machines, where every attached machine types, is
//! mirrored from the server's full-state
//! [`ShareRoster`](scribe_common::protocol::ServerMessage::ShareRoster) into a
//! [`ShareState`]: the roster panel and the status bar's presence badge.
//!
//! A phone is not a window participant. It reaches one session, and when it
//! takes control of that session this machine's typing there is refused until
//! it takes the session back. The session-control inventory carries those
//! holders, any request awaiting this machine's answer as a
//! [`ControlRequestPrompt`], and every connected device for the status bar
//! and tab marks.
//!
//! [`ShareChrome`] is the live-path aggregate the client shell owns: the IPC
//! reader folds the roster, the inventory and `ShareEnded` into it, the key
//! path runs every keystroke through [`ShareChrome::intercept_session_key`]
//! before the terminal encoder, and the render pass lowers it with
//! [`share_overlay`].

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{AnyElement, Rgba, div, prelude::*, px};
use scribe_common::config::SharingMode;
use scribe_common::ids::{SessionId, WindowId};
use scribe_common::protocol::{
    ClientMessage, ParticipantInfo, SessionDevice, SessionDeviceRole, ShareEndReason,
};
use scribe_common::theme::ChromeColors;

use crate::status_bar::{DevicePresenceData, SharePresenceData};
use crate::tab_bar::TabDevice;
use crate::tab_bar::srgba;

/// How long a transient control hint / denied notice stays on screen before the
/// idle-wake loop clears it.
pub const HINT_DURATION: Duration = Duration::from_secs(5);

/// What this machine decides about a phone's control of one session. Kept as
/// a small `PartialEq` enum so the key logic is testable without building a
/// [`ClientMessage`]; [`ControlIntent::into_message`] performs the mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlIntent {
    /// Take a session back from the phone that controls it.
    ReclaimSession { session_id: SessionId },
    /// Answer a phone's request for control of one session.
    DecideSession { session_id: SessionId, request_id: u64, accept: bool },
}

impl ControlIntent {
    /// Lower the intent to its [`ClientMessage`].
    #[must_use]
    pub fn into_message(self) -> ClientMessage {
        match self {
            Self::ReclaimSession { session_id } => ClientMessage::ReclaimSession { session_id },
            Self::DecideSession { session_id, request_id, accept } => {
                ClientMessage::SessionControlDecision { session_id, request_id, accept }
            }
        }
    }
}

/// The latest [`ShareRoster`](scribe_common::protocol::ServerMessage::ShareRoster)
/// for the client's window, mirrored so the UI can render who is attached.
/// Absent on the client whenever the window is not shared.
#[derive(Debug, Clone)]
pub struct ShareState {
    /// The shared window's id.
    pub window_id: WindowId,
    /// The complete current participant roster (server order, by join).
    pub participants: Vec<ParticipantInfo>,
    /// The window's active sharing mode.
    pub mode: SharingMode,
}

impl ShareState {
    /// Number of attached participants (owner + remotes).
    #[must_use]
    pub fn participant_count(&self) -> usize {
        self.participants.len()
    }

    /// Whether more than one machine is attached — the trigger for the
    /// roster panel and the presence badge.
    #[must_use]
    pub fn is_multi(&self) -> bool {
        self.participants.len() > 1
    }

    /// The roster rows the presence panel draws, in the server's join order.
    #[must_use]
    pub fn roster_rows(&self) -> Vec<RosterRow> {
        self.participants
            .iter()
            .map(|p| RosterRow { label: p.device_name.clone(), is_local: p.is_local })
            .collect()
    }
}

/// One rendered line of the share-presence panel: a participant's label, and
/// whether it is this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RosterRow {
    /// The device's display label.
    pub label: String,
    /// `true` for the owning machine's own entry.
    pub is_local: bool,
}

/// What the status bar says about connected phones and tablets, or `None`
/// when there are none. `title` names a session of this window and answers
/// `None` for one that belongs to another.
#[must_use]
pub fn device_presence(
    devices: &[SessionDevice],
    title: impl Fn(SessionId) -> Option<String>,
) -> Option<DevicePresenceData> {
    let first = devices.first()?;
    let here = |device: &SessionDevice| device.session_id.and_then(&title);
    let controller = devices
        .iter()
        .find(|device| device.role == SessionDeviceRole::Controlling && here(device).is_some());
    let others = devices.len() - 1;
    let badge = match (controller, others) {
        (Some(holder), 0) => format!("{} has control", holder.device_name),
        (Some(holder), _) => format!("{} has control \u{00B7} {others} more", holder.device_name),
        (None, 0) => format!("{} connected", first.device_name),
        (None, _) => format!("{} devices connected", devices.len()),
    };
    let mut lines: Vec<String> =
        devices.iter().map(|device| device_line(device, here(device))).collect();
    if controller.is_some() {
        lines.push("Press a key in that session, then Enter, to take it back.".to_owned());
    }
    Some(DevicePresenceData { badge, lines, controlled: controller.is_some() })
}

/// One hover line for a connected device: what it is doing, and in which of
/// this window's sessions when `title` names one.
fn device_line(device: &SessionDevice, title: Option<String>) -> String {
    let name = &device.device_name;
    let Some(title) = title else {
        return if device.session_id.is_some() {
            format!("{name} has a session open in another window")
        } else {
            format!("{name} is connected")
        };
    };
    match device.role {
        SessionDeviceRole::Viewing => format!("{name} is viewing {title}"),
        SessionDeviceRole::Sharing => format!("{name} can type in {title}"),
        SessionDeviceRole::Requesting => format!("{name} asks for control of {title}"),
        SessionDeviceRole::Controlling => format!("{name} has control of {title}"),
    }
}

/// How the server names the owning machine's own roster entry. Its label is
/// already self-describing, so [`RosterRow::text`] does not repeat the marker.
const OWN_MACHINE_LABEL: &str = "this machine";

impl RosterRow {
    /// The full row text drawn in the panel.
    #[must_use]
    pub fn text(&self) -> String {
        let mut text = self.label.clone();
        if self.is_local && self.label != OWN_MACHINE_LABEL {
            text.push_str(" \u{00B7} this machine");
        }
        text
    }
}

/// A transient, non-intrusive notice: who controls the session a key was just
/// pressed in and how to take it back, or why sharing ended. It neither dims
/// nor freezes the window; output keeps streaming live behind it.
#[derive(Debug, Clone)]
pub struct ControlHint {
    text: String,
    expires_at: Instant,
}

impl ControlHint {
    /// Build a hint that expires after [`HINT_DURATION`].
    #[must_use]
    pub fn new(text: String) -> Self {
        Self { text, expires_at: Instant::now() + HINT_DURATION }
    }

    /// The hint text drawn in the strip.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The instant this hint should be cleared (for the idle-wake deadline).
    #[must_use]
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// Whether this hint has outlived [`HINT_DURATION`].
    #[must_use]
    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }
}

/// A phone's pending request for control of one session, which this machine
/// must grant or deny. Modal while set: Enter grants, Esc denies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRequestPrompt {
    session_id: SessionId,
    request_id: u64,
    device: String,
}

impl ControlRequestPrompt {
    /// Build the prompt for a request in the session-control inventory.
    #[must_use]
    pub fn for_session(request: &scribe_common::protocol::SessionControlRequest) -> Self {
        Self {
            session_id: request.session_id,
            request_id: request.request_id,
            device: request.device_name.clone(),
        }
    }

    /// Banner headline: `<device> wants control of a session`.
    #[must_use]
    pub fn headline(&self) -> String {
        format!("{} wants control of a session", self.device)
    }

    /// The grant/deny hint drawn under the headline.
    #[must_use]
    pub fn hint() -> &'static str {
        "Press Enter to grant \u{00B7} Esc to deny"
    }

    /// The intent for the user's decision: `accept = true` hands the session
    /// to the phone, `false` denies.
    #[must_use]
    pub fn answer(&self, accept: bool) -> ControlIntent {
        ControlIntent::DecideSession {
            session_id: self.session_id,
            request_id: self.request_id,
            accept,
        }
    }
}

/// The framework-neutral key the share surfaces react to. The GPUI shell lowers
/// a `KeyDownEvent` into this shape so the decision table below stays testable
/// without a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKey {
    /// Grants a pending request, or takes a session back from its hint.
    Enter,
    /// Denies a pending request.
    Escape,
    /// Anything else — suppressed while a share surface owns the keyboard.
    Other,
}

/// What the shell must do with a keystroke the share surfaces looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKeyOutcome {
    /// No share surface claims the key; it continues to the terminal encoder.
    Passthrough,
    /// The key was consumed and produced no wire traffic (a key pressed in a
    /// session a phone controls, or while the grant/deny prompt is modal).
    Suppressed,
    /// The key was consumed and the shell must send this control intent.
    Emit(ControlIntent),
}

/// Live sharing state of the client's window: the mirrored roster, the
/// connected devices, the sessions phones control, the pending grant/deny
/// prompt and the transient hint. Owned by the shell behind a mutex, written
/// by the IPC reader and read by the key path and the render pass.
#[derive(Debug, Default)]
pub struct ShareChrome {
    /// Every phone or tablet connected to this machine, as last reported.
    devices: Vec<SessionDevice>,
    session_holders: HashMap<SessionId, String>,
    session_hint: Option<SessionId>,
    state: Option<ShareState>,
    prompt: Option<ControlRequestPrompt>,
    hint: Option<ControlHint>,
    /// This connection's own seat in the roster, from `Welcome`.
    self_id: Option<u64>,
}

impl ShareChrome {
    /// A client that is not part of any share yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Start a connection's state over: record the seat its `Welcome` named
    /// and forget what the last one reported about phones, since a fresh
    /// inventory follows.
    pub fn set_self_id(&mut self, participant_id: Option<u64>) {
        self.self_id = participant_id;
        self.state = None;
        self.devices.clear();
        self.session_holders.clear();
        self.session_hint = None;
    }

    /// Mirror a full session-control inventory. The prompt follows the
    /// inventory's first pending request, so a granted, denied, cancelled or
    /// lapsed request clears it on the next notice.
    pub fn set_session_controls(
        &mut self,
        holders: Vec<scribe_common::protocol::SessionInputHolder>,
        requests: &[scribe_common::protocol::SessionControlRequest],
        devices: Vec<SessionDevice>,
    ) {
        self.devices = devices;
        self.session_holders =
            holders.into_iter().map(|holder| (holder.session_id, holder.device_name)).collect();
        if self.session_hint.is_some_and(|session| !self.session_holders.contains_key(&session)) {
            self.session_hint = None;
            self.hint = None;
        }
        self.prompt = requests.first().map(ControlRequestPrompt::for_session);
    }

    /// The connection the phones' requests came over has ended. The next
    /// one's inventory names those still pending, under its own ids.
    pub fn drop_prompt(&mut self) {
        self.prompt = None;
    }

    /// Whether a phone controls `session`, so this machine's typing there is
    /// refused.
    #[must_use]
    pub fn session_is_controlled(&self, session: SessionId) -> bool {
        self.session_holders.contains_key(&session)
    }

    /// The device a tab marks for `session`: the one holding its input if
    /// any does, otherwise the first that has it open.
    #[must_use]
    pub fn tab_device(&self, session: SessionId) -> Option<TabDevice> {
        let mut open = self.devices.iter().filter(|device| device.session_id == Some(session));
        let first = open.next()?;
        let controls = |device: &&SessionDevice| device.role == SessionDeviceRole::Controlling;
        let shown = Some(first).filter(controls).or_else(|| open.find(controls)).unwrap_or(first);
        Some(TabDevice { name: shown.device_name.clone(), controls: controls(&shown) })
    }

    /// Every phone or tablet connected to this machine.
    #[must_use]
    pub fn devices(&self) -> &[SessionDevice] {
        &self.devices
    }

    /// Route a keystroke aimed at `session` through the share surfaces ahead
    /// of the terminal encoder.
    ///
    /// The pending prompt is modal: Enter grants, Esc denies, everything else
    /// is swallowed while the decision is open. Otherwise a key in a session a
    /// phone controls raises the hint naming it and is dropped; Enter while
    /// that hint is up takes the session back. Every other key passes.
    pub fn intercept_session_key(
        &mut self,
        session: Option<SessionId>,
        key: ShareKey,
    ) -> ShareKeyOutcome {
        if let Some(prompt) = self.prompt.as_ref() {
            let accept = match key {
                ShareKey::Enter => true,
                ShareKey::Escape => false,
                ShareKey::Other => return ShareKeyOutcome::Suppressed,
            };
            let intent = prompt.answer(accept);
            self.prompt = None;
            return ShareKeyOutcome::Emit(intent);
        }
        let Some(session) = session else { return ShareKeyOutcome::Passthrough };
        let Some(holder) = self.session_holders.get(&session) else {
            return ShareKeyOutcome::Passthrough;
        };
        let active = self.session_hint == Some(session)
            && self.hint.as_ref().is_some_and(|hint| !hint.is_expired());
        if active && key == ShareKey::Enter {
            self.hint = Some(ControlHint::new("Reclaiming session input…".into()));
            return ShareKeyOutcome::Emit(ControlIntent::ReclaimSession { session_id: session });
        }
        self.hint = Some(ControlHint::new(format!(
            "{holder} controls this session. Press Enter to reclaim."
        )));
        self.session_hint = Some(session);
        ShareKeyOutcome::Suppressed
    }

    /// Mirror a fresh `ShareRoster`. A roster that drains back to a single
    /// participant tears the roster surfaces down.
    ///
    /// A guest is told when the owning machine's client leaves a share that
    /// goes on without it: nothing else on this side changes, and the closing
    /// of a window on another desk is not something it can see.
    pub fn apply_roster(&mut self, state: ShareState) {
        let hosted = |share: &ShareState| share.participants.iter().any(|seat| seat.is_local);
        if self.is_guest() && self.state.as_ref().is_some_and(hosted) && !hosted(&state) {
            self.hint = Some(ControlHint::new(HOST_LEFT_NOTICE.to_owned()));
            self.session_hint = None;
        }
        self.state = (state.mode == SharingMode::FreeForAll).then_some(state);
    }

    /// Even a solo participant on a sharing host reports a viewport rather
    /// than setting the PTY size directly.
    #[must_use]
    pub fn shared_grid(&self) -> bool {
        self.state.is_some()
    }

    /// Tear the roster down on `ShareEnded` and leave a transient notice
    /// naming the reason. The frozen displaced UI, when one applies, is driven
    /// separately by `WindowTakenOver`.
    pub fn end(&mut self, reason: ShareEndReason) {
        self.state = None;
        self.hint = Some(ControlHint::new(share_end_notice(reason).to_owned()));
    }

    /// The status bar's presence badge inputs, or `None` outside a live share.
    #[must_use]
    pub fn presence(&self) -> Option<SharePresenceData> {
        let state = self.state.as_ref().filter(|state| state.is_multi())?;
        Some(SharePresenceData {
            participant_count: state.participant_count(),
            roster: state.roster_rows().iter().map(RosterRow::text).collect(),
        })
    }

    /// Destructive actions belong to the host, or the oldest desktop if
    /// the window has only remote participants.
    #[must_use]
    pub fn is_guest(&self) -> bool {
        let Some((state, id)) = self.state.as_ref().zip(self.self_id) else { return false };
        state.participants.iter().any(|seat| seat.participant_id == id && !seat.is_local)
            && state.participants.iter().any(|seat| seat.is_local || seat.participant_id < id)
    }

    /// Whether a grant/deny prompt is currently modal.
    #[must_use]
    pub fn has_prompt(&self) -> bool {
        self.prompt.is_some()
    }

    /// The one pending hint expiry, if any.
    #[must_use]
    pub fn hint_deadline(&self) -> Option<Instant> {
        self.hint.as_ref().map(ControlHint::expires_at)
    }

    /// Drop an expired hint on the idle-wake boundary. Returns `true` when the
    /// chrome changed, so the caller can repaint exactly once.
    pub fn expire_hint(&mut self) -> bool {
        if self.hint.as_ref().is_some_and(ControlHint::is_expired) {
            self.hint = None;
            return true;
        }
        false
    }
}

/// What a guest is told when the owning machine's client leaves a share that
/// goes on without it.
const HOST_LEFT_NOTICE: &str =
    "The owning machine closed its view of this window \u{2014} you can keep working here";

/// The transient notice text for a `ShareEnded` reason.
#[must_use]
pub fn share_end_notice(reason: ShareEndReason) -> &'static str {
    match reason {
        ShareEndReason::OwnerClosed => "Sharing ended \u{2014} the owner closed the window",
        ShareEndReason::WindowClosed => "Sharing ended \u{2014} the shared window closed",
        ShareEndReason::ModeChangedToSingleController => {
            "Sharing ended \u{2014} the owner switched to take control"
        }
    }
}

/// Resolved GPUI colours for the share surfaces, derived from the theme chrome
/// so the roster panel, the hint strip, and the grant/deny modal share the
/// sibling overlays' conventions.
#[derive(Clone, Copy)]
pub struct ShareOverlayColors {
    /// Full-viewport dimming backdrop behind the modal prompt.
    pub backdrop: Rgba,
    /// Panel / modal background.
    pub panel_bg: Rgba,
    /// 1px border colour.
    pub border: Rgba,
    /// Heading text.
    pub title_fg: Rgba,
    /// Body and roster-row text.
    pub body_fg: Rgba,
    /// Accent used for the prompt's key hint.
    pub accent: Rgba,
}

impl From<&ChromeColors> for ShareOverlayColors {
    fn from(chrome: &ChromeColors) -> Self {
        Self {
            backdrop: Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.55 },
            panel_bg: Rgba { a: 0.98, ..srgba(chrome.tab_bar_active_bg) },
            border: Rgba { a: 0.20, ..srgba(chrome.tab_text) },
            title_fg: srgba(chrome.tab_text_active),
            body_fg: srgba(chrome.tab_text),
            accent: srgba(chrome.accent),
        }
    }
}

/// Lower the live [`ShareChrome`] onto the window's overlay layer, or `None`
/// when nothing is shared and no notice is up.
///
/// Three stacked surfaces, each independent: the roster panel pinned under the
/// tab bar, the transient hint strip above the status bands, and — only while a
/// request is pending — the dimmed grant/deny modal.
#[must_use]
pub fn share_overlay(chrome: &ShareChrome, colors: &ShareOverlayColors) -> Option<AnyElement> {
    let roster = chrome
        .state
        .as_ref()
        .filter(|state| state.is_multi())
        .map(|state| roster_panel(state, colors));
    let hint = chrome
        .hint
        .as_ref()
        .filter(|hint| !hint.is_expired())
        .map(|hint| hint_strip(hint.text(), colors));
    let prompt = chrome.prompt.as_ref().map(|prompt| request_modal(prompt, colors));
    if roster.is_none() && hint.is_none() && prompt.is_none() {
        return None;
    }
    Some(
        div()
            .absolute()
            .inset_0()
            .children(roster)
            .children(hint)
            .children(prompt)
            .into_any_element(),
    )
}

/// The presence panel: a bordered box naming every attached machine.
fn roster_panel(state: &ShareState, colors: &ShareOverlayColors) -> AnyElement {
    let rows: Vec<AnyElement> = state
        .roster_rows()
        .into_iter()
        .map(|row| div().text_xs().text_color(colors.body_fg).child(row.text()).into_any_element())
        .collect();
    div()
        .absolute()
        .top(px(44.0))
        .right(px(12.0))
        .min_w(px(220.0))
        .max_w(px(360.0))
        .flex()
        .flex_col()
        .gap_1()
        .px_3()
        .py_2()
        .bg(colors.panel_bg)
        .border_1()
        .border_color(colors.border)
        .rounded(px(4.0))
        .child(
            div()
                .text_xs()
                .text_color(colors.title_fg)
                .child(format!("Shared window \u{00B7} {} attached", state.participant_count())),
        )
        .children(rows)
        .into_any_element()
}

/// The non-intrusive hint strip. Output keeps streaming live behind it — unlike
/// the lost-control banner it neither dims nor freezes the window.
fn hint_strip(text: &str, colors: &ShareOverlayColors) -> AnyElement {
    div()
        .absolute()
        .bottom(px(64.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            div()
                .px_3()
                .py_1()
                .bg(colors.panel_bg)
                .border_1()
                .border_color(colors.border)
                .rounded(px(4.0))
                .text_xs()
                .text_color(colors.title_fg)
                .child(text.to_owned()),
        )
        .into_any_element()
}

/// The modal grant/deny prompt: a dimmed backdrop under a centered box carrying
/// the requester's headline and the Enter/Esc hint.
fn request_modal(prompt: &ControlRequestPrompt, colors: &ShareOverlayColors) -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.backdrop)
        .child(
            div()
                .min_w(px(360.0))
                .max_w(px(560.0))
                .flex()
                .flex_col()
                .gap_2()
                .px_5()
                .py_4()
                .bg(colors.panel_bg)
                .border_1()
                .border_color(colors.border)
                .rounded(px(4.0))
                .child(div().text_sm().text_color(colors.title_fg).child(prompt.headline()))
                .child(
                    div()
                        .text_xs()
                        .text_color(colors.accent)
                        .child(ControlRequestPrompt::hint().to_owned()),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests;
