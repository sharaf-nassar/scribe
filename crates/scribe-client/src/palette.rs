//! xterm-256 colour palette in GPUI's native sRGB space.
//!
//! Standard/bright ANSI, the 6×6×6 colour cube, greyscale and truecolor all
//! resolve without transfer functions. Theme overrides replace ANSI entries
//! 0-15; named colours outside the table resolve to opaque magenta.

use vte::ansi::{Color, NamedColor};

/// xterm-256 RGBA colour palette.
///
/// Entries 0-7 are standard ANSI, 8-15 are bright ANSI, 16-231 form the
/// 6×6×6 colour cube, and 232-255 are a 24-step greyscale ramp.
pub struct ColorPalette {
    entries: [[f32; 4]; 256],
}

/// Build an opaque sRGB RGBA entry from three byte components.
#[inline]
const fn rgba(r: u8, g: u8, b: u8) -> [f32; 4] {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

impl ColorPalette {
    /// Build the default xterm-256 palette from the table every Scribe
    /// renderer shares.
    pub fn new() -> Self {
        let mut entries = [[0.0_f32; 4]; 256];
        for (index, slot) in (0..=u8::MAX).zip(entries.iter_mut()) {
            let [r, g, b] = scribe_remote_core::palette::xterm_rgb(index);
            *slot = rgba(r, g, b);
        }
        Self { entries }
    }

    /// Resolve an alacritty `Color` to sRGB RGBA floats `[r, g, b, a]`.
    ///
    /// Named colours that map outside the 256-entry table (e.g. `Foreground`,
    /// `Background`) fall back to opaque magenta so they remain visible.
    pub fn resolve(&self, color: Color) -> [f32; 4] {
        match color {
            Color::Named(named) => self.resolve_named(named),
            Color::Indexed(idx) => self.entry(usize::from(idx)),
            Color::Spec(rgb) => rgba(rgb.r, rgb.g, rgb.b),
        }
    }

    /// Resolve a `NamedColor` to the corresponding palette entry.
    fn resolve_named(&self, named: NamedColor) -> [f32; 4] {
        // Dim variants share the same palette index as their non-dim counterparts;
        // callers may reduce brightness separately.
        let idx: Option<usize> = match named {
            NamedColor::Black | NamedColor::DimBlack => Some(0),
            NamedColor::Red | NamedColor::DimRed => Some(1),
            NamedColor::Green | NamedColor::DimGreen => Some(2),
            NamedColor::Yellow | NamedColor::DimYellow => Some(3),
            NamedColor::Blue | NamedColor::DimBlue => Some(4),
            NamedColor::Magenta | NamedColor::DimMagenta => Some(5),
            NamedColor::Cyan | NamedColor::DimCyan => Some(6),
            NamedColor::White | NamedColor::DimWhite => Some(7),
            NamedColor::BrightBlack => Some(8),
            NamedColor::BrightRed => Some(9),
            NamedColor::BrightGreen => Some(10),
            NamedColor::BrightYellow => Some(11),
            NamedColor::BrightBlue => Some(12),
            NamedColor::BrightMagenta => Some(13),
            NamedColor::BrightCyan => Some(14),
            NamedColor::BrightWhite => Some(15),
            // These live outside the 256-entry indexed palette.
            NamedColor::Foreground
            | NamedColor::Background
            | NamedColor::Cursor
            | NamedColor::BrightForeground
            | NamedColor::DimForeground => None,
        };

        idx.map_or(Self::fallback(), |i| self.entry(i))
    }

    /// Look up a palette entry by index (0-255).
    fn entry(&self, idx: usize) -> [f32; 4] {
        self.entries.get(idx).copied().unwrap_or_else(Self::fallback)
    }

    /// Override ANSI colors 0-15 with sRGB theme values, preserving alpha.
    pub fn override_ansi(&mut self, colors: &[[f32; 4]; 16]) {
        if let Some(entries) = self.entries.get_mut(..16) {
            entries.copy_from_slice(colors);
        }
    }

    /// Opaque magenta — used as an unmistakeable "missing colour" sentinel.
    fn fallback() -> [f32; 4] {
        [1.0, 0.0, 1.0, 1.0]
    }
}

impl Default for ColorPalette {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use vte::ansi::{Color, NamedColor, Rgb};

    use super::*;
    use crate::assert_rgba_eq;

    /// Standard ANSI channels must reach GPUI without a transfer function.
    #[test]
    fn resolves_standard_ansi_red_in_srgb_space() {
        let palette = ColorPalette::new();
        let red = palette.resolve(Color::Indexed(1));
        assert_rgba_eq(red, [f32::from(0xaa_u8) / 255.0, 0.0, 0.0, 1.0]);
    }

    /// The 6×6×6 colour cube uses intensity steps 0/95/135/175/215/255. The
    /// first cube entry (index 16) is pure black; index 21 is pure blue at
    /// full intensity (cube coords 0,0,5 -> 255).
    #[test]
    fn cube_entries_use_documented_intensities() {
        let palette = ColorPalette::new();
        assert_rgba_eq(palette.resolve(Color::Indexed(16)), [0.0, 0.0, 0.0, 1.0]);
        let blue = palette.resolve(Color::Indexed(21));
        assert_rgba_eq(blue, [0.0, 0.0, 1.0, 1.0]);
    }

    /// The greyscale ramp (232-255) spans 8..238 in steps of 10. Index 232 is
    /// value 8; index 255 is value 238.
    #[test]
    fn greyscale_ramp_spans_expected_values() {
        let palette = ColorPalette::new();
        let first = 8.0 / 255.0;
        let last = 238.0 / 255.0;
        assert_rgba_eq(palette.resolve(Color::Indexed(232)), [first, first, first, 1.0]);
        assert_rgba_eq(palette.resolve(Color::Indexed(255)), [last, last, last, 1.0]);
    }

    /// Named colours outside the indexed table resolve to the opaque-magenta
    /// sentinel so a missing mapping is always visible.
    #[test]
    fn out_of_table_named_colors_fall_back_to_magenta() {
        let palette = ColorPalette::new();
        assert_rgba_eq(palette.resolve(Color::Named(NamedColor::Foreground)), [1.0, 0.0, 1.0, 1.0]);
        assert_rgba_eq(palette.resolve(Color::Named(NamedColor::Background)), [1.0, 0.0, 1.0, 1.0]);
    }

    /// Dim named variants share their non-dim palette index.
    #[test]
    fn dim_named_variants_share_base_index() {
        let palette = ColorPalette::new();
        assert_rgba_eq(
            palette.resolve(Color::Named(NamedColor::DimRed)),
            palette.resolve(Color::Indexed(1)),
        );
    }

    /// Every truecolor byte stays in sRGB, including both sides of the old
    /// transfer function's low-channel branch. Truecolor is always opaque.
    #[test]
    fn spec_colors_preserve_every_srgb_byte() {
        let palette = ColorPalette::new();
        for red in 0..=u8::MAX {
            let green = red.wrapping_add(91);
            let blue = red.wrapping_add(173);
            assert_rgba_eq(
                palette.resolve(Color::Spec(Rgb { r: red, g: green, b: blue })),
                [f32::from(red) / 255.0, f32::from(green) / 255.0, f32::from(blue) / 255.0, 1.0],
            );
        }
    }

    /// A theme override replaces ANSI entries 0-15 without touching the cube.
    #[test]
    fn override_ansi_replaces_low_entries_only() {
        let mut palette = ColorPalette::new();
        let overrides = [[0.1, 0.2, 0.3, 0.4]; 16];
        palette.override_ansi(&overrides);
        assert_rgba_eq(palette.resolve(Color::Indexed(0)), [0.1, 0.2, 0.3, 0.4]);
        assert_rgba_eq(palette.resolve(Color::Indexed(15)), [0.1, 0.2, 0.3, 0.4]);
        // Index 16 (cube) is unchanged.
        assert_rgba_eq(palette.resolve(Color::Indexed(16)), [0.0, 0.0, 0.0, 1.0]);
    }
}
