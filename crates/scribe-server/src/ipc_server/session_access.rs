//! Authenticated session access, separate from window registration and dispatch.
//!
//! One bounded pull response per connection keeps slow links off the PTY path.
//! Input uses explicit session leases; image-enabled viewports remain refused.
//! This module never grants legacy window access.

use std::{str::FromStr as _, time::Duration};

use scribe_remote_core::{
    bootstrap::SESSION_VERSION,
    framing::{self, REQUEST_LIMIT, RESPONSE_LIMIT, WireError},
    session::{AgentState, Refusal, Request, Response, SessionEntry},
};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{Arc, IpcServerState, REMOTE_IDLE_READ_TIMEOUT, SessionId, WorkspaceId};

pub(super) async fn register_desktop(context: &mut super::ClientDispatchContext<'_>) {
    {
        let mut shares = context.server.window_shares.write().await;
        let Some(participant) = shares
            .get_mut(&context.window_id)
            .and_then(|share| share.participant_for_writer_mut(context.writer))
        else {
            return;
        };
        participant.session_controls = super::SessionControlSupport::Supported;
    }
    notify_desktop_window(context.server, context.window_id).await;
}

/// Whether this desktop connection may reclaim or decide control for one of
/// its window's sessions: an opted-in local owner or the window's controller.
pub(super) async fn desktop_may_control(
    context: &super::ClientDispatchContext<'_>,
    session_id: SessionId,
) -> bool {
    if !super::session_owned_by_window(
        &context.server.workspace_manager,
        session_id,
        context.origin(),
    )
    .await
    {
        return false;
    }
    let shares = context.server.window_shares.read().await;
    shares.get(&context.window_id).is_some_and(|share| {
        share.participant_for_writer(context.writer).is_some_and(|participant| {
            participant.session_controls == super::SessionControlSupport::Supported
                && (matches!(participant.identity, super::ControllerIdentity::Local)
                    || share.is_controlled_by(context.writer))
        })
    })
}

pub(super) async fn reclaim_desktop(
    context: &mut super::ClientDispatchContext<'_>,
    session_id: SessionId,
) {
    if !desktop_may_control(context, session_id).await {
        return;
    }
    let handles = {
        let sessions = context.server.live_sessions.read().await;
        sessions.get(&session_id).map(|session| {
            (
                Arc::clone(&session.handles.pty_write),
                Arc::clone(&session.handles.input_authority),
                Arc::clone(&session.handles.input_handoff),
            )
        })
    };
    let Some((writer, authority, handoff)) = handles else { return };
    let reclaim = async {
        let _handoff = handoff.lock().await;
        let _write = writer.lock().await;
        authority.lock().unwrap_or_else(std::sync::PoisonError::into_inner).revoke();
    };
    if tokio::time::timeout(Duration::from_secs(2), reclaim).await.is_err() {
        super::send_error(
            context.writer,
            "Session input is busy; retry reclaim after the current paste finishes",
        )
        .await;
        return;
    }
    super::mobile_control::after_control_change(context.server, session_id).await;
    notify_desktop_window(context.server, context.window_id).await;
}

pub(super) async fn notify_desktop_window(server: &IpcServerState, window_id: super::WindowId) {
    let _order = server.remote_control.inventory_order.lock().await;
    let message = inventory(server, window_id).await;
    let writers: Vec<_> = {
        let shares = server.window_shares.read().await;
        shares
            .get(&window_id)
            .into_iter()
            .flat_map(|share| share.participants.values())
            .filter(|participant| {
                participant.session_controls == super::SessionControlSupport::Supported
            })
            .map(|participant| Arc::clone(&participant.writer))
            .collect()
    };
    for writer in writers {
        super::send_message(&writer, &message).await;
    }
}

/// Send the window's inventory to this connection alone, if it opted in.
///
/// For a frame the connection itself caused: a peer that floods stale input
/// fills its own output queue and not the other participants'. Whether it is
/// still in the window is asked once its turn has come: a connection displaced
/// while it waited is owed nothing more about the window it lost.
pub(super) async fn send_inventory(context: &super::ClientDispatchContext<'_>) {
    let _order = context.server.remote_control.inventory_order.lock().await;
    let supported = context
        .server
        .window_shares
        .read()
        .await
        .get(&context.window_id)
        .and_then(|share| share.participant_for_writer(context.writer))
        .is_some_and(|participant| {
            participant.session_controls == super::SessionControlSupport::Supported
        });
    if supported {
        let message = inventory(context.server, context.window_id).await;
        super::send_message(context.writer, &message).await;
    }
}

/// Who controls each of the window's sessions and its input generation, with
/// the open requests and the machine's connected devices.
///
/// The caller holds `RemoteControl::inventory_order` until it has queued the
/// answer. A registry read guard would not do: readers share it, and a control
/// change needs none. An inventory that overtook a newer one would leave the
/// client stamping, or refusing, keys by a generation that has gone.
async fn inventory(server: &IpcServerState, window_id: super::WindowId) -> super::ServerMessage {
    let ids = server.workspace_manager.read().await.sessions_for_window(window_id);
    let mut generations = std::collections::HashMap::new();
    let mut requests = Vec::new();
    let (holders, devices) = {
        let now = std::time::Instant::now();
        let sessions = server.live_sessions.read().await;
        let holders = ids
            .into_iter()
            .filter_map(|session_id| {
                let session = sessions.get(&session_id)?;
                let authority = session
                    .handles
                    .input_authority
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                generations.insert(session_id, authority.generation());
                if let Some(pending) = authority.pending(now) {
                    requests.push(scribe_common::protocol::SessionControlRequest {
                        session_id,
                        request_id: pending.request_id,
                        device_name: pending.label.clone(),
                    });
                }
                let holder = authority.holder(now)?;
                Some(scribe_common::protocol::SessionInputHolder {
                    session_id,
                    device_name: holder.label.clone(),
                })
            })
            .collect();
        (holders, connected_devices(server, &sessions, now))
    };
    super::ServerMessage::SessionControls { holders, generations, requests, devices }
}

/// Every connected phone or tablet with what it may do in its session. The
/// list is the machine's, not one window's, so presence shows everywhere.
fn connected_devices(
    server: &IpcServerState,
    sessions: &std::collections::HashMap<SessionId, super::LiveSession>,
    now: std::time::Instant,
) -> Vec<scribe_common::protocol::SessionDevice> {
    use scribe_common::protocol::{SessionDevice, SessionDeviceRole};
    let shared = server.remote_control.shares_input();
    server
        .remote_control
        .devices()
        .into_iter()
        .map(|(connection, device)| {
            let connection = crate::session_control::ConnectionId(connection);
            // A session that ended leaves its device connected but browsing.
            let open = device.session.and_then(|id| Some((id, sessions.get(&id)?)));
            let role = open.map_or(SessionDeviceRole::Viewing, |(_, live)| {
                let authority = live
                    .handles
                    .input_authority
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if authority.holder(now).is_some_and(|lease| lease.connection == connection) {
                    SessionDeviceRole::Controlling
                } else if authority.pending(now).is_some_and(|ask| ask.connection == connection) {
                    SessionDeviceRole::Requesting
                } else if shared {
                    SessionDeviceRole::Sharing
                } else {
                    SessionDeviceRole::Viewing
                }
            });
            SessionDevice {
                device_name: device.name,
                session_id: open.map(|(session, _)| session),
                role,
            }
        })
        .collect()
}

/// Tell every desktop window who is connected: a device arrived, left, or
/// opened or closed a session, or the sharing setting changed what it may do.
pub(super) async fn notify_desktop_windows(server: &IpcServerState) {
    let windows: Vec<_> = server.window_shares.read().await.keys().copied().collect();
    for window in windows {
        notify_desktop_window(server, window).await;
    }
}

#[derive(Clone, Copy)]
pub(super) struct ObserverIdentity<'a> {
    pub connection: crate::session_control::ConnectionId,
    pub label: &'a str,
}

#[derive(Clone, Copy)]
pub(super) struct Access<'a> {
    pub server: &'a IpcServerState,
    pub identity: ObserverIdentity<'a>,
}

pub(super) struct HeldControl {
    pub epoch: u64,
    pub window: Option<super::WindowId>,
}

pub(super) struct Attachment {
    pub id: String,
    pub session: SessionId,
    pub ready: bool,
    pub held: Option<HeldControl>,
    /// The last input sequence accepted while the host shared this session,
    /// where no lease exists to count them.
    pub shared_sequence: u64,
}

/// Called only after transport authorization, version selection and slot
/// registration. A sever signal cancels reads, capture and blocked writes alike.
pub(super) async fn serve<R, W>(
    mut reader: R,
    mut writer: W,
    server: &IpcServerState,
    mut revoked: tokio::sync::oneshot::Receiver<()>,
    identity: ObserverIdentity<'_>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let access = Access { server, identity };
    let mut attachment = None;
    track(access, None).await;
    let was_revoked = tokio::select! {
        biased;
        _ = &mut revoked => true,
        result = run(&mut reader, &mut writer, access, &mut attachment) => {
            if let Err(error) = result {
                tracing::debug!(%error, "session-profile connection ended");
            }
            false
        }
    };
    if let Some(target) = attachment.as_mut() {
        super::mobile_control::disconnect(access, target).await;
    }
    server.remote_control.forget_device(identity.connection.0);
    notify_desktop_windows(server).await;
    if was_revoked {
        let notice = Response::Shutdown { reason: Refusal::AccessRevoked };
        if !matches!(
            tokio::time::timeout(
                Duration::from_millis(250),
                framing::write(&mut writer, &notice, RESPONSE_LIMIT),
            )
            .await,
            Ok(Ok(()))
        ) {
            tracing::debug!("session revocation notice could not be delivered before close");
        }
    }
}

async fn run<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &mut W,
    access: Access<'_>,
    attachment: &mut Option<Attachment>,
) -> Result<(), WireError> {
    send(
        writer,
        &Response::Welcome {
            version: SESSION_VERSION,
            connection_id: SessionId::new().to_full_string(),
            control_available: true,
            layout: true,
            project: true,
        },
    )
    .await?;
    let mut last_request = 0;
    let mut cadence = tokio::time::interval(Duration::from_millis(50));
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let request = next_request(reader, access, attachment).await?;
        // Reads and pulls are paced to bound capture work. Typing is not: an
        // input costs one small PTY write and must not wait behind a tick.
        if !matches!(request, Request::Input { .. }) {
            cadence.tick().await;
        }
        let id = request.id();
        if id <= last_request {
            send(writer, &refused(id, Refusal::InvalidRequest)).await?;
            return Ok(());
        }
        last_request = id;
        let response = dispatch(request, attachment, access).await;
        match send(writer, &response).await {
            Err(WireError::Limit) => {
                if let Some(target) = attachment.as_mut() {
                    target.ready = false;
                    super::mobile_control::disconnect(access, target).await;
                }
                send(writer, &refused(id, Refusal::ResourceLimit)).await?;
            }
            result => {
                result?;
                if let (Some(target), Response::Frame { .. }) = (attachment.as_mut(), &response) {
                    target.ready = true;
                }
            }
        }
    }
}

async fn next_request<R: AsyncRead + Unpin>(
    reader: &mut R,
    access: Access<'_>,
    attachment: &mut Option<Attachment>,
) -> Result<Request, WireError> {
    let deadline = if let Some(target) = attachment.as_ref() {
        super::mobile_control::deadline(access, target).await
    } else {
        None
    };
    let read = tokio::time::timeout(
        REMOTE_IDLE_READ_TIMEOUT,
        framing::read::<Request, _>(reader, REQUEST_LIMIT),
    );
    tokio::pin!(read);
    if let Some(deadline) = deadline {
        tokio::select! {
            result = &mut read => return timed_read(result),
            () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                if let Some(target) = attachment.as_mut() { super::mobile_control::expire(access, target).await; }
            }
        }
    }
    // Preserve the partially read frame across the expiry branch.
    timed_read(read.await)
}

fn timed_read(
    result: Result<Result<Request, WireError>, tokio::time::error::Elapsed>,
) -> Result<Request, WireError> {
    result.map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::TimedOut, "session request timed out")
    })?
}

async fn send<W: AsyncWrite + Unpin>(writer: &mut W, response: &Response) -> Result<(), WireError> {
    tokio::time::timeout(Duration::from_secs(10), framing::write(writer, response, RESPONSE_LIMIT))
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "session response timed out")
        })?
}

const fn refused(request_id: u64, reason: Refusal) -> Response {
    Response::Refused { request_id, reason }
}

async fn dispatch(
    request: Request,
    attachment: &mut Option<Attachment>,
    access: Access<'_>,
) -> Response {
    let server = access.server;
    match request {
        Request::List { request_id } => {
            Response::Sessions { request_id, sessions: catalog(server).await }
        }
        Request::Ping { request_id } => Response::Pong { request_id },
        picker @ (Request::Layout { .. } | Request::Previews { .. }) => {
            super::session_layout::dispatch(picker, server).await
        }
        project @ (Request::Project { .. } | Request::Board { .. }) => {
            super::session_project::dispatch(project, server).await
        }
        Request::Attach { request_id, session_id } => {
            attach(request_id, &session_id, attachment, access).await
        }
        Request::Pixels {
            request_id,
            attachment_id,
            revision,
            image_id,
            generation,
            offset,
            length,
        } => {
            let Some(target) = attachment.as_ref().filter(|target| target.id == attachment_id)
            else {
                return refused(request_id, Refusal::StaleAttachment);
            };
            let pull = PixelPull { revision, image_id, generation, offset, length };
            match read_pixels(server, target.session, pull).await {
                Ok((data, final_chunk)) => Response::Pixels {
                    request_id,
                    revision,
                    image_id,
                    generation,
                    offset,
                    data,
                    final_chunk,
                },
                Err(reason) => refused(request_id, reason),
            }
        }
        Request::Read { request_id, attachment_id, history_offset, images } => {
            let Some(target) = attachment.as_mut().filter(|target| target.id == attachment_id)
            else {
                return refused(request_id, Refusal::StaleAttachment);
            };
            read(access, target, request_id, (history_offset, images)).await
        }
        Request::Detach { request_id, attachment_id } => {
            if attachment.as_ref().is_none_or(|target| target.id != attachment_id) {
                return refused(request_id, Refusal::StaleAttachment);
            }
            if let Some(target) = attachment.as_mut() {
                super::mobile_control::disconnect(access, target).await;
            }
            *attachment = None;
            track(access, None).await;
            Response::Detached { request_id }
        }
        action @ (Request::Claim { .. }
        | Request::Release { .. }
        | Request::Input { .. }
        | Request::Resize { .. }) => {
            super::mobile_control::dispatch(action, attachment.as_mut(), access).await
        }
    }
}

/// One viewport of the attached session with this connection's control
/// status, or the refusal that ends its readiness.
async fn read(
    access: Access<'_>,
    target: &mut Attachment,
    request_id: u64,
    (history_offset, images): (u32, bool),
) -> Response {
    match read_frame(access.server, target.session, history_offset, images).await {
        Ok(frame) => Response::Frame {
            request_id,
            attachment_id: target.id.clone(),
            frame: Box::new(frame),
            control: super::mobile_control::status(access, target, true).await,
        },
        Err(reason) => {
            target.ready = false;
            super::mobile_control::disconnect(access, target).await;
            // A session that ended stops being listed as open on this
            // device, once, however often the phone asks again.
            if reason == Refusal::SessionNotFound {
                track(access, None).await;
            }
            refused(request_id, reason)
        }
    }
}

async fn attach(
    request_id: u64,
    session_id: &str,
    attachment: &mut Option<Attachment>,
    access: Access<'_>,
) -> Response {
    if attachment.is_some() {
        return refused(request_id, Refusal::InvalidRequest);
    }
    let Ok(session) = SessionId::from_str(session_id) else {
        return refused(request_id, Refusal::SessionNotFound);
    };
    if !access.server.live_sessions.read().await.contains_key(&session) {
        return refused(request_id, Refusal::SessionNotFound);
    }
    let id = SessionId::new().to_full_string();
    *attachment =
        Some(Attachment { id: id.clone(), session, ready: false, held: None, shared_sequence: 0 });
    track(access, Some(session)).await;
    Response::Attached { request_id, attachment_id: id, session_id: session.to_full_string() }
}

/// Record the session this device has open and, when that is news, tell the
/// desktop windows.
async fn track(access: Access<'_>, session: Option<SessionId>) {
    let identity = access.identity;
    let label = display(identity.label, 128);
    if access.server.remote_control.track_device(identity.connection.0, &label, session) {
        notify_desktop_windows(access.server).await;
    }
}

pub(super) fn display(value: &str, limit: usize) -> String {
    value.chars().filter(|character| !character.is_control()).take(limit).collect()
}

/// The state the session list reports for an agent's state. Spelled out so
/// that a new or renamed state is a decision made here, not a change in what
/// phones are sent.
const fn agent_state(state: &scribe_common::ai_state::AiState) -> AgentState {
    use scribe_common::ai_state::AiState;
    match state {
        AiState::IdlePrompt => AgentState::IdlePrompt,
        AiState::Processing => AgentState::Processing,
        AiState::WaitingForInput => AgentState::WaitingForInput,
        AiState::PermissionPrompt => AgentState::PermissionPrompt,
        AiState::Error => AgentState::Error,
        AiState::WaitingForBackground => AgentState::WaitingForBackground,
    }
}

async fn catalog(server: &IpcServerState) -> Vec<SessionEntry> {
    let staged: Vec<(SessionId, WorkspaceId, SessionEntry)> = {
        let sessions = server.live_sessions.read().await;
        sessions
            .iter()
            .take(256)
            .map(|(id, live)| {
                let title = live
                    .meta
                    .task_label
                    .as_deref()
                    .or(live.meta.icon_title.as_deref())
                    .or(live.meta.title.as_deref())
                    .unwrap_or(&live.meta.shell_name);
                (
                    *id,
                    live.workspace_id,
                    SessionEntry {
                        session_id: id.to_full_string(),
                        workspace_id: live.workspace_id.to_full_string(),
                        window_id: None,
                        title: display(title, 256),
                        cwd: live
                            .meta
                            .cwd
                            .as_ref()
                            .map(|cwd| display(&cwd.to_string_lossy(), 1024)),
                        shell: display(&live.meta.shell_name, 64),
                        workspace: None,
                        ai_state: live
                            .meta
                            .ai_state
                            .as_ref()
                            .map(|state| agent_state(&state.state).name().to_owned()),
                    },
                )
            })
            .collect()
    };
    let workspaces = server.workspace_manager.read().await;
    let mut result: Vec<_> = staged
        .into_iter()
        .map(|(id, workspace, mut item)| {
            item.window_id = workspaces.window_for_session(id).map(super::WindowId::to_full_string);
            item.workspace = workspaces
                .workspace_info(workspace)
                .and_then(|info| info.0)
                .map(|name| display(&name, 256));
            item
        })
        .collect();
    result.sort_by(|left, right| {
        (&left.workspace, &left.title, &left.session_id).cmp(&(
            &right.workspace,
            &right.title,
            &right.session_id,
        ))
    });
    result
}

#[derive(Clone, Copy)]
struct PixelPull {
    revision: u64,
    image_id: u64,
    generation: u64,
    offset: u64,
    length: u32,
}

async fn read_pixels(
    server: &IpcServerState,
    id: SessionId,
    pull: PixelPull,
) -> Result<(scribe_remote_core::terminal_images::BoundedImageBytes, bool), Refusal> {
    if pull.length == 0 || pull.length > scribe_remote_core::frame::MAX_PIXEL_CHUNK_BYTES {
        return Err(Refusal::InvalidRequest);
    }
    let images = {
        let sessions = server.live_sessions.read().await;
        Arc::clone(&sessions.get(&id).ok_or(Refusal::SessionNotFound)?.handles.terminal_images)
    };
    let images = images.lock().await;
    if images.scene_revision() != pull.revision {
        return Err(Refusal::StaleScene);
    }
    let definition = images
        .canonical_definitions()
        .into_iter()
        .find(|definition| {
            definition.id.0 == pull.image_id && definition.generation.0 == pull.generation
        })
        .ok_or(Refusal::StaleScene)?;
    let end = pull.offset.checked_add(u64::from(pull.length)).ok_or(Refusal::InvalidRequest)?;
    if end > definition.rgba_bytes {
        return Err(Refusal::InvalidRequest);
    }
    let data = images
        .canonical_rgba_slice(&definition, pull.offset, pull.length)
        .ok_or(Refusal::ImagesUnavailable)?;
    let data = scribe_remote_core::terminal_images::BoundedImageBytes::new(data)
        .map_err(|_| Refusal::ResourceLimit)?;
    Ok((data, end == definition.rgba_bytes))
}

async fn read_frame(
    server: &IpcServerState,
    id: SessionId,
    history_offset: u32,
    images: bool,
) -> Result<scribe_remote_core::frame::Frame, Refusal> {
    tokio::time::timeout(Duration::from_secs(5), capture_frame(server, id, history_offset, images))
        .await
        .map_err(|_| Refusal::NotReady)?
}

fn capture_scene(images: &super::PtyTerminalImageState) -> scribe_remote_core::frame::SceneImages {
    let state = images.state();
    let definitions = images.canonical_definitions();
    let total: u64 = definitions.iter().map(|definition| definition.rgba_bytes).sum();
    let observation = images.grid_observer().observation();
    let (cell_width_pixels, cell_height_pixels) =
        (observation.cell_width_pixels, observation.cell_height_pixels);
    scribe_remote_core::frame::SceneImages {
        revision: images.scene_revision(),
        definitions,
        placements: images
            .canonical_placements()
            .into_iter()
            .filter(|(screen, _)| *screen == state.active_screen)
            .map(|(_, placement)| placement)
            .collect(),
        screen: state.active_screen,
        within_budget: total <= scribe_remote_core::frame::MAX_MOBILE_SCENE_BYTES,
        cell_width_pixels: cell_width_pixels.max(1),
        cell_height_pixels: cell_height_pixels.max(1),
    }
}

async fn capture_frame(
    server: &IpcServerState,
    id: SessionId,
    history_offset: u32,
    with_images: bool,
) -> Result<scribe_remote_core::frame::Frame, Refusal> {
    let (term, images, gate) = {
        let sessions = server.live_sessions.read().await;
        let live = sessions.get(&id).ok_or(Refusal::SessionNotFound)?;
        (
            Arc::clone(&live.handles.term),
            Arc::clone(&live.handles.terminal_images),
            Arc::clone(&live.handles.exit_gate),
        )
    };
    let mut stopped = gate.subscribe();
    let capture = async {
        loop {
            // Check synchronization under the same lock that commits images.
            let images = images.lock().await;
            let mut updates = images.presentation_updates();
            let pending = *updates.borrow();
            if pending {
                drop(images);
                updates.changed().await.map_err(|_| Refusal::SessionNotFound)?;
                continue;
            }
            let has_images =
                images.state().definition_count > 0 || images.state().placement_count > 0;
            if has_images && !with_images {
                return Err(Refusal::ImagesUnavailable);
            }
            let scene = with_images.then(|| capture_scene(&images));
            let term = term.lock_owned().await;
            if gate.is_finalized() {
                return Err(Refusal::SessionNotFound);
            }
            // CPU work is bounded; the image guard excludes ingress until done.
            let frame = tokio::task::spawn_blocking(move || {
                crate::session_frame::capture(&term, history_offset)
            })
            .await
            .map_err(|error| {
                tracing::error!(%error, "session viewport capture task failed");
                Refusal::InternalError
            })?;
            drop(images);
            let mut frame = frame.map_err(|_| Refusal::ResourceLimit)?;
            frame.images = scene;
            return Ok(frame);
        }
    };
    tokio::select! {
        biased;
        () = stopped.cancelled() => Err(Refusal::SessionNotFound),
        result = capture => result,
    }
}
