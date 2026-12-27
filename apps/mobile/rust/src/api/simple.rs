//! Shared mobile connection boundary. Platform code owns encrypted storage.

use scribe_remote_core::{
    client::{ClientError, DeviceCredential, Observer, PixelRequest},
    frame::{
        CellStyle, Color, Frame, MAX_MOBILE_SCENE_BYTES, MAX_PIXEL_CHUNK_BYTES, Underline,
        validate_size,
    },
    framing::WireError,
    image_geometry::{
        ImageGridGeometry, ImagePaintPhase, PlacementGeometry, Rect, classic_geometry,
        default_placeholder_placements, frame_placeholder_cells, image_phase, image_sort_key,
    },
    image_scene::CommittedImageScene,
    keyboard::{KeyInput, KeyLocation, KeyState, KeyToken, Modifiers, NamedKey},
    project,
    session::{self, ControlRole, ControlStatus, InputAction, InputOutcome, Refusal},
    terminal_images::{
        TerminalImageDefinition, TerminalImagePlacement, TerminalImagePlacementKind,
    },
    tls::LanTlsError,
};
use std::{borrow::Cow, time::Duration};
use tokio::sync::{Mutex, watch};

/// Why a request failed, for the app to decide what to do about it. The
/// message beside it is what the user reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCode {
    /// A computer not seen before: its fingerprint comes with the failure.
    VerifyHost,
    HostChanged,
    UpdateHost,
    Timeout,
    Closed,
    StaleScene,
    /// The computer said no, for the reason the message gives.
    Refused,
    /// The open session is gone and the link to its computer is not, so
    /// the app returns to that computer's sessions on the same link.
    SessionEnded,
    Authentication,
    Credential,
    Connection,
    Address,
    Pin,
    InvalidText,
    InvalidSize,
    /// The computer answered that it could not confirm input.
    InputUncertain,
    Image,
    /// The host removed, disabled or denied this device's access. Only the
    /// user may initiate another connection.
    AccessDenied,
    /// The current attachment can be read again, but input is no longer ready.
    NotReady,
}

#[flutter_rust_bridge::frb]
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Failure {
    pub code: FailureCode,
    pub message: String,
    pub fingerprint: Option<String>,
    /// Input may have reached the session, regardless of what happened to the link.
    #[frb(default = false)]
    pub input_uncertain: bool,
}

/// Whether a failure means the link was lost and can be redialled.
#[flutter_rust_bridge::frb(sync)]
pub fn link_lost(code: FailureCode) -> bool {
    matches!(code, FailureCode::Connection | FailureCode::Timeout | FailureCode::Closed)
}

/// A key that is not a character.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKey {
    Enter,
    Tab,
    Escape,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<TerminalKey> for NamedKey {
    fn from(key: TerminalKey) -> Self {
        match key {
            TerminalKey::Enter => Self::Enter,
            TerminalKey::Tab => Self::Tab,
            TerminalKey::Escape => Self::Escape,
            TerminalKey::Backspace => Self::Backspace,
            TerminalKey::Up => Self::ArrowUp,
            TerminalKey::Down => Self::ArrowDown,
            TerminalKey::Left => Self::ArrowLeft,
            TerminalKey::Right => Self::ArrowRight,
            TerminalKey::Home => Self::Home,
            TerminalKey::End => Self::End,
            TerminalKey::Insert => Self::Insert,
            TerminalKey::Delete => Self::Delete,
            TerminalKey::PageUp => Self::PageUp,
            TerminalKey::PageDown => Self::PageDown,
            TerminalKey::F1 => Self::F1,
            TerminalKey::F2 => Self::F2,
            TerminalKey::F3 => Self::F3,
            TerminalKey::F4 => Self::F4,
            TerminalKey::F5 => Self::F5,
            TerminalKey::F6 => Self::F6,
            TerminalKey::F7 => Self::F7,
            TerminalKey::F8 => Self::F8,
            TerminalKey::F9 => Self::F9,
            TerminalKey::F10 => Self::F10,
            TerminalKey::F11 => Self::F11,
            TerminalKey::F12 => Self::F12,
        }
    }
}

/// The modifier keys held with a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<Held> for Modifiers {
    fn from(held: Held) -> Self {
        let bits = u8::from(held.shift) * Self::SHIFT
            | u8::from(held.alt) * Self::ALT
            | u8::from(held.control) * Self::CONTROL;
        Self::from_bits(bits).unwrap_or_default()
    }
}

/// The words a computer shows for itself where its fingerprint is these 64
/// hex digits, so the two can be compared by eye or read aloud. `None` when
/// `fingerprint` is not a fingerprint.
#[flutter_rust_bridge::frb(sync)]
pub fn fingerprint_words(fingerprint: String) -> Option<String> {
    parse_pin(&fingerprint).ok().map(|id| scribe_remote_core::fingerprint::words(&id))
}

/// The most UTF-8 bytes one piece of typed or pasted text may carry.
const MAX_TEXT_BYTES: usize = 4000;

/// Why `text` cannot be pasted, or `None` when it can. A paste is plain text:
/// tabs and line ends, but no other control characters.
#[flutter_rust_bridge::frb(sync)]
pub fn paste_problem(text: String) -> Option<String> {
    let plain = |c: char| !c.is_control() || matches!(c, '\t' | '\n' | '\r');
    if text.is_empty() {
        Some("The clipboard has no text.".into())
    } else if text.len() > MAX_TEXT_BYTES || !text.chars().all(plain) {
        Some(format!("Paste supports up to {MAX_TEXT_BYTES} bytes of plain text."))
    } else {
        None
    }
}

#[flutter_rust_bridge::frb(ignore)]
impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Self {
        let (code, message) = classify(&error);
        let fingerprint =
            if let ClientError::UnverifiedHost(value) = error { Some(value) } else { None };
        Self { code, message: message.into_owned(), fingerprint, input_uncertain: false }
    }
}

/// What a failed request is to the app, which acts on the code, and to the
/// person holding the phone, who reads the sentence. Every failure the
/// shared client can report is named, here and in the tables this calls:
/// one added there has to be given both before this compiles, where a
/// catch-all once made it a lost link worded for a developer.
fn classify(error: &ClientError) -> (FailureCode, Cow<'static, str>) {
    const UNREADABLE: &str = "That computer sent something this app could not read.";
    let (code, words) = match error {
        ClientError::Wire(WireError::Io(io)) | ClientError::Io(io) => {
            (FailureCode::Connection, io_words(io.kind()))
        }
        ClientError::Wire(WireError::Limit | WireError::Decode(_) | WireError::Encode(_))
        | ClientError::Frame(_)
        | ClientError::Protocol => (FailureCode::Connection, UNREADABLE),
        ClientError::Tls(tls) => (FailureCode::Connection, tls_words(tls)),
        ClientError::Timeout => (FailureCode::Timeout, "That computer did not answer in time."),
        ClientError::Closed => (FailureCode::Closed, "The connection to that computer is closed."),
        // The shared client already words a refused approval as a sentence. A
        // busy computer, or one away from its network, has denied nothing.
        ClientError::Authentication(reason) => {
            let code = if matches!(reason.as_str(), "declined" | "disabled") {
                FailureCode::AccessDenied
            } else {
                FailureCode::Authentication
            };
            return (code, Cow::Owned(error.to_string()));
        }
        ClientError::Incompatible => (
            FailureCode::UpdateHost,
            "Scribe on that computer and this app are versions that cannot work together. Update both.",
        ),
        ClientError::Refused(reason) => (refusal_code(*reason), refusal_sentence(*reason)),
        // Older hosts also used AccessRevoked on disable. Never probe by
        // redialling: a removed device would ask for approval again.
        ClientError::Shutdown(reason @ (Refusal::AccessRevoked | Refusal::Disabled)) => {
            (FailureCode::AccessDenied, refusal_sentence(*reason))
        }
        ClientError::Shutdown(_) => (FailureCode::Closed, "That computer ended the connection."),
        ClientError::UnverifiedHost(_) => {
            (FailureCode::VerifyHost, "Check that computer's identity before connecting.")
        }
        ClientError::HostChanged => (
            FailureCode::HostChanged,
            "That computer's identity is not the one saved. If you expected that, forget it and add it again.",
        ),
        ClientError::Identity(_) => {
            (FailureCode::Credential, "This device could not create its identity.")
        }
    };
    (code, Cow::Borrowed(words))
}

/// What the app does about a refusal. A session that is gone leaves the
/// link in place, a scene that moved on is read again and lost access ends
/// the link as the same shutdown does; any other is the computer's answer to
/// show.
fn refusal_code(reason: Refusal) -> FailureCode {
    match reason {
        Refusal::SessionNotFound | Refusal::StaleAttachment => FailureCode::SessionEnded,
        Refusal::StaleScene => FailureCode::StaleScene,
        Refusal::NotReady => FailureCode::NotReady,
        Refusal::Disabled | Refusal::AccessRevoked => FailureCode::AccessDenied,
        Refusal::InvalidRequest
        | Refusal::ResourceLimit
        | Refusal::ImagesUnavailable
        | Refusal::InternalError
        | Refusal::DesktopUpdateRequired
        | Refusal::ApprovalRequired
        | Refusal::ApprovalDenied
        | Refusal::ControlLost
        | Refusal::InputBusy
        | Refusal::RepeatedInput
        | Refusal::Unknown => FailureCode::Refused,
    }
}

/// What a computer's refusal means to the person holding the phone. This
/// is the one table of them: a refused request shows its sentence as the
/// failure, and a session's control status shows it as why typing is off.
fn refusal_sentence(reason: Refusal) -> &'static str {
    match reason {
        Refusal::SessionNotFound => "That session has ended.",
        Refusal::StaleAttachment => "That session is no longer open here. Open it again.",
        Refusal::InvalidRequest => "That computer did not accept the request.",
        Refusal::ResourceLimit => "That is more than that computer will handle at once.",
        Refusal::ImagesUnavailable => "That computer could not send this session's images.",
        Refusal::StaleScene => "The session's images changed while they were being read.",
        Refusal::Disabled => "Remote access is turned off on that computer.",
        Refusal::AccessRevoked => "This device's access to that computer was removed.",
        Refusal::InternalError => "That computer ran into a problem of its own. Try again.",
        Refusal::DesktopUpdateRequired => "Update desktop Scribe before taking control.",
        Refusal::ApprovalRequired => "This host requires desktop approval.",
        Refusal::ApprovalDenied => "The desktop denied the request, or it lapsed.",
        Refusal::ControlLost => "Control ended. Take control again to type.",
        Refusal::InputBusy => "That session is busy with other input. Try again.",
        Refusal::RepeatedInput => "That input was already sent, and was not sent twice.",
        Refusal::NotReady => "That session is not ready yet. Try again in a moment.",
        // A reason newer than this build: the computer still said no.
        Refusal::Unknown => {
            "That computer refused, for a reason this version of the app has no words for."
        }
    }
}

/// What a failed socket means to the person holding the phone. The system's
/// own words for it end in an error number.
fn io_words(kind: std::io::ErrorKind) -> &'static str {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::ConnectionRefused => {
            "Nothing answered there. Check that Scribe is running on that computer with remote access on."
        }
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof => "The connection to that computer was lost.",
        _ => "Could not reach that computer. Check its address and the network.",
    }
}

/// What a failed handshake means to the person holding the phone. A socket
/// that failed under it is worded as a socket. Anything else is the two
/// ends not agreeing on the encryption, which arrives as invalid data and
/// which no address or network setting changes.
fn tls_words(error: &LanTlsError) -> &'static str {
    match error {
        LanTlsError::Handshake(io) if io.kind() != std::io::ErrorKind::InvalidData => {
            io_words(io.kind())
        }
        LanTlsError::Handshake(_)
        | LanTlsError::Config(_)
        | LanTlsError::ServerName(_)
        | LanTlsError::MissingPeerCert => "Could not set up a secure connection to that computer.",
    }
}

pub struct Credential {
    pub certificate: Vec<u8>,
    pub private_key: Vec<u8>,
}

pub fn new_credential() -> Result<Credential, Failure> {
    let material = scribe_remote_core::client::generate_credential().map_err(Failure::from)?;
    Ok(Credential { certificate: material.certificate, private_key: material.private_key })
}

/// What an AI agent in a session is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    IdlePrompt,
    Processing,
    WaitingForInput,
    PermissionPrompt,
    Error,
    WaitingForBackground,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<session::AgentState> for AgentState {
    fn from(state: session::AgentState) -> Self {
        match state {
            session::AgentState::IdlePrompt => Self::IdlePrompt,
            session::AgentState::Processing => Self::Processing,
            session::AgentState::WaitingForInput => Self::WaitingForInput,
            session::AgentState::PermissionPrompt => Self::PermissionPrompt,
            session::AgentState::Error => Self::Error,
            session::AgentState::WaitingForBackground => Self::WaitingForBackground,
        }
    }
}

pub struct SessionRow {
    pub id: String,
    /// The workspace this session is in, which is what its project is
    /// asked about by.
    pub workspace_id: String,
    pub title: String,
    pub workspace: Option<String>,
    pub cwd: Option<String>,
    /// None when no agent runs there, or it is in a state newer than this app.
    pub state: Option<AgentState>,
}

pub struct ControlState {
    pub holder: Option<String>,
    pub yours: bool,
    pub can_claim: bool,
    /// This phone's request awaits a decision on the desktop.
    pub pending: bool,
    /// The computer shares this session: the phone types alongside it and
    /// takes nothing.
    pub shared: bool,
    pub refusal: Option<String>,
}

/// One decoded canonical image kept on the phone.
pub struct DisplayImage {
    pub key: String,
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8, row-major, exactly width*height*4 bytes.
    pub rgba: Vec<u8>,
}

/// One placement projected onto the host grid in cell units.
pub struct DisplayPlacement {
    pub key: String,
    /// Paint layer: 0 behind cell backgrounds, 1 behind text, 2 above text.
    pub layer: u8,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub left_cells: f64,
    pub top_cells: f64,
    pub width_cells: f64,
    pub height_cells: f64,
    pub clip_left_cells: f64,
    pub clip_top_cells: f64,
    pub clip_width_cells: f64,
    pub clip_height_cells: f64,
}

pub struct DisplayScene {
    pub revision: u64,
    /// Placements in paint order; a placeholder image contributes one per cell.
    pub placements: Vec<DisplayPlacement>,
    /// Images whose pixels were fetched for this frame; missing keys stay blank.
    pub images: Vec<DisplayImage>,
    pub over_budget: bool,
}

pub struct DisplayFrame {
    pub control: ControlState,
    pub scene: Option<DisplayScene>,
    pub columns: u16,
    pub rows: u16,
    pub text: Vec<String>,
    pub foreground: Vec<u32>,
    pub background: Vec<u32>,
    pub styles: Vec<u16>,
    pub underlines: Vec<u8>,
    pub cursor_column: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    pub history_offset: u32,
    pub available_history: u32,
    pub wheel: bool,
}

/// One pane of a tab, placed in fractions of its workspace's content area.
pub struct PaneView {
    pub session_id: String,
    pub columns: u16,
    pub rows: u16,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

pub struct TabView {
    pub panes: Vec<PaneView>,
}

/// One workspace, placed in fractions of its window.
pub struct WorkspaceView {
    pub id: String,
    pub name: Option<String>,
    /// The host's colour for this workspace as opaque ARGB, when it has one.
    pub accent: Option<u32>,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
    pub tabs: Vec<TabView>,
    /// The tab showing on the host.
    pub active_tab: u32,
}

/// One host window as rectangles, ready to draw at any size.
pub struct WindowView {
    pub id: String,
    /// Width over height, estimated from the panes' grids.
    pub aspect: f64,
    pub workspaces: Vec<WorkspaceView>,
}

/// A session's current screen, for a picker. Text only.
pub struct PanePreview {
    pub session_id: String,
    pub frame: DisplayFrame,
}

/// Where a CI run stands, or a push's runs taken together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    Passed,
    Failed,
    Cancelled,
    /// A state the computer knows and this app does not yet.
    Unknown,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<project::RunState> for RunState {
    fn from(state: project::RunState) -> Self {
        match state {
            project::RunState::Queued => Self::Queued,
            project::RunState::Running => Self::Running,
            project::RunState::Passed => Self::Passed,
            project::RunState::Failed => Self::Failed,
            project::RunState::Cancelled => Self::Cancelled,
            project::RunState::Unknown => Self::Unknown,
        }
    }
}

/// One workflow run of a push.
pub struct WorkflowView {
    pub name: String,
    pub state: RunState,
    /// Seconds since 1970 on this phone's clock, where the computer knows
    /// them: its own times, moved by however far the two clocks differ.
    pub started_at: Option<u32>,
    pub updated_at: Option<u32>,
    /// The run's page on GitHub, where its repository is a name GitHub
    /// could have given one.
    pub link: Option<String>,
}

/// One pushed commit and the runs it started.
pub struct CiHeadView {
    pub branch: String,
    /// The commit, shortened as GitHub shortens it.
    pub sha: String,
    pub state: RunState,
    /// The computer could not refresh a run still going.
    pub stale: bool,
    pub workflows: Vec<WorkflowView>,
}

/// How many issues each lane of the board holds.
pub struct BoardTotals {
    pub backlog: u32,
    pub ready: u32,
    pub in_progress: u32,
    pub blocked: u32,
    pub done: u32,
}

/// A project's issue board, without its issues.
pub struct BoardHeadView {
    /// Names the issues these totals count: a [`BoardView`] of another
    /// revision is out of date.
    pub revision: u64,
    pub totals: BoardTotals,
    /// Why the computer's last read failed, when it did and this is an
    /// earlier one.
    pub problem: Option<String>,
}

/// What a workspace's project shows beside its terminals.
pub struct ProjectView {
    /// Names this content. Asking again with it gets nothing back until
    /// something here has changed.
    pub revision: u64,
    /// Pushes whose runs the computer is showing, newest first.
    pub ci: Vec<CiHeadView>,
    /// `None` where the project has no issue board the computer has read.
    pub board: Option<BoardHeadView>,
}

/// The lanes of an issue board, in the order it lays them out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardQueue {
    Backlog,
    Ready,
    InProgress,
    Blocked,
    Done,
}

pub struct IssueView {
    pub id: String,
    pub title: String,
    /// `0` is the most urgent and `4` the least.
    pub priority: u8,
    pub blockers: Vec<String>,
    /// The title of the epic this issue belongs to.
    pub epic: Option<String>,
    /// ISO-8601 as the computer's tracker wrote it, or empty.
    pub updated_at: String,
}

/// One lane. `total` counts every issue in it; `issues` may hold fewer.
pub struct LaneView {
    pub queue: BoardQueue,
    pub total: u32,
    pub issues: Vec<IssueView>,
}

/// A board's issues, lane by lane.
pub struct BoardView {
    /// Names these issues; zero where the computer has no board to show.
    pub revision: u64,
    /// Empty where there is no board.
    pub lanes: Vec<LaneView>,
}

#[flutter_rust_bridge::frb(opaque)]
pub struct RemoteSession {
    observer: Mutex<Observer>,
    previous_frame: Mutex<Option<(Frame, ControlStatus)>>,
    pixels: Mutex<PixelCache>,
    layout_available: bool,
    project_available: bool,
    previous_windows: Mutex<Option<Vec<scribe_remote_core::layout::Window>>>,
    previews: Mutex<std::collections::HashMap<String, Frame>>,
    cancelled: watch::Sender<bool>,
}

/// Canonical pixels retained across frames, keyed by scene revision and image.
#[flutter_rust_bridge::frb(ignore)]
#[derive(Default)]
struct PixelCache {
    revision: Option<u64>,
    images: std::collections::HashMap<String, (u32, u32, Vec<u8>)>,
}

pub struct ConnectionOptions {
    pub host: String,
    pub port: u16,
    /// Whether the computer is reached over Tailscale. It picks which of a
    /// name's addresses to dial and nothing else: the connection is the same
    /// mutual TLS, to a computer that must have approved this phone.
    pub tailnet: bool,
    pub credential: Option<Credential>,
    pub fingerprint: Option<String>,
    /// What the phone is called. The computer shows it when it asks its
    /// owner to approve this phone and beside what the phone has open.
    pub device_name: String,
}

#[flutter_rust_bridge::frb(opaque)]
pub struct Dial {
    cancelled: watch::Sender<bool>,
}

impl Dial {
    #[flutter_rust_bridge::frb(sync)]
    pub fn new() -> Self {
        let (cancelled, _) = watch::channel(false);
        Self { cancelled }
    }

    #[flutter_rust_bridge::frb(sync)]
    pub fn cancel(&self) {
        self.cancelled.send_replace(true);
    }

    pub async fn connect(&self, options: ConnectionOptions) -> Result<RemoteSession, Failure> {
        let mut cancellation = self.cancelled.subscribe();
        if *cancellation.borrow() {
            return Err(Failure::from(ClientError::Closed));
        }
        tokio::select! {
            biased;
            _ = cancellation.changed() => Err(Failure::from(ClientError::Closed)),
            result = connect(options) => result,
        }
    }

    /// Connect to the demo computer, which lives inside the app: sample
    /// sessions to try every screen on, with no network and no pairing.
    pub async fn connect_demo(&self) -> Result<RemoteSession, Failure> {
        let observer = crate::demo::connect().await.map_err(Failure::from)?;
        Ok(RemoteSession::over(observer))
    }
}

async fn connect(options: ConnectionOptions) -> Result<RemoteSession, Failure> {
    let ConnectionOptions { host, port, tailnet, credential, fingerprint, device_name } = options;
    if host.is_empty() || host.len() > 253 || host.chars().any(char::is_whitespace) || port == 0 {
        return Err(failure(
            FailureCode::Address,
            "Enter a hostname or IP address and a valid port.",
        ));
    }
    let mut addresses = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host.as_str(), port)),
    )
    .await
    .map_err(|_| Failure::from(ClientError::Timeout))?
    .map_err(|error| Failure::from(ClientError::Io(error)))?;
    let address = addresses
        .find(|address| !tailnet || scribe_remote_core::client::is_tailnet_address(address.ip()))
        .ok_or_else(|| {
            failure(
                FailureCode::Address,
                "No usable address. Check the host and network connection.",
            )
        })?;
    let material = credential
        .ok_or_else(|| failure(FailureCode::Credential, "Device identity is unavailable."))?;
    let pin = fingerprint.map(|value| parse_pin(&value)).transpose()?;
    let observer = Observer::lan(
        address,
        DeviceCredential { certificate: material.certificate, private_key: material.private_key },
        pin,
        &device_name,
    )
    .await
    .map_err(Failure::from)?;
    Ok(RemoteSession::over(observer))
}

impl RemoteSession {
    #[flutter_rust_bridge::frb(ignore)]
    fn over(observer: Observer) -> Self {
        let (cancelled, _) = watch::channel(false);
        Self {
            layout_available: observer.layout_available(),
            project_available: observer.project_available(),
            observer: Mutex::new(observer),
            previous_frame: Mutex::new(None),
            pixels: Mutex::new(PixelCache::default()),
            previous_windows: Mutex::new(None),
            previews: Mutex::new(std::collections::HashMap::new()),
            cancelled,
        }
    }

    #[flutter_rust_bridge::frb(sync)]
    pub fn close(&self) {
        self.cancelled.send_replace(true);
        if let Ok(mut observer) = self.observer.try_lock() {
            observer.disconnect();
        }
    }

    pub async fn sessions(&self) -> Result<Vec<SessionRow>, Failure> {
        let sessions = self.request(async { self.observer.lock().await.sessions().await }).await?;
        Ok(sessions
            .into_iter()
            .map(|item| SessionRow {
                id: item.session_id,
                workspace_id: item.workspace_id,
                title: item.title,
                workspace: item.workspace,
                cwd: item.cwd,
                state: item
                    .ai_state
                    .as_deref()
                    .and_then(session::AgentState::named)
                    .map(AgentState::from),
            })
            .collect())
    }

    /// Whether this host describes its windows. An older one only lists
    /// sessions, and must never be sent the newer requests.
    #[flutter_rust_bridge::frb(sync)]
    pub fn layout_available(&self) -> bool {
        self.layout_available
    }

    /// The host's windows, or `None` when nothing changed since the last
    /// call. `force` returns them regardless.
    pub async fn windows(&self, force: bool) -> Result<Option<Vec<WindowView>>, Failure> {
        let windows = self.request(async { self.observer.lock().await.layout().await }).await?;
        let mut previous = self.previous_windows.lock().await;
        if !force && previous.as_ref() == Some(&windows) {
            return Ok(None);
        }
        let views = windows.iter().map(window_view).collect();
        *previous = Some(windows);
        Ok(Some(views))
    }

    /// The screens of `session_ids` that changed since they were last
    /// returned. Sessions no longer asked for are forgotten, so asking again
    /// later returns them afresh.
    pub async fn previews(&self, session_ids: Vec<String>) -> Result<Vec<PanePreview>, Failure> {
        let mut changed = Vec::new();
        let mut cache = self.previews.lock().await;
        cache.retain(|id, _| session_ids.contains(id));
        for chunk in session_ids.chunks(scribe_remote_core::session::MAX_PREVIEWS) {
            let ids = chunk.to_vec();
            let previews =
                self.request(async { self.observer.lock().await.previews(ids).await }).await?;
            changed.extend(
                previews.into_iter().filter(|preview| newly_shown(&mut cache, preview)).map(
                    |preview| PanePreview {
                        session_id: preview.session_id,
                        frame: display_frame(preview.frame, &ControlStatus::default()),
                    },
                ),
            );
        }
        Ok(changed)
    }

    pub async fn attach(&self, session_id: String) -> Result<(), Failure> {
        self.request(async {
            self.observer.lock().await.attach(session_id).await?;
            *self.previous_frame.lock().await = None;
            *self.pixels.lock().await = PixelCache::default();
            Ok(())
        })
        .await
    }

    /// Whether this host says what a workspace's project shows. An older
    /// one must never be asked.
    #[flutter_rust_bridge::frb(sync)]
    pub fn project_available(&self) -> bool {
        self.project_available
    }

    /// The CI runs and issue-board state of one workspace's project, or
    /// `None` when they are still the revision `known`. Asking costs the
    /// computer a read of its memory and nothing more.
    pub async fn project(
        &self,
        workspace_id: String,
        known: Option<u64>,
    ) -> Result<Option<ProjectView>, Failure> {
        let said = self
            .request(async { self.observer.lock().await.project(workspace_id, known).await })
            .await?;
        let revision = said.revision;
        let ahead = clock_ahead(said.now_epoch_secs);
        Ok(said.project.map(|shown| project_view(revision, &shown, ahead)))
    }

    /// The issues of that project's board, or `None` when they are still
    /// the revision `known`. Asking tells the computer someone is looking at
    /// the board, so it reads the board again once its copy has aged.
    pub async fn board(
        &self,
        workspace_id: String,
        known: Option<u64>,
    ) -> Result<Option<BoardView>, Failure> {
        let said = self
            .request(async { self.observer.lock().await.board(workspace_id, known).await })
            .await?;
        Ok((known != Some(said.revision)).then(|| BoardView {
            revision: said.revision,
            lanes: said.lanes.as_ref().map(lane_views).unwrap_or_default(),
        }))
    }

    pub async fn detach(&self) -> Result<(), Failure> {
        self.request(async { self.observer.lock().await.detach().await }).await
    }

    pub async fn take_control(&self) -> Result<ControlState, Failure> {
        let control = self.request(async { self.observer.lock().await.claim().await }).await?;
        Ok(display_control(&control))
    }

    pub async fn release_control(&self) -> Result<ControlState, Failure> {
        let control = self.request(async { self.observer.lock().await.release().await }).await?;
        Ok(display_control(&control))
    }

    /// Resize only the controlled session on the host; releasing control
    /// restores the desktop's latest size.
    pub async fn resize(&self, columns: u16, rows: u16) -> Result<(), Failure> {
        // Refused here, where it is a size the session cannot take and not a
        // broken link.
        validate_size(columns, rows).map_err(|_| {
            failure(FailureCode::InvalidSize, "That is more cells than a session can have.")
        })?;
        self.request(async { self.observer.lock().await.resize(columns, rows).await }).await
    }

    pub async fn send_text(&self, text: String, submit: bool) -> Result<(), Failure> {
        if text.len() > MAX_TEXT_BYTES || text.chars().any(char::is_control) {
            return Err(failure(
                FailureCode::InvalidText,
                "Use one line of at most 4000 UTF-8 bytes. Send Enter with the button.",
            ));
        }
        self.input(InputAction::Text { text, submit }).await
    }

    /// An explicit paste; the host brackets it when the application asked.
    pub async fn send_paste(&self, text: String) -> Result<(), Failure> {
        if let Some(problem) = paste_problem(text.clone()) {
            return Err(failure(FailureCode::InvalidText, &problem));
        }
        self.input(InputAction::Paste { text }).await
    }

    /// Press a key that is not a character.
    pub async fn send_key(&self, key: TerminalKey, held: Held) -> Result<(), Failure> {
        self.key(KeyToken::Named(key.into()), held).await
    }

    /// Press a character's key with modifiers held, such as Control and c.
    pub async fn send_chord(&self, character: String, held: Held) -> Result<(), Failure> {
        let mut characters = character.chars();
        match (characters.next(), characters.next()) {
            (Some(glyph), None) => self.key(KeyToken::Char(glyph), held).await,
            _ => Err(failure(FailureCode::InvalidText, "A chord is one character.")),
        }
    }

    #[flutter_rust_bridge::frb(ignore)]
    async fn key(&self, token: KeyToken, held: Held) -> Result<(), Failure> {
        let key = KeyInput {
            token,
            base: None,
            text: None,
            modifiers: held.into(),
            location: KeyLocation::Standard,
            state: KeyState::Pressed,
        };
        self.input(InputAction::Key { key }).await
    }

    pub async fn send_wheel(&self, column: u16, row: u16, up: bool) -> Result<(), Failure> {
        self.input(InputAction::Wheel { column, row, up }).await
    }

    #[flutter_rust_bridge::frb(ignore)]
    async fn input(&self, action: InputAction) -> Result<(), Failure> {
        let mut input_uncertain = false;
        let result = self
            .request(async { self.observer.lock().await.input(action, &mut input_uncertain).await })
            .await;
        let mut error = match result {
            Ok(InputOutcome::Written | InputOutcome::NoBytes) => return Ok(()),
            Ok(InputOutcome::Uncertain) => failure(
                FailureCode::InputUncertain,
                "Delivery is uncertain. Check the session before sending again.",
            ),
            Err(error) => error,
        };
        error.input_uncertain = input_uncertain;
        Err(error)
    }

    /// `known_keys` are the images the UI already decoded for scene
    /// `known_revision`; their pixels never cross the bridge again.
    pub async fn frame(
        &self,
        history_offset: u32,
        force: bool,
        known_revision: Option<u64>,
        known_keys: Vec<String>,
    ) -> Result<Option<DisplayFrame>, Failure> {
        let snapshot = self
            .request(async {
                let mut observer = self.observer.lock().await;
                let frame = observer.frame(history_offset, true).await?;
                Ok((frame, observer.control().clone()))
            })
            .await?;
        {
            let previous = self.previous_frame.lock().await;
            if !force && previous.as_ref() == Some(&snapshot) {
                return Ok(None);
            }
        }
        let known = known_revision.map(|revision| (revision, known_keys));
        let (scene, complete) = match snapshot.0.images.as_ref() {
            Some(images) => {
                let (scene, complete) = self.scene(&snapshot.0, images, known).await?;
                (Some(scene), complete)
            }
            None => (None, true),
        };
        let mut previous = self.previous_frame.lock().await;
        // A scene still missing pixels is read again even if nothing changes.
        *previous = complete.then(|| snapshot.clone());
        let mut display = display_frame(snapshot.0, &snapshot.1);
        display.scene = scene;
        Ok(Some(display))
    }

    /// Fetch pixels for the frame's scene, once per image and revision. When
    /// the host's definitions change mid-pull the scene is returned without the
    /// images still missing and reported incomplete, so text keeps flowing and
    /// the next read pulls again.
    #[flutter_rust_bridge::frb(ignore)]
    async fn scene(
        &self,
        frame: &Frame,
        images: &scribe_remote_core::frame::SceneImages,
        known: Option<(u64, Vec<String>)>,
    ) -> Result<(DisplayScene, bool), Failure> {
        let mut cache = self.pixels.lock().await;
        if cache.revision != Some(images.revision) {
            cache.revision = Some(images.revision);
            cache.images.clear();
        }
        let mut result = DisplayScene {
            revision: images.revision,
            placements: Vec::new(),
            images: Vec::new(),
            over_budget: !images.within_budget,
        };
        if !images.within_budget {
            return Ok((result, true));
        }
        let mut complete = true;
        let mut retained: u64 = cache.images.values().map(|(_, _, rgba)| rgba.len() as u64).sum();
        let grid = ImageGridGeometry {
            viewport: Rect { left: 0.0, top: 0.0, width: f32::MAX / 4.0, height: f32::MAX / 4.0 },
            cell_width: 1.0,
            line_height: 1.0,
        };
        let defaults = default_placeholder_placements(&CommittedImageScene {
            primary_placements: images.placements.clone(),
            ..CommittedImageScene::default()
        });
        let mut ordered: Vec<_> = images.placements.iter().enumerate().collect();
        ordered.sort_by_key(|(chronology, placement)| {
            image_sort_key(image_phase(placement), placement, *chronology)
        });
        for (_, placement) in ordered {
            let Some(definition) = images.definitions.iter().find(|definition| {
                definition.id == placement.image_id && definition.generation == placement.generation
            }) else {
                continue;
            };
            let key = image_key(definition);
            if !cache.images.contains_key(&key) {
                if retained.saturating_add(definition.rgba_bytes) > MAX_MOBILE_SCENE_BYTES {
                    result.over_budget = true;
                    continue;
                }
                if !complete {
                    continue;
                }
                match self.fetch_image(images.revision, definition).await {
                    Ok(image) => {
                        retained = retained.saturating_add(definition.rgba_bytes);
                        cache.images.insert(key.clone(), (image.width, image.height, image.rgba));
                    }
                    Err(error) if error.code == FailureCode::StaleScene => {
                        complete = false;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            // A placeholder image paints once per matching cell; classic and
            // Sixel placements paint once at their anchor.
            let geometries =
                if placement.kind == TerminalImagePlacementKind::KittyUnicodePlaceholder {
                    frame_placeholder_cells(
                        frame,
                        placement,
                        defaults.get(&placement.image_id).copied(),
                        grid,
                    )
                    .map_err(|_| {
                        failure(FailureCode::Image, "A terminal image placement is invalid.")
                    })?
                } else {
                    classic_geometry(placement, grid).into_iter().collect()
                };
            for geometry in geometries {
                result.placements.push(display_placement(&key, placement, geometry));
            }
        }
        // Copy only images this frame paints and the UI lacks; the cache keeps
        // the shared bytes.
        let held = known.filter(|(revision, _)| *revision == images.revision).unwrap_or_default().1;
        let mut used: Vec<String> =
            result.placements.iter().map(|placement| placement.key.clone()).collect();
        used.sort();
        used.dedup();
        used.retain(|key| !held.contains(key));
        for key in used {
            if let Some((width, height, rgba)) = cache.images.get(&key) {
                result.images.push(DisplayImage {
                    key: key.clone(),
                    width: *width,
                    height: *height,
                    rgba: rgba.clone(),
                });
            }
        }
        Ok((result, complete))
    }

    #[flutter_rust_bridge::frb(ignore)]
    async fn fetch_image(
        &self,
        revision: u64,
        definition: &TerminalImageDefinition,
    ) -> Result<DisplayImage, Failure> {
        let total = usize::try_from(definition.rgba_bytes)
            .map_err(|_| failure(FailureCode::Image, "Image exceeds this device's limits."))?;
        let mut rgba = Vec::with_capacity(total);
        while rgba.len() < total {
            let remaining = total - rgba.len();
            let length = u32::try_from(
                remaining.min(usize::try_from(MAX_PIXEL_CHUNK_BYTES).unwrap_or(usize::MAX)),
            )
            .unwrap_or(MAX_PIXEL_CHUNK_BYTES);
            let chunk = self
                .request(async {
                    self.observer
                        .lock()
                        .await
                        .pixels(PixelRequest {
                            revision,
                            image_id: definition.id.0,
                            generation: definition.generation.0,
                            offset: rgba.len() as u64,
                            length,
                        })
                        .await
                })
                .await?;
            rgba.extend_from_slice(&chunk.data);
            if chunk.final_chunk != (rgba.len() == total) {
                return Err(Failure::from(ClientError::Protocol));
            }
        }
        Ok(DisplayImage {
            key: image_key(definition),
            width: definition.width,
            height: definition.height,
            rgba,
        })
    }

    #[flutter_rust_bridge::frb(ignore)]
    async fn request<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, ClientError>>,
    ) -> Result<T, Failure> {
        let mut cancellation = self.cancellation()?;
        // An answer that is already here stands, whatever closes after it: a
        // write reported as closed would look unsent.
        let result = tokio::select! {
            biased;
            _ = cancellation.changed() => Err(ClientError::Closed),
            result = operation => result,
        };
        if *cancellation.borrow() {
            self.observer.lock().await.disconnect();
        }
        result.map_err(Failure::from)
    }

    #[flutter_rust_bridge::frb(ignore)]
    fn cancellation(&self) -> Result<watch::Receiver<bool>, Failure> {
        let receiver = self.cancelled.subscribe();
        if *receiver.borrow() {
            return Err(Failure::from(ClientError::Closed));
        }
        Ok(receiver)
    }
}

/// Keep `preview` as the screen last returned for its session, and say
/// whether it differs from the one kept before.
fn newly_shown(
    cache: &mut std::collections::HashMap<String, Frame>,
    preview: &session::Preview,
) -> bool {
    if cache.get(&preview.session_id) == Some(&preview.frame) {
        return false;
    }
    cache.insert(preview.session_id.clone(), preview.frame.clone());
    true
}

/// The page of one workflow run, for a repository GitHub could have named.
/// The name comes from the computer and ends up in a link, so anything else
/// yields no link at all.
fn run_link(repository: &str, run_id: u64) -> Option<String> {
    let named = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let (owner, name) = repository.split_once('/')?;
    (named(owner) && named(name))
        .then(|| format!("https://github.com/{repository}/actions/runs/{run_id}"))
}

/// How far this phone's clock is ahead of a computer's that reads `theirs`
/// seconds since 1970; negative when it is behind.
fn clock_ahead(theirs: u64) -> i64 {
    let ours = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    i64::try_from(ours)
        .unwrap_or(i64::MAX)
        .saturating_sub(i64::try_from(theirs).unwrap_or(i64::MAX))
}

/// A project as the app shows it, with the computer's times moved onto this
/// phone's clock, which is `ahead` seconds ahead of the computer's. A phone
/// then counts a run's time against its own clock, however wrong either is.
fn project_view(revision: u64, shown: &project::Project, ahead: i64) -> ProjectView {
    let seconds = |at: Option<u64>| {
        let theirs = i64::try_from(at?).ok()?;
        u32::try_from(theirs.saturating_add(ahead)).ok()
    };
    ProjectView {
        revision,
        ci: shown
            .ci
            .iter()
            .map(|head| CiHeadView {
                branch: head.branch.clone(),
                sha: head.head_sha.chars().take(7).collect(),
                state: head.state.into(),
                stale: head.stale,
                workflows: head
                    .workflows
                    .iter()
                    .map(|run| WorkflowView {
                        name: run.name.clone(),
                        state: run.state.into(),
                        started_at: seconds(run.started_at_epoch_secs),
                        updated_at: seconds(run.updated_at_epoch_secs),
                        link: run_link(&head.repository, run.run_id),
                    })
                    .collect(),
            })
            .collect(),
        board: shown.board.as_ref().map(|board| BoardHeadView {
            revision: board.revision,
            totals: BoardTotals {
                backlog: board.totals.backlog,
                ready: board.totals.ready,
                in_progress: board.totals.in_progress,
                blocked: board.totals.blocked,
                done: board.totals.done,
            },
            problem: board.problem.clone(),
        }),
    }
}

fn lane_views(lanes: &project::Lanes) -> Vec<LaneView> {
    const QUEUES: [BoardQueue; 5] = [
        BoardQueue::Backlog,
        BoardQueue::Ready,
        BoardQueue::InProgress,
        BoardQueue::Blocked,
        BoardQueue::Done,
    ];
    QUEUES
        .into_iter()
        .zip(lanes.all())
        .map(|(queue, lane)| LaneView {
            queue,
            total: lane.total,
            issues: lane
                .issues
                .iter()
                .map(|issue| IssueView {
                    id: issue.id.clone(),
                    title: issue.title.clone(),
                    priority: issue.priority,
                    blockers: issue.blocker_ids.clone(),
                    epic: issue.epic.clone(),
                    updated_at: issue.updated_at.clone(),
                })
                .collect(),
        })
        .collect()
}

fn display_placement(
    key: &str,
    placement: &TerminalImagePlacement,
    geometry: PlacementGeometry,
) -> DisplayPlacement {
    DisplayPlacement {
        key: key.to_owned(),
        layer: match image_phase(placement) {
            ImagePaintPhase::BehindCellBackgrounds => 0,
            ImagePaintPhase::Negative => 1,
            ImagePaintPhase::Nonnegative => 2,
        },
        source_x: placement.source.x,
        source_y: placement.source.y,
        source_width: placement.source.width,
        source_height: placement.source.height,
        left_cells: f64::from(geometry.destination.left),
        top_cells: f64::from(geometry.destination.top),
        width_cells: f64::from(geometry.destination.width),
        height_cells: f64::from(geometry.destination.height),
        clip_left_cells: f64::from(geometry.clip.left),
        clip_top_cells: f64::from(geometry.clip.top),
        clip_width_cells: f64::from(geometry.clip.width),
        clip_height_cells: f64::from(geometry.clip.height),
    }
}

fn image_key(definition: &TerminalImageDefinition) -> String {
    format!("{}:{}", definition.generation.0, definition.id.0)
}

fn failure(code: FailureCode, message: &str) -> Failure {
    Failure { code, message: message.into(), fingerprint: None, input_uncertain: false }
}

fn parse_pin(value: &str) -> Result<[u8; 32], Failure> {
    if value.len() != 64 || !value.is_ascii() {
        return Err(failure(FailureCode::Pin, "Saved host fingerprint is invalid."));
    }
    let mut bytes = [0u8; 32];
    for (byte, pair) in bytes.iter_mut().zip(value.as_bytes().chunks_exact(2)) {
        let hex = std::str::from_utf8(pair)
            .map_err(|_| failure(FailureCode::Pin, "Invalid host fingerprint."))?;
        *byte = u8::from_str_radix(hex, 16)
            .map_err(|_| failure(FailureCode::Pin, "Invalid host fingerprint."))?;
    }
    Ok(bytes)
}

fn window_view(window: &scribe_remote_core::layout::Window) -> WindowView {
    let placed = window.place();
    WindowView {
        id: placed.window_id,
        aspect: f64::from(placed.aspect),
        workspaces: placed
            .workspaces
            .into_iter()
            .map(|workspace| WorkspaceView {
                id: workspace.workspace_id,
                name: workspace.name,
                accent: parse_accent(&workspace.accent),
                left: f64::from(workspace.area.left),
                top: f64::from(workspace.area.top),
                width: f64::from(workspace.area.width),
                height: f64::from(workspace.area.height),
                active_tab: u32::try_from(workspace.active_tab).unwrap_or(0),
                tabs: workspace
                    .tabs
                    .into_iter()
                    .map(|panes| TabView {
                        panes: panes
                            .into_iter()
                            .map(|placed| PaneView {
                                session_id: placed.pane.session_id,
                                columns: placed.pane.columns,
                                rows: placed.pane.rows,
                                left: f64::from(placed.area.left),
                                top: f64::from(placed.area.top),
                                width: f64::from(placed.area.width),
                                height: f64::from(placed.area.height),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// `#rrggbb` as opaque ARGB.
fn parse_accent(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#').filter(|hex| hex.len() == 6)?;
    u32::from_str_radix(hex, 16).ok().map(|rgb| 0xff00_0000 | rgb)
}

fn display_control(control: &ControlStatus) -> ControlState {
    // Spelled out, so that a role added to the shared client has to be
    // given its place here. One this build has no name for holds nothing
    // and awaits nothing: the phone views, and may claim only if the
    // computer says so.
    let (yours, pending) = match control.role {
        ControlRole::Holder => (true, false),
        ControlRole::Pending => (false, true),
        ControlRole::Observer | ControlRole::Unknown => (false, false),
    };
    ControlState {
        holder: control.holder.clone(),
        yours,
        can_claim: control.can_claim,
        pending,
        shared: control.shared,
        refusal: control.refusal.map(|reason| refusal_sentence(reason).into()),
    }
}

fn display_frame(frame: Frame, control: &ControlStatus) -> DisplayFrame {
    let count = usize::from(frame.columns) * usize::from(frame.rows);
    let mut result = DisplayFrame {
        control: display_control(control),
        scene: None,
        columns: frame.columns,
        rows: frame.rows,
        text: Vec::with_capacity(count),
        foreground: Vec::with_capacity(count),
        background: Vec::with_capacity(count),
        styles: Vec::with_capacity(count),
        underlines: Vec::with_capacity(count),
        cursor_column: frame.cursor.column,
        cursor_row: frame.cursor.row,
        cursor_visible: frame.cursor.visible,
        history_offset: frame.history_offset,
        available_history: frame.available_history,
        wheel: frame.modes.wheel,
    };
    for run in frame.lines.into_iter().flatten() {
        let mut fg = resolve_color(run.cell.foreground);
        let mut bg = resolve_color(run.cell.background);
        if run.cell.style.contains(CellStyle::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if run.cell.style.contains(CellStyle::HIDDEN) {
            fg = bg;
        }
        // Spelled out, so that reordering the wire enum cannot quietly
        // change what the phone draws.
        let underline = match run.cell.underline {
            Underline::None => 0,
            Underline::Single => 1,
            Underline::Double => 2,
            Underline::Curly => 3,
            Underline::Dotted => 4,
            Underline::Dashed => 5,
        };
        for _ in 0..run.count {
            result.text.push(run.cell.text.clone());
            result.foreground.push(fg);
            result.background.push(bg);
            result.styles.push(run.cell.style.0);
            result.underlines.push(underline);
        }
    }
    result
}

fn resolve_color(color: Color) -> u32 {
    match color {
        Color::Rgb { r, g, b } => {
            0xff000000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
        }
        Color::Named(256 | 267 | 268) => 0xffe6e8ed,
        Color::Named(257) => 0xff101216,
        Color::Named(258) => 0xff9dcdb6,
        Color::Named(259..=266) => match color {
            Color::Named(index) => indexed_color(index - 259),
            _ => 0xffe6e8ed,
        },
        Color::Named(index) => indexed_color(index),
        Color::Indexed(index) => indexed_color(u16::from(index)),
    }
}

/// The sixteen ANSI colours of the desktop's default theme, which the phone's
/// ground and text already follow. xterm's own blue is 1.5:1 on that ground.
const ANSI: [u32; 16] = [
    0xff27_272a,
    0xffef_4444,
    0xff22_c55e,
    0xffea_b308,
    0xff3b_82f6,
    0xffa8_55f7,
    0xff06_b6d4,
    0xffd4_d4d8,
    0xff52_525b,
    0xfff8_7171,
    0xff4a_de80,
    0xfffa_cc15,
    0xff60_a5fa,
    0xffc0_84fc,
    0xff22_d3ee,
    0xfffa_fafa,
];

fn indexed_color(index: u16) -> u32 {
    if let Some(color) = ANSI.get(usize::from(index)) {
        return *color;
    }
    let [r, g, b] = scribe_remote_core::palette::xterm_rgb(u8::try_from(index).unwrap_or(u8::MAX));
    0xff00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}

#[cfg(test)]
mod tests {
    use super::*;
    use scribe_remote_core::frame::{Cell, Cursor, CursorShape, FrameError, InputModes, Run};

    const RED: Color = Color::Indexed(1);
    const BLUE: Color = Color::Indexed(4);

    /// What the phone is handed for a screen of one red-on-blue cell.
    fn one_cell(underline: Underline, style: u16) -> Frame {
        let cell = Cell {
            text: "x".into(),
            foreground: RED,
            background: BLUE,
            underline_color: None,
            underline,
            style: CellStyle(style),
        };
        Frame {
            columns: 1,
            rows: 1,
            lines: vec![vec![Run { count: 1, cell }]],
            cursor: Cursor { column: 0, row: 0, shape: CursorShape::Block, visible: true },
            modes: InputModes::default(),
            alternate_screen: false,
            history_offset: 0,
            available_history: 0,
            images: None,
        }
    }

    fn shown(underline: Underline, style: u16) -> DisplayFrame {
        display_frame(one_cell(underline, style), &ControlStatus::default())
    }

    // @lat: [[test#Test Harness#Mobile Session Observer]]
    #[tokio::test]
    async fn shutdown_keeps_its_reason_whether_it_interrupts_input_or_a_read() {
        for (reason, code, sent) in [
            (Refusal::NotReady, FailureCode::Closed, true),
            (Refusal::Disabled, FailureCode::AccessDenied, true),
            (Refusal::AccessRevoked, FailureCode::AccessDenied, false),
        ] {
            check_input_shutdown(reason, code, sent).await;
        }
    }

    async fn check_input_shutdown(reason: Refusal, code: FailureCode, sent: bool) {
        use scribe_remote_core::{
            bootstrap::{PREAMBLE_LIMIT, SESSION_VERSION},
            framing::{self, REQUEST_LIMIT, RESPONSE_LIMIT},
            session::{Request, Response},
        };
        use tokio::io::AsyncReadExt;

        let (stream, mut peer) = tokio::io::duplex(1024);
        let host = async {
            let attachment_id = "00000000-0000-0000-0000-000000000001".to_owned();
            framing::write(
                &mut peer,
                &Response::Welcome {
                    version: SESSION_VERSION,
                    connection_id: "test".into(),
                    control_available: true,
                    layout: false,
                    project: false,
                },
                PREAMBLE_LIMIT,
            )
            .await
            .unwrap();
            let attach: Request = framing::read(&mut peer, REQUEST_LIMIT).await.unwrap();
            framing::write(
                &mut peer,
                &Response::Attached {
                    request_id: attach.id(),
                    attachment_id: attachment_id.clone(),
                    session_id: "one".into(),
                },
                RESPONSE_LIMIT,
            )
            .await
            .unwrap();
            let read: Request = framing::read(&mut peer, REQUEST_LIMIT).await.unwrap();
            framing::write(
                &mut peer,
                &Response::Frame {
                    request_id: read.id(),
                    attachment_id,
                    frame: Box::new(one_cell(Underline::None, 0)),
                    control: ControlStatus { shared: true, ..ControlStatus::default() },
                },
                RESPONSE_LIMIT,
            )
            .await
            .unwrap();
            let interrupted: Request = framing::read(&mut peer, REQUEST_LIMIT).await.unwrap();
            assert_eq!(sent, matches!(interrupted, Request::Input { .. }));
            framing::write(&mut peer, &Response::Shutdown { reason }, RESPONSE_LIMIT)
                .await
                .unwrap();
            assert_eq!(peer.read(&mut [0]).await.unwrap(), 0, "no further input crossed the link");
        };
        let phone = async {
            let remote = RemoteSession::over(Observer::over(stream).await.unwrap());
            remote.attach("one".into()).await.unwrap();
            remote.frame(0, true, None, vec![]).await.unwrap();
            let error = if sent {
                remote.send_text("once".into(), true).await.unwrap_err()
            } else {
                // Poll the read first so the input must wait for the observer.
                let (read, input) = tokio::join!(biased;
                    remote.frame(0, true, None, vec![]),
                    remote.send_text("once".into(), true),
                );
                assert_eq!(read.err().map(|error| error.code), Some(code));
                input.unwrap_err()
            };
            assert_eq!(error.code, code);
            assert_eq!(error.input_uncertain, sent);
        };
        tokio::join!(phone, host);
    }

    // @lat: [[test#Test Harness#Mobile Session Observer]]
    #[tokio::test]
    async fn an_answer_that_beat_the_close_is_not_reported_as_closed() {
        let remote = RemoteSession::over(crate::demo::connect().await.unwrap());
        let written = remote.request(async {
            remote.close();
            Ok("written")
        });
        assert_eq!(written.await.ok(), Some("written"));
        let later = remote.request(async { Ok(()) }).await.unwrap_err();
        assert_eq!(later.code, FailureCode::Closed);
    }

    #[test]
    fn every_underline_reaches_the_phone_as_its_own_number() {
        let kinds = [
            Underline::None,
            Underline::Single,
            Underline::Double,
            Underline::Curly,
            Underline::Dotted,
            Underline::Dashed,
        ];
        for (number, underline) in (0u8..).zip(kinds) {
            assert_eq!(shown(underline, 0).underlines, [number]);
        }
    }

    #[test]
    fn inverse_and_hidden_cells_are_folded_into_their_colours() {
        let (red, blue) = (ANSI[1], ANSI[4]);
        let plain = shown(Underline::None, 0);
        assert_eq!((plain.foreground[0], plain.background[0]), (red, blue));
        let inverse = shown(Underline::None, CellStyle::INVERSE);
        assert_eq!((inverse.foreground[0], inverse.background[0]), (blue, red));
        let hidden = shown(Underline::None, CellStyle::HIDDEN);
        assert_eq!((hidden.foreground[0], hidden.background[0]), (blue, blue));
    }

    #[test]
    fn held_modifiers_become_the_bits_the_encoder_reads() {
        let all: Modifiers = Held { shift: true, alt: true, control: true }.into();
        assert!(all.shift() && all.alt() && all.control());
        let control: Modifiers = Held { shift: false, alt: false, control: true }.into();
        assert!(control.control() && !control.shift() && !control.alt());
    }

    #[test]
    fn a_paste_is_plain_text_within_the_limit() {
        assert!(paste_problem("ls -la\n\tcd /tmp\r\n".into()).is_none());
        assert!(paste_problem(String::new()).is_some());
        assert!(paste_problem("\u{1b}[2J".into()).is_some());
        assert!(paste_problem("x".repeat(MAX_TEXT_BYTES)).is_none());
        assert!(paste_problem("x".repeat(MAX_TEXT_BYTES + 1)).is_some());
    }

    #[test]
    fn a_fingerprint_is_sixty_four_hex_digits() {
        assert_eq!(parse_pin(&"0f".repeat(32)).unwrap(), [0x0f; 32]);
        assert_eq!(parse_pin("0f").unwrap_err().code, FailureCode::Pin);
        assert_eq!(parse_pin(&"zz".repeat(32)).unwrap_err().code, FailureCode::Pin);
    }

    #[test]
    fn a_fingerprint_reads_as_the_words_its_computer_shows() {
        let fingerprint = "ab".repeat(32);
        let spoken = fingerprint_words(fingerprint).unwrap();
        assert_eq!(spoken, scribe_remote_core::fingerprint::words(&[0xab; 32]));
        assert_eq!(spoken.split(' ').count(), 6);
        assert!(fingerprint_words("not one".into()).is_none());
    }

    #[test]
    fn a_failed_socket_reaches_the_phone_without_an_error_number() {
        use std::io::{Error, ErrorKind};
        let said = |kind| Failure::from(ClientError::Io(Error::from(kind)));
        let refused = said(ErrorKind::ConnectionRefused);
        assert_eq!(refused.code, FailureCode::Connection);
        assert!(refused.message.contains("Scribe is running"));
        assert!(said(ErrorKind::BrokenPipe).message.contains("was lost"));
        // The system's own wording for an unreachable host names its errno.
        let raw = || Error::from_raw_os_error(65);
        assert!(raw().to_string().contains("os error"));
        // A dial fails as the first of these, a link already up as the
        // second and a handshake as the third.
        for error in [
            ClientError::Io(raw()),
            ClientError::Wire(WireError::Io(raw())),
            ClientError::Tls(LanTlsError::Handshake(raw())),
        ] {
            assert!(error.to_string().contains("os error"));
            let failure = Failure::from(error);
            assert_eq!(failure.code, FailureCode::Connection);
            assert!(failure.message.starts_with("Could not reach"), "{}", failure.message);
        }
        let dropped = ClientError::Wire(WireError::Io(Error::from(ErrorKind::ConnectionReset)));
        assert!(Failure::from(dropped).message.contains("was lost"));
    }

    /// The refusal after `reason`, so that the walk below covers every one:
    /// a refusal added to the shared client stops this compiling until it
    /// is given its place.
    fn refusal_after(reason: Refusal) -> Option<Refusal> {
        Some(match reason {
            Refusal::SessionNotFound => Refusal::StaleAttachment,
            Refusal::StaleAttachment => Refusal::InvalidRequest,
            Refusal::InvalidRequest => Refusal::ResourceLimit,
            Refusal::ResourceLimit => Refusal::ImagesUnavailable,
            Refusal::ImagesUnavailable => Refusal::StaleScene,
            Refusal::StaleScene => Refusal::Disabled,
            Refusal::Disabled => Refusal::AccessRevoked,
            Refusal::AccessRevoked => Refusal::InternalError,
            Refusal::InternalError => Refusal::DesktopUpdateRequired,
            Refusal::DesktopUpdateRequired => Refusal::ApprovalRequired,
            Refusal::ApprovalRequired => Refusal::ApprovalDenied,
            Refusal::ApprovalDenied => Refusal::ControlLost,
            Refusal::ControlLost => Refusal::InputBusy,
            Refusal::InputBusy => Refusal::RepeatedInput,
            Refusal::RepeatedInput => Refusal::NotReady,
            Refusal::NotReady => Refusal::Unknown,
            Refusal::Unknown => return None,
        })
    }

    #[test]
    fn every_refusal_reaches_the_phone_as_a_sentence_of_its_own() {
        let all: Vec<Refusal> =
            std::iter::successors(Some(Refusal::SessionNotFound), |reason| refusal_after(*reason))
                .collect();
        assert_eq!(all.len(), 17);
        let mut sentences = std::collections::HashSet::new();
        for reason in all {
            let name = format!("{reason:?}");
            let failure = Failure::from(ClientError::Refused(reason));
            // Neither the developer's wording nor the name of the reason.
            assert!(!failure.message.contains("refused:"), "{name}");
            assert!(!failure.message.contains(&name), "{name}: {}", failure.message);
            assert!(failure.message.ends_with('.'), "{name}");
            assert!(sentences.insert(failure.message.clone()), "{name} shares its sentence");
            let expected = match reason {
                Refusal::SessionNotFound | Refusal::StaleAttachment => FailureCode::SessionEnded,
                Refusal::StaleScene => FailureCode::StaleScene,
                Refusal::NotReady => FailureCode::NotReady,
                Refusal::Disabled | Refusal::AccessRevoked => FailureCode::AccessDenied,
                _ => FailureCode::Refused,
            };
            assert_eq!(failure.code, expected, "{name}");
            // A refusal is an answer, and nothing is redialled over one.
            assert!(!link_lost(failure.code), "{name}");
            // A session's control status says it in the same words.
            let status = ControlStatus { refusal: Some(reason), ..ControlStatus::default() };
            assert_eq!(display_control(&status).refusal, Some(failure.message), "{name}");
        }
    }

    /// One of each failure the shared client reports, with the code the app
    /// acts on and a few of the words a person reads.
    #[tokio::test]
    async fn every_failure_is_given_its_code_and_a_sentence() {
        use std::io::{Error, ErrorKind};
        let reset = || Error::from(ErrorKind::ConnectionReset);
        // A message of one byte that is no MessagePack at all.
        let garbled = [0, 0, 0, 1, 0xc1];
        let undecoded =
            scribe_remote_core::framing::read::<String, _>(&mut garbled.as_slice(), 16).await;
        let undecoded = undecoded.unwrap_err();
        assert!(matches!(undecoded, WireError::Decode(_)));
        let pin = "ab".repeat(32);
        let table = [
            (ClientError::Wire(WireError::Io(reset())), FailureCode::Connection, "was lost"),
            (ClientError::Wire(WireError::Limit), FailureCode::Connection, "could not read"),
            (ClientError::Wire(undecoded), FailureCode::Connection, "could not read"),
            (ClientError::Io(reset()), FailureCode::Connection, "was lost"),
            (
                ClientError::Tls(LanTlsError::Handshake(reset())),
                FailureCode::Connection,
                "was lost",
            ),
            (
                ClientError::Tls(LanTlsError::Handshake(Error::from(ErrorKind::InvalidData))),
                FailureCode::Connection,
                "secure connection",
            ),
            (
                ClientError::Tls(LanTlsError::MissingPeerCert),
                FailureCode::Connection,
                "secure connection",
            ),
            (ClientError::Frame(FrameError::Cell), FailureCode::Connection, "could not read"),
            (ClientError::Protocol, FailureCode::Connection, "could not read"),
            (ClientError::Timeout, FailureCode::Timeout, "in time"),
            (ClientError::Closed, FailureCode::Closed, "is closed"),
            (ClientError::Shutdown(Refusal::AccessRevoked), FailureCode::AccessDenied, "removed"),
            (ClientError::Shutdown(Refusal::Disabled), FailureCode::AccessDenied, "turned off"),
            (ClientError::Shutdown(Refusal::NotReady), FailureCode::Closed, "ended the connection"),
            (
                ClientError::Authentication("declined".into()),
                FailureCode::AccessDenied,
                "not approved",
            ),
            (
                ClientError::Authentication("disabled".into()),
                FailureCode::AccessDenied,
                "turned off",
            ),
            (ClientError::Authentication("busy".into()), FailureCode::Authentication, "too many"),
            (
                ClientError::Authentication("not_trusted_network".into()),
                FailureCode::Authentication,
                "network it trusts",
            ),
            (ClientError::Incompatible, FailureCode::UpdateHost, "Update both"),
            (ClientError::Refused(Refusal::InputBusy), FailureCode::Refused, "busy"),
            (ClientError::Refused(Refusal::StaleScene), FailureCode::StaleScene, "images changed"),
            (
                ClientError::Refused(Refusal::SessionNotFound),
                FailureCode::SessionEnded,
                "has ended",
            ),
            (ClientError::UnverifiedHost(pin.clone()), FailureCode::VerifyHost, "identity"),
            (ClientError::HostChanged, FailureCode::HostChanged, "forget it"),
        ];
        for (error, code, words) in table {
            let raw = error.to_string();
            let retryable = matches!(
                error,
                ClientError::Wire(_)
                    | ClientError::Io(_)
                    | ClientError::Tls(_)
                    | ClientError::Frame(_)
                    | ClientError::Protocol
                    | ClientError::Timeout
                    | ClientError::Closed
                    | ClientError::Shutdown(Refusal::NotReady)
            );
            let unverified = matches!(error, ClientError::UnverifiedHost(_));
            let failure = Failure::from(error);
            assert_eq!(failure.code, code, "{raw}");
            assert_eq!(link_lost(failure.code), retryable, "{raw}");
            assert!(failure.message.contains(words), "{raw}: {}", failure.message);
            assert!(failure.message.starts_with(char::is_uppercase), "{raw}");
            assert!(failure.message.ends_with('.'), "{raw}");
            // Only a computer not seen before comes with its fingerprint.
            assert_eq!(failure.fingerprint, unverified.then(|| pin.clone()), "{raw}");
        }
    }

    #[test]
    fn a_role_newer_than_this_app_views_and_the_known_ones_read_as_themselves() {
        let shown = |role, can_claim| {
            let state =
                display_control(&ControlStatus { role, can_claim, ..ControlStatus::default() });
            (state.yours, state.pending, state.can_claim)
        };
        assert_eq!(shown(ControlRole::Holder, false), (true, false, false));
        assert_eq!(shown(ControlRole::Pending, false), (false, true, false));
        assert_eq!(shown(ControlRole::Observer, true), (false, false, true));
        // It neither types nor waits, and may ask only if the computer says so.
        assert_eq!(shown(ControlRole::Unknown, false), (false, false, false));
        assert_eq!(shown(ControlRole::Unknown, true), (false, false, true));
    }

    #[test]
    fn a_run_links_to_github_only_for_a_repository_github_could_name() {
        assert_eq!(
            run_link("acme/scribe.rs", 42).as_deref(),
            Some("https://github.com/acme/scribe.rs/actions/runs/42")
        );
        for odd in ["acme", "acme/", "/scribe", "acme/a/b", "acme/..", "acme/a?b", "a b/c", "a/b#c"]
        {
            assert_eq!(run_link(odd, 42), None, "{odd}");
        }
    }

    /// The demo's project through the bridge the app calls: the app holds
    /// each revision and is sent nothing while it still names the current one.
    #[tokio::test]
    async fn the_app_is_sent_a_project_and_a_board_only_when_they_changed() {
        let dial = Dial::new();
        let session = dial.connect_demo().await.unwrap();
        assert!(session.project_available());
        let rows = session.sessions().await.unwrap();
        let workspace = rows[0].workspace_id.clone();
        let shown = session.project(workspace.clone(), None).await.unwrap().expect("a project");
        assert_eq!(shown.ci[0].sha, "4f2a9c1");
        let run = &shown.ci[0].workflows[0];
        assert!(run.link.as_deref().unwrap().ends_with("/scribe-demo/project/actions/runs/1"));
        let head = shown.board.expect("a board");
        let board = session.board(workspace.clone(), None).await.unwrap().expect("lanes");
        let queues: Vec<BoardQueue> = board.lanes.iter().map(|lane| lane.queue).collect();
        assert_eq!(queues.first(), Some(&BoardQueue::Backlog));
        assert_eq!(queues.last(), Some(&BoardQueue::Done));
        assert_eq!((board.lanes.len(), board.revision), (5, head.revision));
        assert_eq!(head.totals.blocked, board.lanes[3].total);
        assert!(session.project(workspace.clone(), Some(shown.revision)).await.unwrap().is_none());
        assert!(session.board(workspace, Some(board.revision)).await.unwrap().is_none());
        // A workspace outside the project has no board, which is revision
        // zero and no lanes, and is not sent twice either.
        let notes = rows[3].workspace_id.clone();
        let outside = session.project(notes.clone(), None).await.unwrap().expect("a project");
        assert!(outside.ci.is_empty() && outside.board.is_none());
        let none = session.board(notes.clone(), None).await.unwrap().expect("no board");
        assert!(none.revision == 0 && none.lanes.is_empty());
        assert!(session.board(notes, Some(0)).await.unwrap().is_none());
    }

    /// A refusal through the bridge the app calls. The demo has no session
    /// of that name, which is what a computer answers once one has ended.
    #[tokio::test]
    async fn a_session_that_is_gone_is_reported_as_ended_and_the_link_stays_up() {
        let session = Dial::new().connect_demo().await.unwrap();
        let failure = session.attach("no such session".into()).await.unwrap_err();
        assert_eq!(failure.code, FailureCode::SessionEnded);
        assert_eq!(failure.message, "That session has ended.");
        assert_eq!(session.sessions().await.unwrap().len(), 4);
    }

    /// Previews through the bridge the app calls: a screen crosses it once
    /// and again only when it changed, or when it was not asked for in between.
    #[tokio::test]
    async fn a_preview_is_sent_again_only_when_it_changed_or_was_forgotten() {
        let session = Dial::new().connect_demo().await.unwrap();
        let rows = session.sessions().await.unwrap();
        let ids: Vec<String> = rows.iter().map(|row| row.id.clone()).collect();
        let first = session.previews(ids.clone()).await.unwrap();
        let mut shown: Vec<&str> =
            first.iter().map(|preview| preview.session_id.as_str()).collect();
        shown.sort_unstable();
        let mut asked: Vec<&str> = ids.iter().map(String::as_str).collect();
        asked.sort_unstable();
        assert_eq!(shown, asked);
        // The note on connecting a real computer never changes by itself.
        let note = rows[3].id.clone();
        assert!(session.previews(vec![note.clone()]).await.unwrap().is_empty());
        // Asking for nothing forgets them all, so the next asking returns it.
        assert!(session.previews(Vec::new()).await.unwrap().is_empty());
        let again = session.previews(vec![note.clone()]).await.unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].session_id, note);
    }

    /// A run's times are the computer's, and the two clocks need not agree.
    #[test]
    fn a_runs_times_are_moved_onto_the_phones_clock() {
        let run = project::Workflow {
            run_id: 1,
            name: "CI".into(),
            state: project::RunState::Running,
            started_at_epoch_secs: Some(1_000),
            updated_at_epoch_secs: None,
        };
        let shown = project::Project {
            ci: vec![project::CiHead {
                repository: "acme/scribe".into(),
                branch: "main".into(),
                head_sha: "0123456789".into(),
                state: project::RunState::Running,
                stale: false,
                workflows: vec![run],
            }],
            board: None,
        };
        // A phone five minutes ahead sees the run start five minutes later,
        // so that counting from its own clock gives the computer's answer.
        let ahead = project_view(7, &shown, 300);
        assert_eq!(ahead.ci[0].workflows[0].started_at, Some(1_300));
        assert_eq!((ahead.revision, ahead.ci[0].workflows[0].updated_at), (7, None));
        let behind = project_view(7, &shown, -400);
        assert_eq!(behind.ci[0].workflows[0].started_at, Some(600));
        // Its own clock read against a computer's it is ahead of.
        let now =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!((299..=301).contains(&clock_ahead(now - 300)));
    }

    #[test]
    fn only_a_lost_link_is_worth_trying_again() {
        assert!(link_lost(FailureCode::Connection));
        assert!(link_lost(FailureCode::Timeout));
        assert!(link_lost(FailureCode::Closed));
        assert!(!link_lost(FailureCode::InvalidSize));
        assert!(!link_lost(FailureCode::InputUncertain));
        // The computer answered, so its link is there to be used again.
        assert!(!link_lost(FailureCode::Refused));
        assert!(!link_lost(FailureCode::SessionEnded));
        assert!(!link_lost(FailureCode::NotReady));
        assert!(!link_lost(FailureCode::AccessDenied));
    }
}
