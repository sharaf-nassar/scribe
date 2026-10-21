use std::io::{self, Write};

use scribe_mobile_probe::{fidelity_report, image_fixture};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::stdout().lock();
    for result in fidelity_report()? {
        writeln!(
            output,
            "{}: {}",
            result.name,
            if result.preserved { "preserved" } else { "NOT preserved" }
        )?;
    }
    let scene = image_fixture()?;
    writeln!(
        output,
        "Canonical image: {} bytes, {} placement(s)",
        scene.retained_rgba_bytes,
        scene.placements().len()
    )?;
    Ok(())
}
