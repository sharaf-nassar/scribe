//! Session observer connection shared by mobile platforms.
//!
//! Requests are serialized; failures invalidate the stream instead of replaying
//! uncertain operations. Transport setup never starts or upgrades a host server.

#[cfg(test)]
mod tests;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use rcgen::{CertificateParams, KeyPair, PKCS_ED25519};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};

use crate::{
    bootstrap::{Offer, PREAMBLE_LIMIT, Preamble, SESSION_VERSION},
    frame::{Frame, FrameError},
    framing::{self, REQUEST_LIMIT, RESPONSE_LIMIT, WireError},
    session::{ControlStatus, InputAction, InputOutcome, Refusal, Request, Response, SessionEntry},
    tls::{DeviceId, DevicePins, LanTls, LanTlsError},
};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Longer than the two minutes a computer holds its approval prompt, so an
/// unanswered prompt ends with the computer's refusal and not this timeout.
const APPROVAL_WAIT: Duration = Duration::from_secs(135);
/// What a device is called when it has no name of its own to give.
const UNNAMED: &str = "Scribe mobile";
/// The most characters of its name a device sends.
const NAME_LIMIT: usize = 64;

/// The name a device announces itself by: a label the computer shows, never
/// what it trusts.
fn announced(name: &str) -> String {
    let name: String = name.trim().chars().take(NAME_LIMIT).collect();
    if name.is_empty() { UNNAMED.into() } else { name }
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error(transparent)]
    Wire(#[from] WireError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Tls(#[from] LanTlsError),
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("connection timed out")]
    Timeout,
    #[error("{}", refusal_words(.0))]
    Authentication(String),
    #[error("server does not support this session profile")]
    Incompatible,
    #[error("server sent an unexpected response")]
    Protocol,
    #[error("the session connection is closed")]
    Closed,
    #[error("session operation refused: {0:?}")]
    Refused(Refusal),
    /// The computer ended this connection itself and said why. Unlike
    /// [`ClientError::Refused`], which answers one request on a link that
    /// stays up, the link is gone when this is reported.
    #[error("the computer ended the connection: {0:?}")]
    Shutdown(Refusal),
    #[error("verify this host's fingerprint before connecting: {0}")]
    UnverifiedHost(String),
    #[error("the saved host's identity changed; explicit re-pairing is required")]
    HostChanged,
    #[error("device certificate generation failed: {0}")]
    Identity(#[from] rcgen::Error),
}

/// Platform storage must encrypt the private bytes before persisting them.
/// Intentionally has no Debug or serde implementation.
pub struct DeviceCredential {
    pub certificate: Vec<u8>,
    pub private_key: Vec<u8>,
}

pub fn generate_credential() -> Result<DeviceCredential, ClientError> {
    let key = KeyPair::generate_for(&PKCS_ED25519)?;
    let certificate = CertificateParams::new(vec!["scribe".into()])?.self_signed(&key)?;
    Ok(DeviceCredential {
        certificate: certificate.der().to_vec(),
        private_key: key.serialize_der(),
    })
}

struct HostPin(Option<DeviceId>);
impl DevicePins for HostPin {
    fn is_pinned(&self, id: &DeviceId) -> bool {
        self.0.as_ref() == Some(id)
    }
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}
type Link = Box<dyn Stream>;

#[derive(Deserialize, Serialize)]
#[serde(tag = "type")]
enum BootstrapReply {
    LanApprovalPending,
    LanApprovalResult { approved: bool, refusal: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRequest {
    pub revision: u64,
    pub image_id: u64,
    pub generation: u64,
    pub offset: u64,
    pub length: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PixelChunk {
    pub data: Vec<u8>,
    pub final_chunk: bool,
}

/// The requests beyond the first profile that a host's welcome said it
/// answers. One it did not announce must never be sent.
#[derive(Debug, Clone, Copy, Default)]
struct Announced {
    layout: bool,
    project: bool,
}

pub struct Observer {
    stream: Option<Link>,
    shutdown: Option<Refusal>,
    next_request: u64,
    attachment: Option<String>,
    control: ControlStatus,
    control_available: bool,
    announced: Announced,
    next_input: u64,
}

impl Observer {
    /// Observe and verify the server key before sending a session preamble.
    /// An unknown host returns its fingerprint and closes, requiring explicit
    /// confirmation followed by a new connection with that exact pin.
    /// `device_name` is what the computer calls this device when it asks its
    /// owner to approve it and beside what the device has open.
    pub async fn lan(
        address: SocketAddr,
        credential: DeviceCredential,
        expected_host: Option<DeviceId>,
        device_name: &str,
    ) -> Result<Self, ClientError> {
        let tls = LanTls::new(
            vec![CertificateDer::from(credential.certificate)],
            PrivatePkcs8KeyDer::from(credential.private_key).into(),
            Arc::new(HostPin(expected_host)),
        );
        let tcp = connect(address).await?;
        let (mut stream, peer) = tokio::time::timeout(IO_TIMEOUT, tls.connect(tcp))
            .await
            .map_err(|_| ClientError::Timeout)??;
        match expected_host {
            None => return Err(ClientError::UnverifiedHost(hex_id(&peer.device_id))),
            Some(pin) if pin != peer.device_id => return Err(ClientError::HostChanged),
            Some(_) => {}
        }
        let hello = Preamble::LanHello {
            device_name: announced(device_name),
            remote_protocol_version: 0,
            session_profile: Some(Offer::v1()),
        };
        framing::write(&mut stream, &hello, PREAMBLE_LIMIT).await?;
        tokio::time::timeout(APPROVAL_WAIT, approve(&mut stream))
            .await
            .map_err(|_| ClientError::Timeout)??;
        Self::welcome(Box::new(stream)).await
    }

    /// Observe a host at the other end of `stream`, which has already let
    /// this device in. The phone app's demo computer is one: it lives in the
    /// app's own process and answers over a pipe, with nothing to verify.
    pub async fn over<S>(stream: S) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        Self::welcome(Box::new(stream)).await
    }

    async fn welcome(mut stream: Link) -> Result<Self, ClientError> {
        let reply = tokio::time::timeout(IO_TIMEOUT, framing::read(&mut stream, PREAMBLE_LIMIT))
            .await
            .map_err(|_| ClientError::Timeout)??;
        if let Response::Shutdown { reason } = reply {
            return Err(ClientError::Shutdown(reason));
        }
        let Response::Welcome {
            version: SESSION_VERSION, control_available, layout, project, ..
        } = reply
        else {
            return Err(ClientError::Incompatible);
        };
        Ok(Self {
            stream: Some(stream),
            shutdown: None,
            next_request: 1,
            attachment: None,
            control: ControlStatus::default(),
            control_available,
            announced: Announced { layout, project },
            next_input: 0,
        })
    }

    pub fn disconnect(&mut self) {
        self.stream = None;
        self.attachment = None;
        self.control = ControlStatus::default();
    }

    // A queued request on this observer must not turn a revocation into a
    // retryable closed socket, even if it fails a local precondition first.
    fn check_shutdown(&self) -> Result<(), ClientError> {
        self.shutdown.map_or(Ok(()), |reason| Err(ClientError::Shutdown(reason)))
    }

    #[must_use]
    pub fn control(&self) -> &ControlStatus {
        &self.control
    }

    pub async fn claim(&mut self) -> Result<ControlStatus, ClientError> {
        self.check_shutdown()?;
        if !self.control_available || !self.control.can_claim {
            return Err(ClientError::Refused(self.control.refusal.unwrap_or(Refusal::NotReady)));
        }
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        let response = self
            .exchange(Request::Claim { request_id: self.next_request, attachment_id }, None)
            .await?;
        self.control_reply(response)
    }

    /// Release held control, or withdraw a pending request (epoch zero).
    pub async fn release(&mut self) -> Result<ControlStatus, ClientError> {
        self.check_shutdown()?;
        let epoch = if self.control.pending() {
            0
        } else {
            self.control
                .epoch
                .filter(|_| self.control.yours())
                .ok_or(ClientError::Refused(Refusal::ControlLost))?
        };
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        let response = self
            .exchange(
                Request::Release { request_id: self.next_request, attachment_id, epoch },
                None,
            )
            .await?;
        self.control_reply(response)
    }

    fn control_reply(&mut self, response: Response) -> Result<ControlStatus, ClientError> {
        let Response::Control { control, .. } = response else { return self.protocol_error() };
        self.receive_control(control)?;
        Ok(self.control.clone())
    }

    fn receive_control(&mut self, control: ControlStatus) -> Result<(), ClientError> {
        if control.yours() != control.epoch.is_some()
            || control.epoch == Some(0)
            || (control.yours() && control.holder.is_none())
            || (control.can_claim
                && control.refusal.is_some_and(|reason| reason != Refusal::ApprovalDenied))
            || (control.pending() && control.can_claim)
            || (control.shared && (control.can_claim || control.epoch.is_some()))
        {
            return self.protocol_error();
        }
        self.control = control;
        Ok(())
    }

    /// Update `input_uncertain` as the request progresses, even if the caller cancels it.
    pub async fn input(
        &mut self,
        action: InputAction,
        input_uncertain: &mut bool,
    ) -> Result<InputOutcome, ClientError> {
        *input_uncertain = false;
        self.check_shutdown()?;
        // A shared session grants no lease; its input names epoch zero.
        let epoch = if self.control.shared {
            0
        } else {
            self.control
                .epoch
                .filter(|_| self.control.yours())
                .ok_or(ClientError::Refused(Refusal::ControlLost))?
        };
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        self.next_input = self.next_input.checked_add(1).ok_or(ClientError::Protocol)?;
        let sequence = self.next_input;
        let response = self
            .exchange(
                Request::Input {
                    request_id: self.next_request,
                    attachment_id,
                    epoch,
                    sequence,
                    action,
                },
                Some(input_uncertain),
            )
            .await;
        if matches!(response, Err(ClientError::Refused(_))) {
            *input_uncertain = false;
        }
        match response? {
            Response::Input { sequence: actual, outcome, .. } if actual == sequence => {
                *input_uncertain = outcome == InputOutcome::Uncertain;
                if *input_uncertain {
                    self.control = ControlStatus::default();
                }
                Ok(outcome)
            }
            _ => self.protocol_error(),
        }
    }

    pub async fn sessions(&mut self) -> Result<Vec<SessionEntry>, ClientError> {
        let response = self.exchange(Request::List { request_id: self.next_request }, None).await?;
        match response {
            Response::Sessions { sessions, .. } if sessions.len() <= 256 => Ok(sessions),
            _ => self.protocol_error(),
        }
    }

    /// Whether this host describes its windows; older hosts only list sessions.
    #[must_use]
    pub const fn layout_available(&self) -> bool {
        self.announced.layout
    }

    /// The host's windows, each validated before it is returned.
    pub async fn layout(&mut self) -> Result<Vec<crate::layout::Window>, ClientError> {
        let response =
            self.exchange(Request::Layout { request_id: self.next_request }, None).await?;
        match response {
            Response::Layout { windows, .. }
                if windows.len() <= crate::layout::MAX_WINDOWS
                    && windows.iter().all(crate::layout::Window::valid) =>
            {
                Ok(windows)
            }
            _ => self.protocol_error(),
        }
    }

    /// The current screens of `session_ids`, for sessions still running.
    pub async fn previews(
        &mut self,
        session_ids: Vec<String>,
    ) -> Result<Vec<crate::session::Preview>, ClientError> {
        let asked = session_ids.len();
        let response = self
            .exchange(Request::Previews { request_id: self.next_request, session_ids }, None)
            .await?;
        match response {
            Response::Previews { previews, .. }
                if previews.len() <= asked
                    && previews.iter().all(|preview| preview.frame.validate().is_ok()) =>
            {
                Ok(previews)
            }
            _ => self.protocol_error(),
        }
    }

    /// Whether this host says what a workspace's project shows; older hosts
    /// must never be asked.
    #[must_use]
    pub const fn project_available(&self) -> bool {
        self.announced.project
    }

    /// The CI runs and issue-board state of one workspace's project, with
    /// the content left out when it is still the revision `known`.
    pub async fn project(
        &mut self,
        workspace_id: String,
        known: Option<u64>,
    ) -> Result<crate::project::ProjectAnswer, ClientError> {
        let request = Request::Project { request_id: self.next_request, workspace_id, known };
        match self.exchange(request, None).await? {
            // Content may be left out only when it is what the request named.
            Response::Project { revision, now_epoch_secs, project, .. }
                if project
                    .as_ref()
                    .map_or(known == Some(revision), crate::project::Project::valid) =>
            {
                Ok(crate::project::ProjectAnswer { revision, now_epoch_secs, project })
            }
            _ => self.protocol_error(),
        }
    }

    /// The issues of that project's board, left out when they are still the
    /// revision `known`. Asking has the host read the board again when its
    /// copy has aged.
    pub async fn board(
        &mut self,
        workspace_id: String,
        known: Option<u64>,
    ) -> Result<crate::project::BoardAnswer, ClientError> {
        let request = Request::Board { request_id: self.next_request, workspace_id, known };
        match self.exchange(request, None).await? {
            // Lanes may be left out when they are what the request named, or
            // when there is no board, which is revision zero.
            Response::Board { revision, lanes, .. }
                if lanes
                    .as_ref()
                    .map_or(revision == 0 || known == Some(revision), |lanes| lanes.valid()) =>
            {
                Ok(crate::project::BoardAnswer { revision, lanes: lanes.map(|lanes| *lanes) })
            }
            _ => self.protocol_error(),
        }
    }

    pub async fn attach(&mut self, session_id: String) -> Result<(), ClientError> {
        let response = self
            .exchange(
                Request::Attach { request_id: self.next_request, session_id: session_id.clone() },
                None,
            )
            .await?;
        match response {
            Response::Attached { session_id: actual, attachment_id, .. }
                if actual == session_id && attachment_id.len() == 36 =>
            {
                self.attachment = Some(attachment_id);
                self.control = ControlStatus::default();
                Ok(())
            }
            _ => self.protocol_error(),
        }
    }

    pub async fn frame(&mut self, history_offset: u32, images: bool) -> Result<Frame, ClientError> {
        self.check_shutdown()?;
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        let response = self
            .exchange(
                Request::Read {
                    request_id: self.next_request,
                    attachment_id: attachment_id.clone(),
                    history_offset,
                    images,
                },
                None,
            )
            .await?;
        match response {
            Response::Frame { attachment_id: actual, frame, control, .. }
                if actual == attachment_id =>
            {
                if let Err(error) = frame.validate() {
                    self.disconnect();
                    return Err(ClientError::Frame(error));
                }
                self.receive_control(control)?;
                Ok(*frame)
            }
            _ => self.protocol_error(),
        }
    }

    /// Resize only the controlled session; the desktop size returns on release.
    pub async fn resize(&mut self, columns: u16, rows: u16) -> Result<(), ClientError> {
        self.check_shutdown()?;
        crate::frame::validate_size(columns, rows).map_err(|_| ClientError::Protocol)?;
        let epoch = self
            .control
            .epoch
            .filter(|_| self.control.yours())
            .ok_or(ClientError::Refused(Refusal::ControlLost))?;
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        let response = self
            .exchange(
                Request::Resize {
                    request_id: self.next_request,
                    attachment_id,
                    epoch,
                    columns,
                    rows,
                },
                None,
            )
            .await?;
        match response {
            Response::Resized { columns: actual_columns, rows: actual_rows, .. }
                if actual_columns == columns && actual_rows == rows =>
            {
                Ok(())
            }
            _ => self.protocol_error(),
        }
    }

    /// Pull one validated slice of canonical pixels for a frame's definition.
    pub async fn pixels(&mut self, pull: PixelRequest) -> Result<PixelChunk, ClientError> {
        self.check_shutdown()?;
        if pull.length == 0 || pull.length > crate::frame::MAX_PIXEL_CHUNK_BYTES {
            return Err(ClientError::Protocol);
        }
        let attachment_id = self.attachment.clone().ok_or(ClientError::Closed)?;
        let response = self
            .exchange(
                Request::Pixels {
                    request_id: self.next_request,
                    attachment_id,
                    revision: pull.revision,
                    image_id: pull.image_id,
                    generation: pull.generation,
                    offset: pull.offset,
                    length: pull.length,
                },
                None,
            )
            .await?;
        match response {
            Response::Pixels {
                revision, image_id, generation, offset, data, final_chunk, ..
            } if revision == pull.revision
                && image_id == pull.image_id
                && generation == pull.generation
                && offset == pull.offset
                && data.len() == usize::try_from(pull.length).unwrap_or(usize::MAX) =>
            {
                Ok(PixelChunk { data: data.as_slice().to_vec(), final_chunk })
            }
            _ => self.protocol_error(),
        }
    }

    pub async fn detach(&mut self) -> Result<(), ClientError> {
        self.check_shutdown()?;
        let Some(attachment_id) = self.attachment.clone() else { return Ok(()) };
        let response = self
            .exchange(Request::Detach { request_id: self.next_request, attachment_id }, None)
            .await?;
        match response {
            Response::Detached { .. } => {
                self.attachment = None;
                self.control = ControlStatus::default();
                Ok(())
            }
            _ => self.protocol_error(),
        }
    }

    fn protocol_error<T>(&mut self) -> Result<T, ClientError> {
        self.disconnect();
        Err(ClientError::Protocol)
    }

    async fn exchange(
        &mut self,
        request: Request,
        input_uncertain: Option<&mut bool>,
    ) -> Result<Response, ClientError> {
        self.check_shutdown()?;
        let id = self.next_request;
        self.next_request = id.checked_add(1).ok_or(ClientError::Protocol)?;
        // Own the stream inside this future. Cancellation drops it instead of
        // leaving a partially sent request or response available for reuse.
        let mut stream = self.stream.take().ok_or(ClientError::Closed)?;
        let control = std::mem::take(&mut self.control);
        let operation = round_trip(&mut stream, &request, input_uncertain);
        let response = match tokio::time::timeout(IO_TIMEOUT, operation).await {
            Ok(Ok(response)) => response,
            result => {
                self.disconnect();
                return Err(match result {
                    Ok(Err(error)) => ClientError::Wire(error),
                    _ => ClientError::Timeout,
                });
            }
        };
        if let Response::Shutdown { reason } = response {
            self.shutdown = Some(reason);
            self.disconnect();
            return Err(ClientError::Shutdown(reason));
        }
        if response.request_id() != Some(id) {
            return self.protocol_error();
        }
        self.stream = Some(stream);
        self.control = control;
        match response {
            Response::Refused { reason, .. } => {
                if matches!(
                    reason,
                    Refusal::ControlLost
                        | Refusal::ApprovalRequired
                        | Refusal::DesktopUpdateRequired
                        | Refusal::NotReady
                ) {
                    self.control = ControlStatus::default();
                }
                Err(ClientError::Refused(reason))
            }
            other => Ok(other),
        }
    }
}

async fn round_trip(
    stream: &mut Link,
    request: &Request,
    mut input_uncertain: Option<&mut bool>,
) -> Result<Response, WireError> {
    if let Some(input_uncertain) = input_uncertain.as_deref_mut() {
        *input_uncertain = true;
    }
    let sent = framing::write(stream, request, REQUEST_LIMIT).await;
    let Err(error) = sent else { return framing::read(stream, RESPONSE_LIMIT).await };
    if !matches!(error, WireError::Io(_)) {
        // Framing can reject an outgoing message before writing to the stream.
        if let Some(input_uncertain) = input_uncertain {
            *input_uncertain = false;
        }
        return Err(error);
    }
    // A computer that ended the link between requests closed it right after
    // saying why: the reason still waits to be read.
    if let Ok(ended @ Response::Shutdown { .. }) = framing::read(stream, RESPONSE_LIMIT).await {
        return Ok(ended);
    }
    Err(error)
}

async fn connect(address: SocketAddr) -> Result<TcpStream, ClientError> {
    let stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(address))
        .await
        .map_err(|_| ClientError::Timeout)??;
    stream.set_nodelay(true)?;
    Ok(stream)
}

async fn approve<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(), ClientError> {
    loop {
        match framing::read::<BootstrapReply, _>(stream, PREAMBLE_LIMIT).await? {
            BootstrapReply::LanApprovalPending => {}
            BootstrapReply::LanApprovalResult { approved: true, refusal: None } => return Ok(()),
            BootstrapReply::LanApprovalResult { refusal, .. } => return Err(auth_error(refusal)),
        }
    }
}

/// What a refusal means to the person holding the phone. The computer sends
/// one word; shown raw it said nothing about what to change, or where.
fn refusal_words(reason: &str) -> &'static str {
    match reason {
        "disabled" => "Remote access is turned off on that computer.",
        "busy" => "That computer has too many connections right now.",
        "declined" => "This device was not approved on that computer.",
        "not_trusted_network" => "That computer is not on a network it trusts.",
        _ => "That computer refused the connection.",
    }
}

fn auth_error(reason: Option<String>) -> ClientError {
    match reason.as_deref() {
        Some("incompatible_version") => ClientError::Incompatible,
        Some("disabled" | "busy" | "declined" | "not_trusted_network") => {
            ClientError::Authentication(reason.unwrap_or_default())
        }
        _ => ClientError::Protocol,
    }
}

/// Whether `address` is one Tailscale gives a device. A name can resolve to a
/// local address as well; a host saved as reached over Tailscale is dialed at
/// this one, which is where its Tailscale listener is.
#[must_use]
pub fn is_tailnet_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => u32::from(address) & 0xffc0_0000 == 0x6440_0000,
        IpAddr::V6(address) => {
            address.segments().iter().take(3).copied().eq([0xfd7a, 0x115c, 0xa1e0])
        }
    }
}

#[must_use]
pub fn hex_id(bytes: &DeviceId) -> String {
    crate::fingerprint::hex(bytes)
}
