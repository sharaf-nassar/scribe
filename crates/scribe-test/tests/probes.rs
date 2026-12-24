//! The `scribe-test` binary's in-process probes, each run the way its
//! `tests/e2e/terminal-image-*.sh` wrapper runs it, so `cargo test` covers
//! them.
//!
//! The probes drive production seams directly — no server, socket or display
//! — but they are subcommands of a binary, so only the Docker E2E images and
//! the manual macOS workflow ever ran them. That is how the golden wire
//! fixture (`tests/e2e/fixtures/terminal-images/ipc.json`) went seven weeks
//! in 2026 without matching the encoder: at least three commits changed the
//! wire and nothing ran the comparison.
//!
//! Each probe is its own process, as it is under the shell wrappers, because
//! the probes share process-wide state (the decode scheduler and the image
//! policy are `OnceLock`s). The process gets a cleared environment and a
//! private scratch directory for its evidence, its temp files and every
//! directory `dirs` can resolve, so the settings probe writes `config.toml`
//! there and never into the config of whoever runs the tests.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// One probe at a time. Several carry wall-clock budgets (a 2 s decode
/// deadline, 5 s scheduler and lifecycle waits) that were tuned for a probe
/// running alone; eighteen at once on a small runner would test the runner.
static ONE_PROBE: Mutex<()> = Mutex::new(());

/// Fail the test with the probe's own output, printed as it was written
/// rather than as one escaped `Debug` string.
macro_rules! passes {
    ($run:expr) => {
        if let Err(report) = $run {
            panic!("{report}");
        }
    };
}

/// A probe test that runs on Linux and is skipped elsewhere.
///
/// Nothing in these probes is Linux-specific, and
/// `tests/native-macos/terminal-images-metal.sh` runs the same set on macOS,
/// but only from a manually dispatched workflow, so no automatic run has
/// shown them green there. `cargo test -p scribe-test -- --ignored` runs them
/// on any platform; drop the attribute once that is green.
macro_rules! linux_probe {
    ($name:ident, $run:expr) => {
        #[test]
        #[cfg_attr(not(target_os = "linux"), ignore = "verified on Linux only")]
        fn $name() {
            passes!($run);
        }
    };
}

/// A probe's private directory tree, removed when the test ends.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(probe: &str) -> Result<Self, String> {
        let root =
            std::env::temp_dir().join(format!("scribe-probe-{}-{probe}", std::process::id()));
        if root.exists() {
            std::fs::remove_dir_all(&root).map_err(|e| format!("clear {}: {e}", root.display()))?;
        }
        for dir in ["home", "config", "state", "data", "cache", "run", "tmp", "out"] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path)
                .map_err(|e| format!("create {}: {e}", path.display()))?;
        }
        Ok(Self { root })
    }

    /// Where the probe writes its evidence, as an argument string.
    fn evidence(&self, file: &str) -> String {
        self.root.join("out").join(file).to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.root));
    }
}

/// `tests/e2e/fixtures/terminal-images`, or one file inside it.
fn fixtures(file: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/e2e/fixtures/terminal-images")
        .join(file)
        .to_string_lossy()
        .into_owned()
}

fn one_at_a_time() -> MutexGuard<'static, ()> {
    // A probe that failed its assertion poisons nothing worth protecting.
    ONE_PROBE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `scribe-test <args>` and require exit 0 plus a non-empty evidence file.
fn run_probe(scratch: &Scratch, args: &[&str], evidence: &str) -> Result<Output, String> {
    let _serial = one_at_a_time();
    let root = &scratch.root;
    let mut command = Command::new(env!("CARGO_BIN_EXE_scribe-test"));
    command
        .args(args)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("TMPDIR", root.join("tmp"));
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    let output = command.output().map_err(|e| format!("start scribe-test {args:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "scribe-test {} exited with {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let written = std::fs::metadata(evidence).map_or(0, |meta| meta.len());
    if written == 0 {
        return Err(format!(
            "scribe-test {} passed but wrote no evidence at {evidence}",
            args.join(" ")
        ));
    }
    Ok(output)
}

/// A probe whose only arguments are its subcommand and `--evidence <path>`.
fn evidence_only(command: &str, file: &str) -> Result<(), String> {
    let scratch = Scratch::new(command)?;
    let evidence = scratch.evidence(file);
    run_probe(&scratch, &[command, "--evidence", &evidence], &evidence).map(drop)
}

/// A probe that also reads the fixture directory.
fn with_fixture_dir(command: &str, file: &str) -> Result<(), String> {
    let scratch = Scratch::new(command)?;
    let evidence = scratch.evidence(file);
    let fixture_dir = fixtures("");
    run_probe(&scratch, &[command, "--fixtures", &fixture_dir, "--evidence", &evidence], &evidence)
        .map(drop)
}

/// A probe that verifies one fixture file and writes `--output <path>`.
fn with_fixture_file(command: &str, file: &str) -> Result<(), String> {
    let scratch = Scratch::new(command)?;
    let output = scratch.evidence(file);
    let fixture = fixtures(file);
    run_probe(&scratch, &[command, "--fixtures", &fixture, "--output", &output], &output).map(drop)
}

fn kitty_decode_probe() -> Result<(), String> {
    let scratch = Scratch::new("kitty-decode")?;
    let evidence = scratch.evidence("kitty-decode-evidence.json");
    let contract = fixtures("contract.json");
    run_probe(
        &scratch,
        &["kitty-decode", "--contract", &contract, "--evidence", &evidence],
        &evidence,
    )
    .map(drop)
}

fn sixel_decoder_probe() -> Result<(), String> {
    let scratch = Scratch::new("sixel-decoder")?;
    let evidence = scratch.evidence("sixel-decoder-evidence.json");
    let (contract, fixture_dir) = (fixtures("contract.json"), fixtures(""));
    let args = [
        "sixel-decoder",
        "--contract",
        &contract,
        "--fixtures",
        &fixture_dir,
        "--evidence",
        &evidence,
    ];
    run_probe(&scratch, &args, &evidence).map(drop)
}

/// The settings probe, plus the two things its wrapper script checks around
/// it: the run log carries no image payload (the fixture's one red pixel as
/// base64, or a raw Kitty graphics introducer), and the config it saves lands
/// under the `XDG_CONFIG_HOME` it was given.
fn settings_probe() -> Result<(), String> {
    let scratch = Scratch::new("terminal-image-settings")?;
    let evidence = scratch.evidence("settings.json");
    let fixture_dir = fixtures("");
    let args = ["terminal-image-settings", "--fixtures", &fixture_dir, "--evidence", &evidence];
    let output = run_probe(&scratch, &args, &evidence)?;
    let log = [output.stdout, output.stderr].concat();
    let leaked = |needle: &[u8]| log.windows(needle.len()).any(|window| window == needle);
    if leaked(b"/wAA") || leaked(b"\x1b_G") {
        return Err("the settings probe log leaked image payload data".to_owned());
    }
    // Linux only: `dirs` ignores XDG_CONFIG_HOME on macOS and resolves the
    // config under HOME, which is in the scratch directory as well.
    if cfg!(target_os = "linux") && !scratch.root.join("config/scribe/config.toml").is_file() {
        return Err("the settings probe saved no config under its XDG_CONFIG_HOME".to_owned());
    }
    Ok(())
}

// The golden bytes: every record in `ipc.json` must equal what this build
// encodes, and the fixture's remote protocol version must equal the binary's.
// After an intended wire change, set the fixture's `remote_protocol_version`
// to the new one if it moved, then `scribe-test terminal-image-ipc --dump
// --fixtures <ipc.json> --output <new.json>` writes the records this build
// encodes; copy its `messagepack_hex` map into the fixture.
// Runs on every platform: it is pure encoding, and it is the one probe whose
// answer must not differ between the machines that talk to each other.
// @lat: [[test#Test Harness#In-Process Probes Under cargo test#Golden wire fixture matches the encoder]]
#[test]
fn golden_wire_fixture_matches_the_encoder() {
    passes!(with_fixture_file("terminal-image-ipc", "ipc.json"));
}

// @lat: [[test#Test Harness#In-Process Probes Under cargo test#Every probe passes as its wrapper runs it]]
linux_probe!(accounting, evidence_only("terminal-image-accounting", "accounting.json"));
linux_probe!(client_replay, evidence_only("terminal-image-client-replay", "client-replay.json"));
linux_probe!(client_scene, with_fixture_file("terminal-image-client-scene", "client-scene.json"));
linux_probe!(convergence, evidence_only("terminal-image-convergence", "convergence.json"));
linux_probe!(framing, with_fixture_dir("image-framing", "framing.json"));
linux_probe!(handoff, with_fixture_dir("terminal-image-handoff", "handoff.json"));
linux_probe!(kitty_decode, kitty_decode_probe());
linux_probe!(mutations, evidence_only("terminal-image-mutations", "mutations.json"));
linux_probe!(
    observer_parity,
    evidence_only("terminal-image-observer-parity", "observer-parity.json")
);
linux_probe!(replay, with_fixture_dir("terminal-image-replay", "replay.json"));
linux_probe!(
    replies_sharing,
    with_fixture_dir("terminal-image-replies-sharing", "replies-sharing.json")
);
linux_probe!(scheduler, evidence_only("terminal-image-scheduler", "scheduler.json"));
linux_probe!(
    server_state,
    evidence_only("terminal-image-server-state", "server-state-manifest.json")
);
linux_probe!(settings, settings_probe());
linux_probe!(sixel_decoder, sixel_decoder_probe());
linux_probe!(state_seam, evidence_only("terminal-image-state-seam", "state-seam.json"));
linux_probe!(
    transfer_lifecycle,
    evidence_only("terminal-image-transfer-lifecycle", "transfer-lifecycle.json")
);
