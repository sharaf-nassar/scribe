//! Native bridge for local fixtures only. No network or PTY capability.

use scribe_mobile_probe::{ProbeError, ProbeTerminal};

#[flutter_rust_bridge::frb(opaque)]
pub struct TerminalProbe {
    terminal: ProbeTerminal,
}

pub struct ProbeFrame {
    pub cols: u16,
    pub rows: u16,
    pub text: Vec<String>,
    pub foreground: Vec<u32>,
    pub background: Vec<u32>,
    pub wide_spacers: Vec<bool>,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
}

pub struct ProbeImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub column: u16,
    pub row: i32,
    pub columns: u16,
    pub rows: u16,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct ProbeFailure {
    pub message: String,
}

#[flutter_rust_bridge::frb(ignore)]
impl From<ProbeError> for ProbeFailure {
    fn from(error: ProbeError) -> Self {
        Self { message: error.to_string() }
    }
}

impl TerminalProbe {
    pub fn new() -> Result<Self, ProbeFailure> {
        let mut terminal = ProbeTerminal::new(40, 16)?;
        terminal.feed(
            concat!(
                "\x1b[1;32mScribe mobile core\x1b[0m\r\n",
                "Rust parser / Flutter canvas\r\n",
                "Unicode: e\u{301}  \u{754c}  \u{1f680}\r\n",
                "Canonical RGBA scene below\r\n",
                "\x1b[10;1HLocal fixture. No host connected.\r\n",
                "Commit text in the field below.\r\n\r\n"
            )
            .as_bytes(),
        )?;
        Ok(Self { terminal })
    }

    /// Models committed text from a native IME, not a shell write.
    pub fn commit_text(&mut self, text: String) -> Result<ProbeFrame, ProbeFailure> {
        self.terminal.feed(text.as_bytes())?;
        self.terminal.feed(b"\r\n")?;
        Ok(self.frame())
    }

    pub fn replay(&mut self) -> Result<ProbeFrame, ProbeFailure> {
        self.terminal = self.terminal.replay_visible()?;
        Ok(self.frame())
    }

    pub fn frame(&self) -> ProbeFrame {
        let frame = self.terminal.frame();
        ProbeFrame {
            cols: frame.cols,
            rows: frame.rows,
            text: frame.cells.iter().map(|cell| cell.text.clone()).collect(),
            foreground: frame.cells.iter().map(|cell| cell.foreground).collect(),
            background: frame.cells.iter().map(|cell| cell.background).collect(),
            wide_spacers: frame.cells.iter().map(|cell| cell.wide_spacer).collect(),
            cursor_col: frame.cursor_col,
            cursor_row: frame.cursor_row,
            cursor_visible: frame.cursor_visible,
        }
    }
}

pub fn canonical_image() -> Result<ProbeImage, ProbeFailure> {
    let scene = scribe_mobile_probe::image_fixture()?;
    // This is a fixed fixture constructed and checked by the probe's test.
    let definition = &scene.definitions[0];
    let placement = &scene.placements()[0];
    Ok(ProbeImage {
        width: definition.metadata.width,
        height: definition.metadata.height,
        rgba: definition.rgba.to_vec(),
        column: placement.anchor.column,
        row: placement.anchor.row,
        columns: placement.destination.columns,
        rows: placement.destination.rows,
    })
}

pub fn replay_fidelity() -> Result<Vec<String>, ProbeFailure> {
    Ok(scribe_mobile_probe::fidelity_report()?
        .into_iter()
        .map(|case| {
            format!("{}: {}", case.name, if case.preserved { "preserved" } else { "NOT preserved" })
        })
        .collect())
}

#[flutter_rust_bridge::frb(init)]
pub fn init_app() {
    flutter_rust_bridge::setup_default_user_utils();
}
