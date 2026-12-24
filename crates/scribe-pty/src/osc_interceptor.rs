use vte::Perform;

use crate::metadata::{MetadataEvent, MetadataParser};

/// VTE [`Perform`] adapter that extracts OSC metadata from a raw byte stream.
///
/// This runs in parallel with `alacritty_terminal`'s own VTE parser because
/// `alacritty_terminal` ignores our custom OSC 1337 `AiState` extension.
/// By feeding the same bytes through an `OscInterceptor` we can extract:
///
/// - OSC 7 — current working directory
/// - OSC 0 / 1 — icon/tab title
/// - OSC 133 — shell-integration prompt marks
/// - OSC 1337 `ScribeContext` / `ScribeAiLaunch` — shell context, AI pre-arm
///
/// OSC 0 / 2 window-title handling remains native to `alacritty_terminal`,
/// which surfaces `Event::Title` / `Event::ResetTitle`. The interceptor only
/// takes OSC 0's icon-title half and OSC 1, which upstream ignores.
///
/// Create one per read-loop iteration, advance it with `vte::Parser::advance`,
/// then inspect the `events` vec passed in at construction time.
pub struct OscInterceptor<'a> {
    events: &'a mut Vec<MetadataEvent>,
}

impl<'a> OscInterceptor<'a> {
    /// Create a new interceptor that pushes events into `events`.
    ///
    /// The caller owns the `Vec` and is responsible for clearing it between
    /// iterations, avoiding a heap allocation per read.
    #[must_use]
    pub fn new(events: &'a mut Vec<MetadataEvent>) -> Self {
        Self { events }
    }
}

impl Perform for OscInterceptor<'_> {
    /// Called for every OSC sequence. Delegates to [`MetadataParser::process_osc`].
    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let Some(event) = MetadataParser::process_osc(params) {
            self.events.push(event);
        }
    }

    // All remaining Perform methods are intentional no-ops: we only care about
    // OSC sequences, not printable characters, control bytes or CSI/DCS/ESC.
    //
    // C0 control bytes included: BEL (0x07) is dispatched by
    // `alacritty_terminal`'s parser as `Event::Bell`, and this interceptor sees
    // the same byte stream, so recognising it here too would emit a second
    // `MetadataEvent::Bell` for every bell.

    fn execute(&mut self, _byte: u8) {}

    fn print(&mut self, _c: char) {}

    fn hook(&mut self, _params: &vte::Params, _intermediates: &[u8], _ignore: bool, _action: char) {
    }

    fn put(&mut self, _byte: u8) {}

    fn unhook(&mut self) {}

    fn csi_dispatch(
        &mut self,
        _params: &vte::Params,
        _intermediates: &[u8],
        _ignore: bool,
        _action: char,
    ) {
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, _byte: u8) {}
}

#[cfg(test)]
mod tests {
    use super::OscInterceptor;
    use crate::metadata::MetadataEvent;

    #[test]
    fn accepts_bel_and_st_icon_titles() {
        let mut parser = vte::Parser::new();
        let mut events = Vec::new();
        let mut interceptor = OscInterceptor::new(&mut events);

        parser.advance(&mut interceptor, b"\x1b]1;bel title\x07");
        parser.advance(&mut interceptor, b"\x1b]1;st;title\x1b\\");

        assert_eq!(
            events,
            [
                MetadataEvent::IconTitleChanged(String::from("bel title")),
                MetadataEvent::IconTitleChanged(String::from("st;title")),
            ]
        );
    }

    // @lat: [[pty#OSC Interceptor#Intercepted Sequences]]
    #[test]
    fn passes_a_program_resume_report_through_whole_or_not_at_all() {
        let mut parser = vte::Parser::new();
        let mut events = Vec::new();
        let mut interceptor = OscInterceptor::new(&mut events);

        // A body far past the old 1 KiB OSC buffer, split across two reads.
        let body = format!("pid=1:time=2:argv={}:mac=00", "QQ".repeat(1500));
        let report = format!("\x1b]7577;{body}\x1b\\");
        let (first, second) = report.as_bytes().split_at(1700);
        parser.advance(&mut interceptor, first);
        parser.advance(&mut interceptor, second);
        // A `;` is not part of any report, and an oversized one cannot be
        // verified: neither is handed on.
        parser.advance(&mut interceptor, b"\x1b]7577;pid=1;time=2\x07");
        let oversized = format!("\x1b]7577;{}\x07", "a".repeat(17 * 1024));
        parser.advance(&mut interceptor, oversized.as_bytes());

        assert_eq!(events, [MetadataEvent::ProgramResumeReport(body)]);
    }
}
