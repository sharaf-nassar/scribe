//! Where the Android app is downloaded from, and the QR code that says so.

use std::sync::LazyLock;

use qrcode::{Color, QrCode};

/// The newest release's APK. The release job publishes it under this one name
/// in every release, so the address never changes.
pub const ANDROID_APK_URL: &str =
    "https://github.com/sharaf-nassar/scribe/releases/latest/download/scribe-mobile.apk";

/// Light modules a scanner needs on every side of a code.
pub const QUIET_ZONE: u16 = 4;

/// Whether a settings search for `query`, already lowercased, is looking for
/// the phone app. The section is drawn by the window rather than listed as a
/// control, so the search would not otherwise find it.
pub fn matches_search(query: &str) -> bool {
    "phone app scribe for android apk qr code download copy link".contains(query)
}

/// A horizontal run of dark modules: its column, its row and its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DarkRun {
    pub column: u16,
    pub row: u16,
    pub len: u16,
}

/// The QR code for [`ANDROID_APK_URL`], as the runs a painter fills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadCode {
    /// Modules along one side, quiet zone not counted.
    pub side: u16,
    /// Runs rather than modules: a third of the quads, and neighbours
    /// painted as one cannot show a hairline between them.
    pub runs: Vec<DarkRun>,
}

/// The code for [`ANDROID_APK_URL`], worked out once. `None` only if the
/// address ever outgrows what a QR code holds.
pub fn download_code() -> Option<&'static DownloadCode> {
    static CODE: LazyLock<Option<DownloadCode>> =
        LazyLock::new(|| DownloadCode::of(ANDROID_APK_URL));
    CODE.as_ref()
}

impl DownloadCode {
    fn of(text: &str) -> Option<Self> {
        let code = QrCode::new(text).ok()?;
        // The largest QR code is 177 modules a side, so lengths always fit.
        let side = u16::try_from(code.width()).ok()?;
        let modules: Vec<bool> = code.into_colors().into_iter().map(|c| c == Color::Dark).collect();
        let mut runs = Vec::new();
        for (row, line) in (0..side).zip(modules.chunks(usize::from(side))) {
            let mut column = 0;
            for stretch in line.chunk_by(|a, b| a == b) {
                let len = u16::try_from(stretch.len()).ok()?;
                runs.extend(stretch.first().filter(|dark| **dark).map(|_| DarkRun {
                    column,
                    row,
                    len,
                }));
                column += len;
            }
        }
        Some(Self { side, runs })
    }

    /// Modules along one side with the quiet zone on both ends.
    pub const fn padded_side(&self) -> u16 {
        self.side + 2 * QUIET_ZONE
    }
}

#[cfg(test)]
mod tests {
    use qrcode::{Color, QrCode};

    use super::{ANDROID_APK_URL, download_code, matches_search};

    // @lat: [[test#GPUI Settings Window#The phone app's download code]]
    #[test]
    fn the_download_code_is_the_release_links_symbol_module_for_module() {
        assert!(ANDROID_APK_URL.ends_with("/releases/latest/download/scribe-mobile.apk"));
        let code = download_code().expect("the link fits a QR code");
        let symbol = QrCode::new(ANDROID_APK_URL).expect("the link fits a QR code");
        let side = usize::from(code.side);
        assert_eq!(side, symbol.width());
        // Paint the runs the way the window does, then compare every module
        // with the encoder's own answer for that column and row.
        let mut painted = vec![vec![false; side]; side];
        for run in &code.runs {
            let row = &mut painted[usize::from(run.row)];
            for cell in &mut row[usize::from(run.column)..usize::from(run.column + run.len)] {
                assert!(!*cell, "runs overlap");
                *cell = true;
            }
        }
        for (row, cells) in painted.iter().enumerate() {
            for (column, dark) in cells.iter().enumerate() {
                assert_eq!(*dark, symbol[(column, row)] == Color::Dark, "module {column},{row}");
            }
        }
        // A finder pattern opens the top row, so the symbol is not blank.
        assert!(painted[0][..7].iter().all(|dark| *dark) && !painted[1][1]);
        assert_eq!(code.padded_side(), code.side + 8);
    }

    #[test]
    fn a_settings_search_finds_the_phone_app() {
        for query in ["android", "qr", "phone app", "apk", "copy link"] {
            assert!(matches_search(query), "{query}");
        }
        assert!(!matches_search("tailscale"));
    }
}
