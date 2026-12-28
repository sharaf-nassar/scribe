//! Whether a PTY byte stream has stopped between two sequences.
//!
//! A terminal parser carries state from one read to the next: the bytes of an
//! escape sequence or a control string it has not finished, or the first
//! bytes of a multi-byte character. That state lives in the parser and
//! nowhere else. A reader that stops for good at an arbitrary read boundary,
//! as one does when its session is handed to another process, takes it along,
//! and whoever reads next draws the rest of the sequence as text.
//!
//! [`SequenceBoundary`] follows the same bytes with the same state table as
//! the `vte` parser the terminal uses, keeping only which state it is in. It
//! answers one question: is the stream at a point where a fresh parser would
//! read on exactly as this one would? It allocates nothing and stores six
//! bytes.
//!
//! The graphics framer and the OSC interceptor in this crate each follow a
//! part of the same grammar for their own ends (APC and DCS image strings,
//! and dispatched OSC strings). Neither sees CSI or plain text, and the
//! parser itself does not expose its state, which is why this is separate.
//! The table is pinned against the real parser by the tests below, over every
//! short sequence of the bytes that can change its state.

/// The `vte` parser's states, one for one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    DcsIgnore,
    DcsPassthrough,
    OscString,
    SosPmApcString,
}

/// What a stream that is not at a boundary is in the middle of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenSequence {
    /// A multi-byte character whose last bytes have not arrived.
    Character,
    /// An escape sequence: `ESC` and whatever intermediates followed it.
    Escape,
    /// A control sequence (`ESC [` ...) without its final byte.
    Csi,
    /// An operating system command (`ESC ]` ...) without its terminator.
    Osc,
    /// A device control string (`ESC P` ...) without its terminator.
    Dcs,
    /// An APC, PM or SOS string without its terminator.
    String,
}

/// Follows a PTY byte stream and says whether it is between sequences.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SequenceBoundary {
    state: State,
    /// The bytes of a character that is not complete yet. Only ever
    /// non-empty in [`State::Ground`].
    character: [u8; 4],
    character_len: u8,
}

impl SequenceBoundary {
    /// A tracker for a stream that starts between sequences.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: State::Ground, character: [0; 4], character_len: 0 }
    }

    /// Whether the stream is between sequences: no escape sequence, control
    /// string or multi-byte character is open.
    #[must_use]
    pub const fn at_boundary(self) -> bool {
        matches!(self.state, State::Ground) && self.character_len == 0
    }

    /// What the stream is in the middle of, or `None` at a boundary.
    #[must_use]
    pub const fn open(self) -> Option<OpenSequence> {
        Some(match self.state {
            State::Ground if self.character_len == 0 => return None,
            State::Ground => OpenSequence::Character,
            State::Escape | State::EscapeIntermediate => OpenSequence::Escape,
            State::CsiEntry | State::CsiParam | State::CsiIntermediate | State::CsiIgnore => {
                OpenSequence::Csi
            }
            State::DcsEntry
            | State::DcsParam
            | State::DcsIntermediate
            | State::DcsIgnore
            | State::DcsPassthrough => OpenSequence::Dcs,
            State::OscString => OpenSequence::Osc,
            State::SosPmApcString => OpenSequence::String,
        })
    }

    /// Follow `bytes`, in the order the parser is given them.
    pub fn advance(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some((&byte, tail)) = rest.split_first() {
            // Plain ASCII text between sequences changes nothing.
            let plain = if self.at_boundary() { plain_prefix(rest) } else { 0 };
            if plain > 0 {
                rest = rest.get(plain..).unwrap_or_default();
                continue;
            }
            self.step(byte);
            rest = tail;
        }
    }

    fn step(&mut self, byte: u8) {
        if matches!(self.state, State::Ground) {
            self.ground(byte);
        } else {
            self.state = next_state(self.state, byte);
        }
    }

    /// One byte of text. The parser decodes UTF-8 here, and a character it
    /// has only the first bytes of is held until the rest arrives.
    fn ground(&mut self, byte: u8) {
        if self.character_len == 0 && byte < 0x80 {
            if byte == 0x1B {
                self.state = State::Escape;
            }
            return;
        }
        let len = usize::from(self.character_len);
        let Some(slot) = self.character.get_mut(len) else {
            self.character_len = 0;
            return;
        };
        *slot = byte;
        let held = self.character.get(..=len).unwrap_or_default();
        match std::str::from_utf8(held) {
            // The character is complete.
            Ok(_) => self.character_len = 0,
            // Still a valid start of one.
            Err(error) if error.error_len().is_none() => {
                self.character_len = self.character_len.saturating_add(1);
            }
            // Not a character after all. What was held is dropped, and a byte
            // that broke into it is read again as the start of what follows.
            Err(_) => {
                let interrupted = self.character_len > 0;
                self.character_len = 0;
                if interrupted {
                    self.ground(byte);
                }
            }
        }
    }
}

/// How many leading bytes of `bytes` are ASCII other than `ESC`.
fn plain_prefix(bytes: &[u8]) -> usize {
    bytes.iter().position(|&byte| byte == 0x1B || byte >= 0x80).unwrap_or(bytes.len())
}

/// `CAN` and `SUB` abandon whatever is open and `ESC` starts over, from every
/// state that has no rule of its own for them.
const fn anywhere(state: State, byte: u8) -> State {
    match byte {
        0x18 | 0x1A => State::Ground,
        0x1B => State::Escape,
        _ => state,
    }
}

/// The `vte` parser's transition for `byte` out of every state but ground.
const fn next_state(state: State, byte: u8) -> State {
    match state {
        State::Ground => state,
        State::Escape => match byte {
            0x20..=0x2F => State::EscapeIntermediate,
            0x50 => State::DcsEntry,
            0x58 | 0x5E | 0x5F => State::SosPmApcString,
            0x5B => State::CsiEntry,
            0x5D => State::OscString,
            0x18 | 0x1A | 0x30..=0x7E => State::Ground,
            _ => state,
        },
        State::EscapeIntermediate => match byte {
            0x30..=0x7E => State::Ground,
            _ => anywhere(state, byte),
        },
        State::CsiEntry => match byte {
            0x20..=0x2F => State::CsiIntermediate,
            0x30..=0x3F => State::CsiParam,
            0x40..=0x7E => State::Ground,
            _ => anywhere(state, byte),
        },
        State::CsiParam => match byte {
            0x20..=0x2F => State::CsiIntermediate,
            0x3C..=0x3F => State::CsiIgnore,
            0x40..=0x7E => State::Ground,
            _ => anywhere(state, byte),
        },
        State::CsiIntermediate => match byte {
            0x30..=0x3F => State::CsiIgnore,
            0x40..=0x7E => State::Ground,
            _ => anywhere(state, byte),
        },
        State::CsiIgnore => match byte {
            0x40..=0x7E => State::Ground,
            _ => anywhere(state, byte),
        },
        State::DcsEntry => match byte {
            0x20..=0x2F => State::DcsIntermediate,
            0x30..=0x3F => State::DcsParam,
            0x40..=0x7E => State::DcsPassthrough,
            _ => anywhere(state, byte),
        },
        State::DcsParam => match byte {
            0x20..=0x2F => State::DcsIntermediate,
            0x3C..=0x3F => State::DcsIgnore,
            0x40..=0x7E => State::DcsPassthrough,
            _ => anywhere(state, byte),
        },
        State::DcsIntermediate => match byte {
            0x30..=0x3F => State::DcsIgnore,
            0x40..=0x7E => State::DcsPassthrough,
            _ => anywhere(state, byte),
        },
        State::DcsPassthrough => match byte {
            0x9C => State::Ground,
            _ => anywhere(state, byte),
        },
        State::OscString => match byte {
            0x07 => State::Ground,
            _ => anywhere(state, byte),
        },
        State::DcsIgnore | State::SosPmApcString => anywhere(state, byte),
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenSequence, SequenceBoundary};

    /// What the parser did with one probe byte.
    #[derive(Default)]
    struct Probe {
        printed: Vec<char>,
        other: usize,
    }

    impl vte::Perform for Probe {
        fn print(&mut self, c: char) {
            self.printed.push(c);
        }

        fn execute(&mut self, _byte: u8) {
            self.other += 1;
        }

        fn hook(&mut self, _: &vte::Params, _: &[u8], _: bool, _: char) {
            self.other += 1;
        }

        fn put(&mut self, _byte: u8) {
            self.other += 1;
        }

        fn unhook(&mut self) {
            self.other += 1;
        }

        fn osc_dispatch(&mut self, _: &[&[u8]], _: bool) {
            self.other += 1;
        }

        fn csi_dispatch(&mut self, _: &vte::Params, _: &[u8], _: bool, _: char) {
            self.other += 1;
        }

        fn esc_dispatch(&mut self, _: &[u8], _: bool, _: u8) {
            self.other += 1;
        }
    }

    /// Whether the real parser, having read `chunks`, would read on as a
    /// fresh one does: a letter given to it next is printed as that letter
    /// and nothing else happens. Anything it still holds shows up as a
    /// dispatch, a replacement character, or the letter being swallowed.
    fn parser_is_between_sequences(chunks: &[&[u8]]) -> bool {
        let mut parser = vte::Parser::new();
        for chunk in chunks {
            parser.advance(&mut Probe::default(), chunk);
        }
        let mut probe = Probe::default();
        parser.advance(&mut probe, b"A");
        probe.printed == ['A'] && probe.other == 0
    }

    fn tracker_after(bytes: &[u8]) -> SequenceBoundary {
        let mut tracker = SequenceBoundary::new();
        tracker.advance(bytes);
        tracker
    }

    #[test]
    fn a_stream_is_between_sequences_only_once_each_one_has_ended() {
        let table: &[(&[u8], Option<OpenSequence>)] = &[
            (b"", None),
            (b"plain text\r\n", None),
            (b"\x1b", Some(OpenSequence::Escape)),
            (b"\x1b(", Some(OpenSequence::Escape)),
            (b"\x1b(B", None),
            (b"\x1b7", None),
            (b"\x1b[", Some(OpenSequence::Csi)),
            (b"\x1b[38;5;1", Some(OpenSequence::Csi)),
            (b"\x1b[38;5;196m", None),
            (b"\x1b[?2026", Some(OpenSequence::Csi)),
            (b"\x1b[?2026h", None),
            (b"\x1b[?2026hframe", None),
            (b"\x1b[?2026hframe\x1b[?2026", Some(OpenSequence::Csi)),
            (b"\x1b[?2026hframe\x1b[?2026l", None),
            (b"\x1b[1 q", None),
            (b"\x1b[1 ", Some(OpenSequence::Csi)),
            (b"\x1b]0;title", Some(OpenSequence::Osc)),
            (b"\x1b]0;title\x07", None),
            (b"\x1b]0;title\x1b", Some(OpenSequence::Escape)),
            (b"\x1b]0;title\x1b\\", None),
            (b"\x1b]8;;https://example.com", Some(OpenSequence::Osc)),
            (b"\x1bP", Some(OpenSequence::Dcs)),
            (b"\x1bPq#0;2;0;0;0", Some(OpenSequence::Dcs)),
            (b"\x1bPq#0\x07still", Some(OpenSequence::Dcs)),
            (b"\x1bPq#0\x1b\\", None),
            (b"\x1b_Gf=24;AAAA", Some(OpenSequence::String)),
            (b"\x1b_Gf=24;AAAA\x07", Some(OpenSequence::String)),
            (b"\x1b_Gf=24;AAAA\x1b\\", None),
            (b"\x1b^private", Some(OpenSequence::String)),
            (b"\x1bXstart of string\x1b\\", None),
            // CAN and SUB abandon a sequence; a new ESC restarts one.
            (b"\x1b[12\x18", None),
            (b"\x1b]0;t\x1a", None),
            (b"\x1b[12\x1b[", Some(OpenSequence::Csi)),
            // A control character inside a control sequence does not end it.
            (b"\x1b[1\r\n", Some(OpenSequence::Csi)),
            // Multi-byte characters.
            (b"caf\xc3", Some(OpenSequence::Character)),
            (b"caf\xc3\xa9", None),
            (b"\xe2\x82", Some(OpenSequence::Character)),
            (b"\xe2\x82\xac", None),
            (b"\xf0\x9f\x98", Some(OpenSequence::Character)),
            (b"\xf0\x9f\x98\x80", None),
            // Not the start of a character: nothing is held.
            (b"\xff", None),
            (b"\xa9", None),
            // A character cut off by something else is given up.
            (b"\xc3A", None),
            (b"\xe2\x82\x1b", Some(OpenSequence::Escape)),
            (b"\xe2\xc3", Some(OpenSequence::Character)),
        ];
        for (bytes, open) in table {
            let tracker = tracker_after(bytes);
            assert_eq!(tracker.open(), *open, "after {:?}", bytes.escape_ascii().to_string());
            assert_eq!(tracker.at_boundary(), open.is_none());
            assert_eq!(
                parser_is_between_sequences(&[bytes]),
                open.is_none(),
                "the parser disagrees after {:?}",
                bytes.escape_ascii().to_string()
            );
        }
    }

    /// The table above is examples. This is the pin: for every sequence of up
    /// to four of the bytes that can change the parser's state, the tracker
    /// and the parser agree on whether the stream is between sequences,
    /// however the bytes were split into reads.
    #[test]
    fn the_tracker_agrees_with_the_parser_on_every_short_sequence() {
        const BYTES: [u8; 24] = [
            0x1B, b'[', b']', b'P', b'_', b'^', b'X', b'\\', 0x07, 0x18, 0x1A, b'\r', b'0', b';',
            b'?', b' ', b'm', 0x7F, 0x9C, 0xA9, 0xC3, 0xE2, 0xF0, 0xFF,
        ];
        for len in 1..=4u32 {
            for number in 0..BYTES.len().pow(len) {
                check_against_the_parser(&numbered_sequence(&BYTES, number, len));
            }
        }
    }

    /// The `number`th sequence of `len` of `bytes`, counting in base
    /// `bytes.len()`.
    fn numbered_sequence(bytes: &[u8], mut number: usize, len: u32) -> Vec<u8> {
        (0..len)
            .map(|_| {
                let byte = bytes.get(number % bytes.len()).copied().unwrap();
                number /= bytes.len();
                byte
            })
            .collect()
    }

    fn check_against_the_parser(sequence: &[u8]) {
        let expected = parser_is_between_sequences(&[sequence]);
        let singly: Vec<&[u8]> = sequence.chunks(1).collect();
        assert_eq!(
            parser_is_between_sequences(&singly),
            expected,
            "the parser depends on how {:?} was split",
            sequence.escape_ascii().to_string()
        );
        assert_eq!(
            tracker_after(sequence).at_boundary(),
            expected,
            "after {:?}",
            sequence.escape_ascii().to_string()
        );
    }

    /// The reader parks only where nothing it has read is held outside the
    /// terminal. For the ED 3 filter being between sequences is enough: what
    /// it withholds is the start of one control sequence. The picker filter's
    /// signature is five whole sequences, so it withholds bytes at four
    /// points where the stream is between sequences, and the reader has to
    /// ask it as well.
    #[test]
    fn only_the_picker_filter_withholds_bytes_between_sequences() {
        let ed3 = b"\x1b[3J";
        for len in 1..ed3.len() {
            let prefix = ed3.get(..len).unwrap();
            let mut filter = crate::ed3_filter::Ed3Filter::new();
            let _passed_on = filter.filter(prefix);
            assert!(filter.is_holding());
            assert!(!tracker_after(prefix).at_boundary(), "ED 3 prefix of {len}");
        }

        let signature = "\u{276f}\x1b[3C\x1b[39m\u{2026}\x1b[K".as_bytes();
        let mut held_between_sequences = Vec::new();
        for len in 1..signature.len() {
            let prefix = signature.get(..len).unwrap();
            let mut filter = crate::claude_picker_filter::ClaudePickerTruncationFilter::new();
            let _passed_on = filter.filter(prefix);
            assert!(filter.is_holding());
            if tracker_after(prefix).at_boundary() {
                held_between_sequences.push(len);
            }
        }
        assert_eq!(held_between_sequences, [3, 7, 12, 15]);
    }

    #[test]
    fn following_a_stream_in_pieces_ends_where_following_it_whole_does() {
        let stream = "plain \x1b[1;31mred\x1b[0m caf\u{e9} \x1b]8;;http://x\x1b\\link\x1b]8;;\x07 \
                      \x1b_Gi=1;AAAA\x1b\\ \u{1f600} \x1bPq#0\x1b\\ end\x1b[?2026";
        let stream = stream.as_bytes();
        let whole = tracker_after(stream);
        assert_eq!(whole.open(), Some(OpenSequence::Csi));
        for cut in 0..=stream.len() {
            let (first, second) = stream.split_at(cut);
            let mut pieces = tracker_after(first);
            let expected = parser_is_between_sequences(&[first]);
            assert_eq!(pieces.at_boundary(), expected, "cut at {cut}");
            pieces.advance(second);
            assert_eq!(pieces, whole, "cut at {cut}");
        }
    }
}
