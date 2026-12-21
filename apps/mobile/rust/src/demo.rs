//! The demo computer: a Scribe host that lives inside the app.
//!
//! It answers the session protocol to the app's own client over an in-memory
//! pipe, so every screen works on it as on a real computer, with no network,
//! no pairing and nothing to approve. Its sessions are the small programs in
//! this file. Nothing is run on the phone: there is no shell behind them.

mod programs;
mod project;
mod screen;

use std::{
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use scribe_remote_core::{
    bootstrap::{PREAMBLE_LIMIT, SESSION_VERSION},
    client::{ClientError, Observer},
    frame::{Frame, validate_size},
    framing::{self, REQUEST_LIMIT, RESPONSE_LIMIT},
    layout::{Axis, Pane, PaneNode, Window, Workspace, WorkspaceNode},
    session::{
        ControlRole, ControlStatus, InputAction, InputOutcome, MAX_PREVIEWS, Preview, Refusal,
        Request, Response, SessionEntry,
    },
};

use programs::Program;
use screen::Screen;

/// The grid every demo session has on its computer. A phone that takes
/// control may fit a session to itself; releasing control puts this back.
const DESKTOP: (u16, u16) = (80, 24);

/// The one demo computer of this process. It outlives a connection, as a
/// real computer does: leaving the app and returning finds it as it was.
static COMPUTER: LazyLock<Shared> = LazyLock::new(|| Arc::new(Mutex::new(Host::new())));

type Shared = Arc<Mutex<Host>>;

/// Connect the app's client to the demo computer.
pub async fn connect() -> Result<Observer, ClientError> {
    connect_to(Arc::clone(&COMPUTER)).await
}

async fn connect_to(host: Shared) -> Result<Observer, ClientError> {
    // Large enough for a full frame, so a reply is written in one piece.
    let (near, far) = tokio::io::duplex(256 * 1024);
    tokio::spawn(serve(far, host));
    Observer::over(near).await
}

async fn serve(mut stream: tokio::io::DuplexStream, host: Shared) {
    let connection = locked(&host).join();
    let welcome = Response::Welcome {
        version: SESSION_VERSION,
        connection_id: format!("demo-{connection}"),
        control_available: true,
        layout: true,
        project: true,
    };
    if framing::write(&mut stream, &welcome, PREAMBLE_LIMIT).await.is_err() {
        return;
    }
    let mut attached = None;
    while let Ok(request) = framing::read::<Request, _>(&mut stream, REQUEST_LIMIT).await {
        let response = locked(&host).answer(connection, &mut attached, request, Instant::now());
        if framing::write(&mut stream, &response, RESPONSE_LIMIT).await.is_err() {
            break;
        }
    }
    // A phone that goes away gives back whatever it held.
    locked(&host).release_all(connection);
}

fn locked(host: &Shared) -> std::sync::MutexGuard<'_, Host> {
    host.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A session on the demo computer: its screen, the program behind it and
/// whichever connection controls it.
struct Session {
    id: &'static str,
    title: &'static str,
    cwd: &'static str,
    workspace: &'static str,
    columns: u16,
    rows: u16,
    screen: Screen,
    program: Program,
    /// The connection holding control and the epoch it was granted under.
    holder: Option<(u64, u64)>,
}

impl Session {
    fn new(
        id: &'static str,
        title: &'static str,
        workspace: &'static str,
        program: Program,
    ) -> Self {
        let mut screen = Screen::default();
        program.open(&mut screen);
        Self {
            id,
            title,
            cwd: program.cwd(),
            workspace,
            columns: DESKTOP.0,
            rows: DESKTOP.1,
            screen,
            program,
            holder: None,
        }
    }

    fn frame(&mut self, history_offset: u32, now: Instant) -> Frame {
        self.program.tick(&mut self.screen, now);
        let prompt = self.program.prompt();
        self.screen.frame(prompt.as_ref(), self.columns, self.rows, history_offset)
    }

    fn control(&self, connection: u64) -> ControlStatus {
        match self.holder {
            Some((holder, epoch)) if holder == connection => ControlStatus {
                holder: Some("This phone".into()),
                epoch: Some(epoch),
                role: ControlRole::Holder,
                can_claim: false,
                refusal: None,
                shared: false,
            },
            _ => ControlStatus { can_claim: true, ..ControlStatus::default() },
        }
    }

    fn release(&mut self) {
        self.holder = None;
        (self.columns, self.rows) = DESKTOP;
    }
}

struct Host {
    sessions: Vec<Session>,
    connections: u64,
    epochs: u64,
    attachments: u64,
    /// When this computer started, on the clock requests are answered by and
    /// in seconds since 1970, which is what a CI run's times are told in.
    started: (Instant, u64),
}

/// What a connection is attached to: the attachment's id and its session.
type Attached = Option<(String, usize)>;

impl Host {
    fn new() -> Self {
        let sessions = vec![
            Session::new(
                "5c1be000-0000-4000-8000-000000000001",
                "zsh",
                "project",
                Program::shell("~/scribe-demo"),
            ),
            Session::new(
                "5c1be000-0000-4000-8000-000000000002",
                "agent: fix the flaky retry test",
                "project",
                Program::agent(),
            ),
            Session::new(
                "5c1be000-0000-4000-8000-000000000003",
                "dev server",
                "project",
                Program::server(Instant::now()),
            ),
            Session::new(
                "5c1be000-0000-4000-8000-000000000004",
                "getting started",
                "notes",
                Program::guide(),
            ),
        ];
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        Self {
            sessions,
            connections: 0,
            epochs: 0,
            attachments: 0,
            started: (Instant::now(), epoch),
        }
    }

    fn join(&mut self) -> u64 {
        self.connections += 1;
        self.connections
    }

    fn release_all(&mut self, connection: u64) {
        for session in &mut self.sessions {
            if session.holder.is_some_and(|(holder, _)| holder == connection) {
                session.release();
            }
        }
    }

    fn answer(
        &mut self,
        connection: u64,
        attached: &mut Attached,
        request: Request,
        now: Instant,
    ) -> Response {
        let request_id = request.id();
        let refused = |reason| Response::Refused { request_id, reason };
        match request {
            Request::Ping { .. } => Response::Pong { request_id },
            Request::List { .. } => Response::Sessions { request_id, sessions: self.entries(now) },
            Request::Layout { .. } => Response::Layout { request_id, windows: vec![self.window()] },
            Request::Previews { session_ids, .. } => {
                Response::Previews { request_id, previews: self.previews(&session_ids, now) }
            }
            Request::Pixels { .. } => refused(Refusal::ImagesUnavailable),
            // A project belongs to a workspace, so neither needs a session.
            Request::Project { workspace_id, known, .. } => {
                let (started, epoch) = self.started;
                let elapsed = now.saturating_duration_since(started);
                let shown = project::project(&workspace_id, elapsed, epoch);
                let revision = shown.revision();
                Response::Project {
                    request_id,
                    revision,
                    now_epoch_secs: epoch + elapsed.as_secs(),
                    project: (known != Some(revision)).then_some(shown),
                }
            }
            Request::Board { workspace_id, known, .. } => {
                let lanes = project::lanes(&workspace_id);
                let revision = if lanes.is_some() { project::BOARD } else { 0 };
                let lanes = lanes.filter(|_| known != Some(revision)).map(Box::new);
                Response::Board { request_id, revision, lanes }
            }
            Request::Attach { session_id, .. } => {
                self.attach(connection, attached, &session_id).map_or_else(refused, |id| {
                    Response::Attached { request_id, attachment_id: id, session_id }
                })
            }
            Request::Detach { attachment_id, .. } => {
                match self.session_of(attached, &attachment_id) {
                    Some(index) => {
                        self.release_held(connection, index);
                        *attached = None;
                        Response::Detached { request_id }
                    }
                    None => refused(Refusal::StaleAttachment),
                }
            }
            other => match self.session_of(attached, attachment_of(&other)) {
                Some(index) => self.in_session(connection, index, other, now),
                None => refused(Refusal::StaleAttachment),
            },
        }
    }

    /// Requests about the one session a connection is attached to.
    fn in_session(
        &mut self,
        connection: u64,
        index: usize,
        request: Request,
        now: Instant,
    ) -> Response {
        let request_id = request.id();
        let refused = |reason| Response::Refused { request_id, reason };
        let Some(session) = self.sessions.get_mut(index) else {
            return refused(Refusal::SessionNotFound);
        };
        let held = session.holder.filter(|(holder, _)| *holder == connection).map(|held| held.1);
        match request {
            Request::Read { attachment_id, history_offset, .. } => Response::Frame {
                request_id,
                attachment_id,
                frame: Box::new(session.frame(history_offset, now)),
                control: session.control(connection),
            },
            Request::Claim { .. } => {
                self.epochs += 1;
                session.holder = Some((connection, self.epochs));
                Response::Control { request_id, control: session.control(connection) }
            }
            Request::Release { .. } => {
                if held.is_some() {
                    session.release();
                }
                Response::Control { request_id, control: session.control(connection) }
            }
            Request::Input { epoch, sequence, action, .. } if held == Some(epoch) => {
                session.program.tick(&mut session.screen, now);
                let outcome = if session.program.input(&mut session.screen, action, now) {
                    InputOutcome::Written
                } else {
                    InputOutcome::NoBytes
                };
                Response::Input { request_id, sequence, outcome }
            }
            Request::Resize { epoch, columns, rows, .. } if held == Some(epoch) => {
                if validate_size(columns, rows).is_err() {
                    return refused(Refusal::InvalidRequest);
                }
                (session.columns, session.rows) = (columns, rows);
                Response::Resized { request_id, columns, rows }
            }
            Request::Input { .. } | Request::Resize { .. } => refused(Refusal::ControlLost),
            _ => refused(Refusal::InvalidRequest),
        }
    }

    fn attach(
        &mut self,
        connection: u64,
        attached: &mut Attached,
        session_id: &str,
    ) -> Result<String, Refusal> {
        let index = self
            .sessions
            .iter()
            .position(|session| session.id == session_id)
            .ok_or(Refusal::SessionNotFound)?;
        // One attachment per connection: opening another session leaves the last.
        if let Some((_, previous)) = attached.take() {
            self.release_held(connection, previous);
        }
        self.attachments += 1;
        // The client expects an id of a UUID's length.
        let id = format!("a77ac4ed-0000-4000-8000-{:012x}", self.attachments);
        *attached = Some((id.clone(), index));
        Ok(id)
    }

    fn session_of(&self, attached: &Attached, attachment_id: &str) -> Option<usize> {
        attached.as_ref().filter(|(id, _)| id == attachment_id).map(|(_, index)| *index)
    }

    fn release_held(&mut self, connection: u64, index: usize) {
        if let Some(session) = self.sessions.get_mut(index)
            && session.holder.is_some_and(|(holder, _)| holder == connection)
        {
            session.release();
        }
    }

    fn entries(&mut self, now: Instant) -> Vec<SessionEntry> {
        self.sessions
            .iter_mut()
            .map(|session| {
                session.program.tick(&mut session.screen, now);
                SessionEntry {
                    session_id: session.id.into(),
                    workspace_id: session.workspace.into(),
                    window_id: Some(WINDOW.into()),
                    title: session.title.into(),
                    cwd: Some(session.cwd.into()),
                    shell: "zsh".into(),
                    workspace: Some(session.workspace.into()),
                    ai_state: session.program.agent_state().map(|state| state.name().into()),
                }
            })
            .collect()
    }

    fn previews(&mut self, session_ids: &[String], now: Instant) -> Vec<Preview> {
        session_ids
            .iter()
            .take(MAX_PREVIEWS)
            .filter_map(|id| {
                let session = self.sessions.iter_mut().find(|session| session.id == id)?;
                Some(Preview { session_id: id.clone(), frame: session.frame(0, now) })
            })
            .collect()
    }

    /// One window of two workspaces side by side: a project with a split tab
    /// and a second tab, and notes with one pane.
    fn window(&self) -> Window {
        let pane = |index: usize| {
            let session = self.sessions.get(index);
            PaneNode::Pane(Pane {
                session_id: session.map_or_else(String::new, |session| session.id.into()),
                columns: session.map_or(DESKTOP.0, |session| session.columns),
                rows: session.map_or(DESKTOP.1, |session| session.rows),
                cell_width: 8,
                cell_height: 17,
            })
        };
        let project = Workspace {
            id: "project".into(),
            name: Some("project".into()),
            accent: "#6e8bff".into(),
            tabs: vec![
                PaneNode::Split {
                    axis: Axis::SideBySide,
                    ratio: 0.5,
                    first: Box::new(pane(0)),
                    second: Box::new(pane(1)),
                },
                pane(2),
            ],
            active_tab: 0,
        };
        let notes = Workspace {
            id: "notes".into(),
            name: Some("notes".into()),
            accent: "#e9b44c".into(),
            tabs: vec![pane(3)],
            active_tab: 0,
        };
        Window {
            window_id: WINDOW.into(),
            root: WorkspaceNode::Split {
                axis: Axis::SideBySide,
                ratio: 0.66,
                first: Box::new(WorkspaceNode::Workspace(project)),
                second: Box::new(WorkspaceNode::Workspace(notes)),
            },
        }
    }
}

const WINDOW: &str = "demo-window";

/// The attachment a session request names; empty for one that names none.
fn attachment_of(request: &Request) -> &str {
    match request {
        Request::Read { attachment_id, .. }
        | Request::Claim { attachment_id, .. }
        | Request::Release { attachment_id, .. }
        | Request::Input { attachment_id, .. }
        | Request::Resize { attachment_id, .. } => attachment_id,
        _ => "",
    }
}

/// What a session does with input. Kept apart from [`InputAction`] so each
/// program reads keys one way.
pub(crate) enum Typed {
    Text(String),
    Enter,
    Backspace,
    Tab,
    Up,
    Down,
    /// Control held with a letter, lowercased.
    Control(char),
    /// A key the demo's programs have no use for.
    Other,
}

/// Break one input action into what was typed, in order.
pub(crate) fn typed(action: InputAction) -> Vec<Typed> {
    use scribe_remote_core::keyboard::{KeyToken, NamedKey};
    match action {
        InputAction::Text { text, submit } => {
            let mut typed = vec![Typed::Text(text)];
            if submit {
                typed.push(Typed::Enter);
            }
            typed
        }
        InputAction::Paste { text } => {
            let mut typed = Vec::new();
            for (index, line) in text.replace("\r\n", "\n").split('\n').enumerate() {
                if index > 0 {
                    typed.push(Typed::Enter);
                }
                typed.push(Typed::Text(line.replace('\t', "    ")));
            }
            typed
        }
        InputAction::Wheel { .. } => Vec::new(),
        InputAction::Key { key } if !key.is_down() => Vec::new(),
        InputAction::Key { key } => vec![match key.token {
            KeyToken::Char(letter) if key.modifiers.control() => {
                Typed::Control(letter.to_ascii_lowercase())
            }
            KeyToken::Char(_) if key.modifiers.alt() => Typed::Other,
            KeyToken::Char(letter) => Typed::Text(letter.into()),
            KeyToken::Named(NamedKey::Enter) => Typed::Enter,
            KeyToken::Named(NamedKey::Backspace) => Typed::Backspace,
            KeyToken::Named(NamedKey::Tab) => Typed::Tab,
            KeyToken::Named(NamedKey::Space) => Typed::Text(" ".into()),
            KeyToken::Named(NamedKey::ArrowUp) => Typed::Up,
            KeyToken::Named(NamedKey::ArrowDown) => Typed::Down,
            KeyToken::Named(_) => Typed::Other,
        }],
    }
}

#[cfg(test)]
mod tests;
