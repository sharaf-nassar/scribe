//! The one transaction that writes desktop input to a session's PTY.
//!
//! A key, a paste or a focus report from a desktop window reaches the PTY
//! through [`write`], whether its frame was dispatched directly or waited in
//! a connection's input lane. The protocol lives here so that no writer can
//! differ on it:
//!
//! 1. **Barrier, then writer.** The session's input barrier is taken first
//!    and held to the last byte, so a control change or another participant's
//!    input cannot cut a paste. The PTY writer is taken second.
//! 2. **Encode under both.** A paste is bracketed when the program asked for
//!    it, with its control characters blanked so that it cannot close its own
//!    brackets, and a focus report is dropped when the program did not.
//! 3. **Ask again before the first byte.** The caller's entitlement is asked
//!    once, and on every attempt to start the write so are the caller's
//!    permit and the session's input authority at the generation the input
//!    was admitted under. Input that waited through a control change is
//!    dropped whole.
//!    A key or paste marks its sender as driving when the PTY accepts the first
//!    byte. Clipboard routing takes the same lock, so an immediate copy goes to
//!    the sender and a write still waiting changes nothing. A focus report is
//!    not typing and marks nobody, and neither is the pointer passing over a
//!    window whose program tracks all motion ([`is_pointer_motion`]).
//! 4. **Commit.** Once a byte is out, the rest is written by a task of its
//!    own, so the caller going away cannot leave half a paste behind. The
//!    writer is released between chunks so terminal replies keep flowing.
//! 5. **Session exit cancels.** Waiting or writing, the transaction ends
//!    when the session's exit gate is cancelled.
//!
//! # Writers that are not here
//!
//! Mobile input (`mobile_control`) and the agent API's `WriteInput` take the
//! same two locks in the same order and then follow protocols of their own.
//! Only that first step is common, and putting them on [`write`] would
//! change what they report:
//!
//! * **Authority.** A phone holding the lease writes exactly when desktop
//!   input is refused, so the authority check in step 3 would refuse every
//!   leased input.
//! * **Admission.** Admitting a mobile input consumes its sequence number.
//!   That has to happen once, under both locks, after the bytes are known to
//!   be valid, and its refusals are typed. The permit here is asked again on
//!   every attempt to start the write and answers yes or no.
//! * **Deadline.** A mobile write that has not finished in two seconds is
//!   abandoned, both locks are released and the phone is told the outcome
//!   is uncertain. Step 4 does the opposite: a started write is finished by
//!   its own task with the barrier held. A phone typing at a program that
//!   is not reading would then hold the barrier until the program read, and
//!   its next input would be refused as busy where today it is admitted.
//! * **Agent API.** `WriteInput` takes its activity lease between the
//!   authority check and the write, and reports a refusal and a failed
//!   write as two different errors. Step 5 ends a cancelled transaction
//!   without an error, which it would have to report as written.

use super::{Arc, Cow, FOCUS_GAINED, FOCUS_LOST, MAX_KEY_INPUT_BYTES, Mutex, WriteHalf};
use crate::session_exit::SessionExitGate;
use scribe_common::paste::bracketed_paste_text;
use std::future::Future;
use std::io;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncWrite as _, AsyncWriteExt as _};

/// What one input transaction needs of its session, cloned out of the
/// registry when the input is admitted.
pub(super) struct LegacyInputHandles {
    pub(super) exit: Arc<SessionExitGate>,
    /// The input authority's generation when the input was admitted.
    pub(super) generation: u64,
    pub(super) writer: Arc<Mutex<WriteHalf<scribe_pty::async_fd::AsyncPtyFd>>>,
    pub(super) authority: crate::session_control::SharedAuthority,
    pub(super) handoff: Arc<Mutex<()>>,
    pub(super) term:
        Arc<Mutex<alacritty_terminal::Term<scribe_pty::event_listener::ScribeEventListener>>>,
    /// The PTY master, for asking the terminal its modes. Nothing is written
    /// through it.
    pub(super) tty: Arc<std::os::fd::OwnedFd>,
    /// The session's sink set, which records whether the sender is still
    /// attached when the input's turn comes, and that it typed.
    pub(super) sinks: super::ClientWriter,
    /// The connection the input came from.
    pub(super) sender: super::SharedWriter,
}

/// One desktop input, as its frame carried it.
pub(super) enum LegacyInputData<'a> {
    Key(&'a [u8]),
    Paste(&'a str),
    /// A focus report: `true` when the session gained focus.
    Focus(bool),
}

/// Whether the session's program asked for focus reports (DECSET 1004).
pub(super) async fn focus_reporting(handles: &LegacyInputHandles) -> bool {
    handles.term.lock().await.mode().contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT)
}

/// Whether the session's program asked for every motion of the pointer
/// (DECSET 1003), the only mode that reports it with no button down.
async fn tracks_all_motion(handles: &LegacyInputHandles) -> bool {
    handles.term.lock().await.mode().contains(alacritty_terminal::term::TermMode::MOUSE_MOTION)
}

/// The bytes `data` becomes for the program as it is now. Empty means there
/// is nothing to write.
async fn encode<'a>(handles: &LegacyInputHandles, data: LegacyInputData<'a>) -> Cow<'a, [u8]> {
    match data {
        LegacyInputData::Key(bytes) => Cow::Borrowed(bytes),
        LegacyInputData::Paste(text) => {
            let bracketed = handles
                .term
                .lock()
                .await
                .mode()
                .contains(alacritty_terminal::term::TermMode::BRACKETED_PASTE);
            if bracketed {
                let mut bytes = Vec::with_capacity(text.len() + 12);
                bytes.extend_from_slice(b"\x1b[200~");
                bytes.extend_from_slice(bracketed_paste_text(text).as_bytes());
                bytes.extend_from_slice(b"\x1b[201~");
                Cow::Owned(bytes)
            } else {
                Cow::Borrowed(text.as_bytes())
            }
        }
        LegacyInputData::Focus(_) if !focus_reporting(handles).await => Cow::Borrowed(&[]),
        LegacyInputData::Focus(gained) => {
            Cow::Borrowed(if gained { FOCUS_GAINED } else { FOCUS_LOST })
        }
    }
}

/// Whether `input` is nothing but reports of the pointer moving with no button
/// down: one or more of SGR `ESC [ < Cb ; Cx ; Cy M` or legacy `ESC [ M` with
/// three bytes. Such a button code has the motion bit (32), no wheel or extra
/// button bit (64, 128), and 3 for "no button"; the modifier bits say nothing.
///
/// Anything else beside them, a press, a release, a drag or a turn of the
/// wheel included, is someone using the window.
fn is_pointer_motion(input: &[u8]) -> bool {
    let mut rest = input;
    while let Some((code, after)) = mouse_report(rest) {
        if code & !0b1_1100 != 0b10_0011 {
            return false;
        }
        rest = after;
    }
    !input.is_empty() && rest.is_empty()
}

/// Split a leading mouse press-or-motion report off `input`, as its button code
/// and what follows it. A legacy coordinate counts from 1 on top of 32, so a
/// smaller byte is no coordinate and the input no report.
fn mouse_report(input: &[u8]) -> Option<(u32, &[u8])> {
    let body = input.strip_prefix(b"\x1b[")?;
    if let [b'M', code, 33..=u8::MAX, 33..=u8::MAX, after @ ..] = body {
        return Some((u32::from(code.checked_sub(32)?), after));
    }
    let body = body.strip_prefix(b"<")?;
    let end = body.iter().position(|byte| *byte == b'M')?;
    let (fields, after) = (body.get(..end)?, body.get(end + 1..)?);
    let mut fields = std::str::from_utf8(fields).ok()?.split(';').map(str::parse::<u32>);
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some(Ok(code)), Some(Ok(_)), Some(Ok(_)), None) => Some((code, after)),
        _ => None,
    }
}

/// Write `data` to the session's PTY as one transaction, or write nothing.
///
/// `entitled` is asked once, with the barrier and the writer held. `permit`
/// is asked on every attempt to start the write, and what it returns is held
/// across that attempt, so a caller that returns a lock guard keeps the state
/// it checked from changing before the bytes go out. `None` from it, like a
/// refusal from `entitled` or from the session's input authority, ends the
/// transaction with nothing written.
///
/// # Errors
///
/// Returns the PTY's error when it refuses bytes. Anything written before it
/// stays written and nothing is retried.
pub(super) async fn write<P>(
    handles: &LegacyInputHandles,
    data: LegacyInputData<'_>,
    entitled: impl Future<Output = bool>,
    permit: impl FnMut(&mut Context<'_>) -> Poll<Option<P>>,
) -> io::Result<()> {
    let mut exit = handles.exit.subscribe();
    tokio::select! {
        biased;
        () = exit.cancelled() => Ok(()),
        result = transact(handles, data, entitled, permit) => result,
    }
}

/// [`write`] for a frame its dispatcher authorized a moment ago: only the
/// session's own input authority is asked again.
pub(super) async fn write_dispatched(
    handles: &LegacyInputHandles,
    data: LegacyInputData<'_>,
) -> io::Result<()> {
    write(handles, data, std::future::ready(true), |_| Poll::Ready(Some(()))).await
}

async fn transact<P>(
    handles: &LegacyInputHandles,
    data: LegacyInputData<'_>,
    entitled: impl Future<Output = bool>,
    mut permit: impl FnMut(&mut Context<'_>) -> Poll<Option<P>>,
) -> io::Result<()> {
    let focus = matches!(data, LegacyInputData::Focus(_));
    let key = matches!(data, LegacyInputData::Key(_));
    let handoff = Arc::clone(&handles.handoff).lock_owned().await;
    let mut writer = Arc::clone(&handles.writer).lock_owned().await;
    let bytes = encode(handles, data).await;
    let Some(first) = bytes.chunks(MAX_KEY_INPUT_BYTES).next() else { return Ok(()) };
    if !entitled.await {
        return Ok(());
    }
    // The same bytes sent to a program that asked for no motion are nobody's
    // pointer. The mode is read where a paste's is, and only for a key frame
    // that has the shape, so ordinary typing never waits for the `Term`.
    let moving = key && is_pointer_motion(&bytes) && tracks_all_motion(handles).await;
    let typing = !focus && !moving;
    // Ask again even after EAGAIN. The permit is held only for the
    // nonblocking poll, never while waiting for the PTY to become writable.
    let started = std::future::poll_fn(|cx| -> Poll<io::Result<Option<usize>>> {
        let Some(_held) = ready!(permit(cx)) else { return Poll::Ready(Ok(None)) };
        if !crate::session_control::permits_legacy_at(&handles.authority, handles.generation) {
            return Poll::Ready(Ok(None));
        }
        let sinks = typing.then(|| super::lock_sinks(&handles.sinks));
        let written = ready!(std::pin::Pin::new(&mut *writer).poll_write(cx, first))?;
        if written > 0
            && let Some(mut sinks) = sinks
        {
            sinks.note_typed(&handles.sender);
        }
        Poll::Ready(Ok(Some(written)))
    })
    .await?;
    let Some(written) = started else { return Ok(()) };
    if written == 0 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    if written == bytes.len() {
        return Ok(());
    }

    // Only a committed suffix may outlive the caller. Keep the barrier to the
    // closing marker, yielding the writer between chunks for terminal
    // replies. Session teardown cancels even a wedged suffix.
    let bytes = bytes.into_owned();
    let pty = Arc::clone(&handles.writer);
    let mut exit = handles.exit.subscribe();
    tokio::spawn(async move {
        let _handoff = handoff;
        tokio::select! {
            biased;
            () = exit.cancelled() => Ok(()),
            result = async {
                let mut chunks = bytes.chunks(MAX_KEY_INPUT_BYTES);
                if let Some(chunk) = chunks.next() {
                    writer.write_all(chunk.get(written..).unwrap_or_default()).await?;
                }
                drop(writer);
                for chunk in chunks {
                    pty.lock().await.write_all(chunk).await?;
                }
                Ok(())
            } => result,
        }
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::is_pointer_motion;

    // @lat: [[server#Sessions#Clipboard Gating#Who a request goes to]]
    #[test]
    fn only_motion_with_no_button_down_is_not_typing() {
        let motions: [&[u8]; 5] = [
            b"\x1b[<35;10;4M",
            // Shift, Alt and Ctrl held.
            b"\x1b[<63;10;4M",
            b"\x1b[<35;10;4M\x1b[<35;11;4M",
            b"\x1b[MC+%",
            // Coordinates that look like the start of something else.
            b"\x1b[MC[<\x1b[<35;1;1M",
        ];
        for motion in motions {
            assert!(is_pointer_motion(motion), "{motion:?} marked the typist");
        }
        let used: [&[u8]; 18] = [
            b"",
            b"x",
            b"\x1b[A",
            // Press, release, drag, wheel, an extra button held.
            b"\x1b[<0;10;4M",
            b"\x1b[<0;10;4m",
            b"\x1b[<32;10;4M",
            b"\x1b[<64;10;4M",
            b"\x1b[<163;10;4M",
            b"\x1b[M +%",
            b"\x1b[M#+%",
            b"\x1b[M@+%",
            // Motion and a key, either way round.
            b"\x1b[<35;10;4Mx",
            b"x\x1b[<35;10;4M",
            b"\x1b[<35;10;4M\x1b[<0;10;4M",
            // Not a report.
            b"\x1b[<35;10M",
            b"\x1b[MCa\r",
            b"\x1b[MC\ra",
            b"\x1b[MC a",
        ];
        for input in used {
            assert!(!is_pointer_motion(input), "{input:?} did not mark the typist");
        }
    }
}
