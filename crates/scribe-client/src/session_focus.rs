//! Which session the window types into, and the IPC reader's pending say in it.
//!
//! Two facts used to share one `Option<SessionId>` behind a mutex: the session
//! in the focused pane, which only the GPUI thread can know because only it
//! sees pane focus, and "the reader attached this session and it needs a
//! pane". Four call sites on two threads wrote that one pointer, so the rule
//! "the reader never moves focus-derived state" was a convention.
//!
//! [`SessionFocus`] stores them apart, with one writer each. The view owns
//! the focused session ([`SessionFocus::set_focused`],
//! [`SessionFocus::settle`]). The reader can only ask: it posts an
//! [`AttachIntent`] for a session that should take the keyboard
//! ([`SessionFocus::post`]), and files a session nobody in this window asked
//! for as an arrival ([`SessionFocus::arrived`]), which needs a pane and
//! claims no focus. The view's reconcile pass is the one place either becomes
//! layout or focus.
//!
//! Until that pass runs, [`SessionFocus::current`] answers with the pending
//! intent. That is deliberate, and it is what the single pointer did: the
//! reader handles several messages per frame and must see its own earlier
//! decision (`SessionCreated` then `SessionExited` for the same session has to
//! refocus, not preserve), and a key pressed in that gap belongs to the tab the
//! reader just attached rather than to the session that exited. An arrival
//! never answers: the reader cannot know whether it lands in the region the
//! user is typing in.

use std::sync::{Arc, Mutex};

use scribe_common::ids::SessionId;

/// What the IPC reader wants the window's focused session to become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachIntent {
    /// The reader attached this session and wants it shown and typed into.
    Show(SessionId),
    /// The focused session exited and its region has no tab to refocus.
    Clear,
}

#[derive(Debug, Default)]
struct State {
    /// The session in the focused pane, as the view last settled it.
    focused: Option<SessionId>,
    /// The reader's newest decision the view has not settled yet.
    pending: Option<AttachIntent>,
    /// Attached sessions this window did not ask for, not yet given a pane.
    arrivals: Vec<SessionId>,
}

impl State {
    fn current(&self) -> Option<SessionId> {
        match self.pending {
            Some(AttachIntent::Show(session_id)) => Some(session_id),
            Some(AttachIntent::Clear) => None,
            None => self.focused,
        }
    }
}

/// The window's focused session, shared by the view and the IPC reader.
#[derive(Debug, Clone, Default)]
pub struct SessionFocus(Arc<Mutex<State>>);

impl SessionFocus {
    /// The session keystrokes reach and the chrome describes right now: the
    /// reader's pending intent when there is one, the view's focus otherwise.
    /// `None` when nothing is attached, and for a poisoned store.
    pub fn current(&self) -> Option<SessionId> {
        self.0.lock().ok()?.current()
    }

    /// View only: the focused pane now holds `session`.
    ///
    /// A focus move the user made is newer than anything the reader posted
    /// before it, so a pending intent is dropped.
    pub fn set_focused(&self, session: Option<SessionId>) {
        if let Ok(mut state) = self.0.lock() {
            state.focused = session;
            state.pending = None;
        }
    }

    /// Reader only: ask the view to take up `intent`.
    pub fn post(&self, intent: AttachIntent) {
        if let Ok(mut state) = self.0.lock() {
            state.pending = Some(intent);
        }
    }

    /// Reader only: `session` is attached and streaming, but this window did
    /// not ask for it, so it needs a pane and must not take the keyboard from
    /// wherever the user is.
    pub fn arrived(&self, session: SessionId) {
        if let Ok(mut state) = self.0.lock() {
            state.arrivals.push(session);
        }
    }

    /// View only: the arrivals filed since the last pass, oldest first.
    pub fn take_arrivals(&self) -> Vec<SessionId> {
        self.0.lock().map(|mut state| std::mem::take(&mut state.arrivals)).unwrap_or_default()
    }

    /// View only: fold the reader's pending intent into the focus.
    ///
    /// `decide` is handed [`Self::current`] and returns the session that holds
    /// focus from here on. It runs under the store's lock, so an intent the
    /// reader posts while the view is deciding is kept for the next pass
    /// instead of being overwritten by this one's answer.
    pub fn settle(
        &self,
        decide: impl FnOnce(Option<SessionId>) -> Option<SessionId>,
    ) -> Option<SessionId> {
        let Ok(mut state) = self.0.lock() else { return decide(None) };
        let settled = decide(state.current());
        state.focused = settled;
        state.pending = None;
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_intent_answers_until_the_view_settles_it() {
        let focus = SessionFocus::default();
        let (typed_into, created) = (SessionId::new(), SessionId::new());
        focus.set_focused(Some(typed_into));
        assert_eq!(focus.current(), Some(typed_into));

        focus.post(AttachIntent::Show(created));
        assert_eq!(focus.current(), Some(created), "the reader sees its own attach");
        focus.post(AttachIntent::Clear);
        assert_eq!(focus.current(), None, "a later decision replaces an earlier one");

        let seen = focus.settle(|current| {
            assert_eq!(current, None);
            Some(typed_into)
        });
        assert_eq!(seen, Some(typed_into));
        assert_eq!(focus.current(), Some(typed_into));
    }

    #[test]
    fn a_focus_move_supersedes_an_unsettled_intent() {
        let focus = SessionFocus::default();
        let (created, clicked) = (SessionId::new(), SessionId::new());
        focus.post(AttachIntent::Show(created));
        focus.set_focused(Some(clicked));
        assert_eq!(focus.current(), Some(clicked));
        // Nothing is left over to re-apply on the next pass.
        assert_eq!(focus.settle(|current| current), Some(clicked));
    }

    #[test]
    fn an_arrival_claims_no_focus_and_is_handed_over_once() {
        let focus = SessionFocus::default();
        let (typed_into, arrived) = (SessionId::new(), SessionId::new());
        focus.set_focused(Some(typed_into));
        focus.arrived(arrived);
        assert_eq!(focus.current(), Some(typed_into), "an arrival took the keyboard");
        assert_eq!(focus.settle(|current| current), Some(typed_into));
        assert_eq!(focus.take_arrivals(), vec![arrived]);
        assert!(focus.take_arrivals().is_empty());
    }

    #[test]
    fn settling_without_an_intent_keeps_the_views_focus() {
        let focus = SessionFocus::default();
        let session = SessionId::new();
        focus.set_focused(Some(session));
        assert_eq!(focus.settle(|current| current), Some(session));
        assert_eq!(focus.settle(|_| None), None);
        assert_eq!(focus.current(), None);
    }
}
