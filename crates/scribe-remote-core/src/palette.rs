//! The xterm 256-colour table, defined once for every Scribe renderer.

/// Standard and bright ANSI colours, indices 0 to 15.
const ANSI: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0xaa, 0x00, 0x00],
    [0x00, 0xaa, 0x00],
    [0xaa, 0x55, 0x00],
    [0x00, 0x00, 0xaa],
    [0xaa, 0x00, 0xaa],
    [0x00, 0xaa, 0xaa],
    [0xaa, 0xaa, 0xaa],
    [0x55, 0x55, 0x55],
    [0xff, 0x55, 0x55],
    [0x55, 0xff, 0x55],
    [0xff, 0xff, 0x55],
    [0x55, 0x55, 0xff],
    [0xff, 0x55, 0xff],
    [0x55, 0xff, 0xff],
    [0xff, 0xff, 0xff],
];

/// Channel intensities of the 6x6x6 colour cube, indices 16 to 231.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The sRGB red, green and blue of xterm colour `index`, before any theme
/// replaces the first sixteen.
#[must_use]
pub fn xterm_rgb(index: u8) -> [u8; 3] {
    if let Some(color) = ANSI.get(usize::from(index)) {
        return *color;
    }
    if index >= 232 {
        // A 24-step grey ramp from 8 to 238.
        let grey = (index - 232).saturating_mul(10).saturating_add(8);
        return [grey; 3];
    }
    let cell = index - 16;
    let level = |step: u8| CUBE.get(usize::from(step)).copied().unwrap_or(0);
    [level(cell / 36), level(cell / 6 % 6), level(cell % 6)]
}

#[cfg(test)]
mod tests {
    use super::xterm_rgb;

    #[test]
    fn matches_xterm_at_the_edges_of_each_range() {
        assert_eq!(xterm_rgb(1), [0xaa, 0, 0]);
        assert_eq!(xterm_rgb(15), [0xff, 0xff, 0xff]);
        assert_eq!(xterm_rgb(16), [0, 0, 0]);
        assert_eq!(xterm_rgb(21), [0, 0, 0xff]);
        assert_eq!(xterm_rgb(196), [0xff, 0, 0]);
        assert_eq!(xterm_rgb(231), [0xff, 0xff, 0xff]);
        assert_eq!(xterm_rgb(232), [8, 8, 8]);
        assert_eq!(xterm_rgb(255), [238, 238, 238]);
    }
}
