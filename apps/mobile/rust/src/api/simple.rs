//! Shared mobile connection boundary. Platform code owns encrypted storage.

use scribe_remote_core::{
    client::{ClientError, DeviceCredential, Observer, PixelRequest},
    frame::{CellStyle, Color, Frame, MAX_MOBILE_SCENE_BYTES, MAX_PIXEL_CHUNK_BYTES},
    image_geometry::{
        ImageGridGeometry, ImagePaintPhase, PlacementGeometry, Rect, classic_geometry,
        default_placeholder_placements, frame_placeholder_cells, image_phase, image_sort_key,
    },
    image_scene::CommittedImageScene,
    keyboard::{KeyInput, KeyLocation, KeyState, Modifiers, token_from_key_name},
    session::{ControlStatus, InputAction, InputOutcome, Refusal},
    terminal_images::{
        TerminalImageDefinition, TerminalImagePlacement, TerminalImagePlacementKind,
    },
};
use std::time::Duration;
use tokio::sync::{Mutex, watch};

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct Failure {
    pub code: String,
    pub message: String,
    pub fingerprint: Option<String>,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<ClientError> for Failure {
    fn from(error: ClientError) -> Self {
        let (code, fingerprint) = match &error {
            ClientError::UnverifiedHost(value) => ("verify_host", Some(value.clone())),
            ClientError::HostChanged => ("host_changed", None),
            ClientError::Incompatible => ("update_host", None),
            ClientError::NotTailnet => ("tailnet_route", None),
            ClientError::Timeout => ("timeout", None),
            ClientError::Closed => ("closed", None),
            ClientError::Refused(Refusal::StaleScene) => ("stale_scene", None),
            ClientError::Refused(_) => ("refused", None),
            ClientError::Authentication(_) => ("authentication", None),
            ClientError::Identity(_) => ("credential", None),
            _ => ("connection", None),
        };
        Self { code: code.into(), message: error.to_string(), fingerprint }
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

pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub workspace: Option<String>,
    pub cwd: Option<String>,
    pub state: Option<String>,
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

#[flutter_rust_bridge::frb(opaque)]
pub struct RemoteSession {
    observer: Mutex<Observer>,
    previous_frame: Mutex<Option<(Frame, ControlStatus)>>,
    pixels: Mutex<PixelCache>,
    layout_available: bool,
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
    pub tailnet: bool,
    pub credential: Option<Credential>,
    pub fingerprint: Option<String>,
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
}

async fn connect(options: ConnectionOptions) -> Result<RemoteSession, Failure> {
    let ConnectionOptions { host, port, tailnet, credential, fingerprint } = options;
    if host.is_empty() || host.len() > 253 || host.chars().any(char::is_whitespace) || port == 0 {
        return Err(failure("address", "Enter a hostname or IP address and a valid port."));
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
            failure("address", "No usable address. Check the host and network connection.")
        })?;
    let observer = if tailnet {
        Observer::tailnet(address).await
    } else {
        let material =
            credential.ok_or_else(|| failure("credential", "Device identity is unavailable."))?;
        let pin = fingerprint.map(|value| parse_pin(&value)).transpose()?;
        Observer::lan(
            address,
            DeviceCredential {
                certificate: material.certificate,
                private_key: material.private_key,
            },
            pin,
        )
        .await
    }
    .map_err(Failure::from)?;
    let (cancelled, _) = watch::channel(false);
    Ok(RemoteSession {
        layout_available: observer.layout_available(),
        observer: Mutex::new(observer),
        previous_frame: Mutex::new(None),
        pixels: Mutex::new(PixelCache::default()),
        previous_windows: Mutex::new(None),
        previews: Mutex::new(std::collections::HashMap::new()),
        cancelled,
    })
}

impl RemoteSession {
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
                title: item.title,
                workspace: item.workspace,
                cwd: item.cwd,
                state: item.ai_state,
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
            for preview in previews {
                if cache.get(&preview.session_id) != Some(&preview.frame) {
                    cache.insert(preview.session_id.clone(), preview.frame.clone());
                    changed.push(PanePreview {
                        session_id: preview.session_id,
                        frame: display_frame(preview.frame, &ControlStatus::default()),
                    });
                }
            }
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
        self.request(async { self.observer.lock().await.resize(columns, rows).await }).await
    }

    pub async fn send_text(&self, text: String, submit: bool) -> Result<(), Failure> {
        if text.len() > 4000 || text.chars().any(char::is_control) {
            return Err(failure(
                "invalid_text",
                "Use one line of at most 4000 UTF-8 bytes. Send Enter with the button.",
            ));
        }
        self.input(InputAction::Text { text, submit }).await
    }

    /// An explicit paste; the host brackets it when the application asked.
    pub async fn send_paste(&self, text: String) -> Result<(), Failure> {
        let allowed = |c: char| !c.is_control() || matches!(c, '\t' | '\n' | '\r');
        if text.is_empty() || text.len() > 4000 || !text.chars().all(allowed) {
            return Err(failure(
                "invalid_text",
                "Paste up to 4000 bytes of plain text without control characters.",
            ));
        }
        self.input(InputAction::Paste { text }).await
    }

    pub async fn send_key(&self, name: String, modifiers: u8) -> Result<(), Failure> {
        let token = token_from_key_name(&name).ok_or_else(|| failure("key", "Unsupported key."))?;
        let modifiers = Modifiers::from_bits(modifiers)
            .ok_or_else(|| failure("key", "Unsupported key modifiers."))?;
        let key = KeyInput {
            token,
            base: None,
            text: None,
            modifiers,
            location: KeyLocation::Standard,
            state: KeyState::Pressed,
        };
        self.input(InputAction::Key { key }).await
    }

    #[flutter_rust_bridge::frb(ignore)]
    async fn input(&self, action: InputAction) -> Result<(), Failure> {
        match self.request(async { self.observer.lock().await.input(action).await }).await {
            Ok(InputOutcome::Written | InputOutcome::NoBytes) => Ok(()),
            Ok(InputOutcome::Uncertain) => Err(failure(
                "input_uncertain",
                "Delivery is uncertain. Check the session before sending again.",
            )),
            Err(error) if matches!(error.code.as_str(), "connection" | "timeout" | "closed") => {
                Err(failure(
                    "input_uncertain",
                    "Delivery is unconfirmed. Reconnect and check the session before sending again.",
                ))
            }
            Err(error) => Err(error),
        }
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
                    Err(error) if error.code == "stale_scene" => {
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
                    .map_err(|_| failure("image", "A terminal image placement is invalid."))?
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
            .map_err(|_| failure("image", "Image exceeds this device's limits."))?;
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
        let result = tokio::select! {
            biased;
            _ = cancellation.changed() => Err(ClientError::Closed),
            result = operation => result,
        };
        if *cancellation.borrow() {
            self.observer.lock().await.disconnect();
            return Err(Failure::from(ClientError::Closed));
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

fn failure(code: &str, message: &str) -> Failure {
    Failure { code: code.into(), message: message.into(), fingerprint: None }
}

fn parse_pin(value: &str) -> Result<[u8; 32], Failure> {
    if value.len() != 64 || !value.is_ascii() {
        return Err(failure("pin", "Saved host fingerprint is invalid."));
    }
    let mut bytes = [0u8; 32];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        let hex =
            std::str::from_utf8(pair).map_err(|_| failure("pin", "Invalid host fingerprint."))?;
        bytes[index] =
            u8::from_str_radix(hex, 16).map_err(|_| failure("pin", "Invalid host fingerprint."))?;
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
    ControlState {
        holder: control.holder.clone(),
        yours: control.yours(),
        can_claim: control.can_claim,
        pending: control.pending(),
        shared: control.shared,
        refusal: control.refusal.map(|reason| {
            match reason {
                Refusal::DesktopUpdateRequired => "Update desktop Scribe before taking control.",
                Refusal::ApprovalRequired => "This host requires desktop approval.",
                Refusal::ApprovalDenied => "The desktop denied the request, or it lapsed.",
                Refusal::ControlLost => "Control ended. Take control again to type.",
                _ => "Session control is unavailable.",
            }
            .into()
        }),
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
        for _ in 0..run.count {
            result.text.push(run.cell.text.clone());
            result.foreground.push(fg);
            result.background.push(bg);
            result.styles.push(run.cell.style.0);
            result.underlines.push(run.cell.underline as u8);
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

fn indexed_color(index: u16) -> u32 {
    const ANSI: [u32; 16] = [
        0xff000000, 0xffaa0000, 0xff00aa00, 0xffaa5500, 0xff0000aa, 0xffaa00aa, 0xff00aaaa,
        0xffaaaaaa, 0xff555555, 0xffff5555, 0xff55ff55, 0xffffff55, 0xff5555ff, 0xffff55ff,
        0xff55ffff, 0xffffffff,
    ];
    if let Some(color) = ANSI.get(usize::from(index)) {
        return *color;
    }
    if index >= 232 {
        let gray = 8 + 10 * u32::from(index.min(255) - 232);
        return 0xff000000 | gray << 16 | gray << 8 | gray;
    }
    let level = |value: u16| if value == 0 { 0 } else { 55 + 40 * u32::from(value) };
    let value = index - 16;
    0xff000000 | level(value / 36) << 16 | level((value / 6) % 6) << 8 | level(value % 6)
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}
