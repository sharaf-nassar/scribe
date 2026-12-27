//! What a paste may carry between bracketed-paste markers (DEC 2004).

/// `text` as it may stand between the paste markers: every control character
/// except tab, LF and CR becomes a space, as in xterm and Ghostty.
///
/// Without an ESC or a C1 CSI the text cannot spell the end marker and have
/// the rest of it run as typed input. Cutting the marker out would not do:
/// the halves around a nested one join into another. Never longer than `text`.
#[must_use]
pub fn bracketed_paste_text(text: &str) -> String {
    text.replace(|c: char| c.is_control() && !matches!(c, '\t' | '\n' | '\r'), " ")
}

#[cfg(test)]
mod tests {
    use super::bracketed_paste_text;

    // @lat: [[common#Bracketed Paste Text]]
    #[test]
    fn only_tab_and_line_breaks_survive_of_the_control_characters() {
        assert_eq!(bracketed_paste_text("é\ta\r\nb"), "é\ta\r\nb");
        assert_eq!(bracketed_paste_text("\0\x03\x16\x7f\u{85}"), "     ");
        assert_eq!(bracketed_paste_text("\x1b[20\x1b[201~1~\u{9b}201~"), " [20 [201~1~ 201~");
    }
}
