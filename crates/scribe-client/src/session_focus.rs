//! Which session the window types into, and the IPC reader's pending say in it.
//!
//! Two facts used to share one `Option<SessionId>` behind a mutex: the session
//! in the focused pane, which only the GPUI thread can know because only it
//! sees pane focus, and "the reader attached this session and wants it shown
//! and typed into". Four call sites on two threads wrote that one pointer, so
//! the rule "the reader never moves focus-derived state" was a convention.
//!
//! [`SessionFocus`] stores them apart, with one writer each. The view owns
//! the focused session ([`SessionFocus::set_focused`],
//! [`SessionFocus::settle`]). The reader can only ask: it posts an
//! [`AttachIntent`] ([`SessionFocus::post`]). The view's reconcile pass is
//! the one place an intent becomes layout or focus.
//!
//! Until that pass runs, [`SessionFocus::current`] answers with the pending
//! intent. That is deliberate, and it is what the single pointer did: the
//! reader handles several messages per frame and must see its own earlier
//! decision (`SessionCreated` then `SessionExited` for the same session has to
//! refocus, not preserve), and a key pressed in that gap belongs to the tab the
//! reader just attached rather than to the session that exited.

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

/// What one [`SessionFocus::settle`] pass decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    /// The session that holds focus from here on.
    pub focused: Option<SessionId>,
    /// The session the reader asked to show, when this pass took up such an
    /// intent. A session that became focused this way moved there because the
    /// reader attached it, not because the user moved pane focus.
    pub shown: Option<SessionId>,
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

    /// View only: the window's focused pane holds `session`, and nothing the
    /// user did put it there (the layout settled after the reader's attach).
    ///
    /// Unlike [`Self::set_focused`] this keeps a pending intent: one the
    /// reader posted while the view was settling is newer than this.
    pub fn follow_layout(&self, session: SessionId) {
        if let Ok(mut state) = self.0.lock() {
            state.focused = Some(session);
        }
    }

    /// Reader only: ask the view to take up `intent`.
    pub fn post(&self, intent: AttachIntent) {
        if let Ok(mut state) = self.0.lock() {
            state.pending = Some(intent);
        }
    }

    /// View only: fold the reader's pending intent into the focus.
    ///
    /// `decide` is handed [`Self::current`] and returns the session that holds
    /// focus from here on. It runs under the store's lock, so an intent the
    /// reader posts while the view is deciding is kept for the next pass
    /// instead of being overwritten by this one's answer.
    pub fn settle(&self, decide: impl FnOnce(Option<SessionId>) -> Option<SessionId>) -> Settled {
        let Ok(mut state) = self.0.lock() else {
            return Settled { focused: decide(None), shown: None };
        };
        let shown = match state.pending {
            Some(AttachIntent::Show(session_id)) => Some(session_id),
            Some(AttachIntent::Clear) | None => None,
        };
        let focused = decide(state.current());
        state.focused = focused;
        state.pending = None;
        Settled { focused, shown }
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
        assert_eq!(seen, Settled { focused: Some(typed_into), shown: None });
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
        assert_eq!(focus.settle(|current| current).focused, Some(clicked));
    }

    #[test]
    fn settling_names_the_session_the_reader_asked_to_show() {
        let focus = SessionFocus::default();
        let (typed_into, created) = (SessionId::new(), SessionId::new());
        focus.set_focused(Some(typed_into));
        focus.post(AttachIntent::Show(created));
        let settled = focus.settle(|current| current);
        assert_eq!(settled, Settled { focused: Some(created), shown: Some(created) });
        assert_eq!(focus.settle(|current| current).shown, None, "an intent is taken up once");
    }

    #[test]
    fn following_the_layout_keeps_an_intent_posted_meanwhile() {
        let focus = SessionFocus::default();
        let (laid_out, created) = (SessionId::new(), SessionId::new());
        focus.follow_layout(laid_out);
        assert_eq!(focus.current(), Some(laid_out));
        focus.post(AttachIntent::Show(created));
        focus.follow_layout(laid_out);
        assert_eq!(focus.current(), Some(created), "the reader's newer intent was dropped");
    }

    #[test]
    fn settling_without_an_intent_keeps_the_views_focus() {
        let focus = SessionFocus::default();
        let session = SessionId::new();
        focus.set_focused(Some(session));
        assert_eq!(focus.settle(|current| current).focused, Some(session));
        assert_eq!(focus.settle(|_| None).focused, None);
        assert_eq!(focus.current(), None);
    }
}
