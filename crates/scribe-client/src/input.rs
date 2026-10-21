//! GPUI keyboard adaptation for the platform-independent terminal encoder.

use gpui::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers};
use scribe_remote_core::keyboard::{self, token_from_key_name};
pub use scribe_remote_core::keyboard::{
    KeyLocation, KeyState, KeyToken, KittyFlags, NamedKey, TerminalMode,
};

/// Desktop key event. The encoder itself lives in `scribe-remote-core`.
#[derive(Debug, Clone)]
pub struct KeyInput {
    pub token: KeyToken,
    pub base: Option<char>,
    pub text: Option<String>,
    pub modifiers: Modifiers,
    pub location: KeyLocation,
    pub state: KeyState,
}

impl KeyInput {
    #[must_use]
    pub fn is_down(&self) -> bool {
        self.state != KeyState::Released
    }

    #[must_use]
    pub fn is_repeat(&self) -> bool {
        self.state == KeyState::Repeat
    }

    #[must_use]
    pub fn from_key_down(event: &KeyDownEvent) -> Option<Self> {
        let state = if event.is_held { KeyState::Repeat } else { KeyState::Pressed };
        Self::from_keystroke(&event.keystroke, state)
    }

    #[must_use]
    pub fn from_key_up(event: &KeyUpEvent) -> Option<Self> {
        Self::from_keystroke(&event.keystroke, KeyState::Released)
    }

    fn from_keystroke(keystroke: &Keystroke, state: KeyState) -> Option<Self> {
        let token = token_from_key_name(&keystroke.key)?;
        let base = {
            let mut chars = keystroke.key.chars();
            match (chars.next(), chars.next()) {
                (Some(character), None) => Some(character),
                _ => None,
            }
        };
        let token = match (token, keystroke.key_char.as_deref()) {
            (KeyToken::Char(_), Some(text)) => text.chars().next().map_or(token, KeyToken::Char),
            _ => token,
        };
        Some(Self {
            token,
            base,
            text: keystroke.key_char.clone(),
            modifiers: keystroke.modifiers,
            location: KeyLocation::Standard,
            state,
        })
    }
}

/// Lower only platform-specific modifier representation; byte encoding is
/// identical for desktop, server-side mobile input and mobile hardware keys.
#[must_use]
pub fn encode(input: &KeyInput, mode: TerminalMode) -> Option<Vec<u8>> {
    let modifiers = [
        (input.modifiers.shift, keyboard::Modifiers::SHIFT),
        (input.modifiers.alt, keyboard::Modifiers::ALT),
        (input.modifiers.control, keyboard::Modifiers::CONTROL),
        (input.modifiers.platform, keyboard::Modifiers::PLATFORM),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |bits, (_, flag)| bits | flag);
    keyboard::encode(
        &keyboard::KeyInput {
            token: input.token,
            base: input.base,
            text: input.text.clone(),
            modifiers: keyboard::Modifiers::from_bits(modifiers)?,
            location: input.location,
            state: input.state,
        },
        mode,
    )
}

#[cfg(test)]
mod tests;
