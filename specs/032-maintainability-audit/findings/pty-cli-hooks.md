# Audit findings: pty-cli-hooks

Part of [the maintainability and stability audit](../audit.md). Each finding was written by one auditor and then independently re-checked by a second reviewer whose job was to refute it; where they disagree, the reviewer's corrections take precedence. Line numbers refer to the tree at the audit's base commit (`872925f`).

## Scope map

crates/scribe-pty (9 modules): AsyncPtyFd/register_owned (the one unsafe allow, sound), OscInterceptor + stateless MetadataParser (OSC 0/1/7/133/1337 -> MetadataEvent) run alongside alacritty's parser, byte-stream filters, and GraphicsFramer (2,454 lines, untouched since 5 Aug). No shared state; the server owns everything.

crates/scribe-cli/src/main.rs: one clap tree (windows / action / profile / agent). Agent commands are one-shot framed AgentRequest exchanges printed as a versioned JSON envelope; `agent skill` renders guidance from the clap tree plus config. Bare `scribe` is an interactive passthrough.

crates/scribe-hook-helper: fail-silent one-shot. argv selectors plus a stdin JSON `Payload` become `HookEvent`, sent over SCRIBE_HOOK_SOCK; also a long-lived mirror-stream bridge for Pi.

dist/: three provider adapters (ai-hook-claude.sh, ai-hook-codex.sh with embedded Python, pi-extension.ts) and five shell integrations (bash, zsh, fish, nu, pwsh). Each shell emits OSC marks and hand-builds env-delta JSON for the helper. Three installers: setup-claude-hooks.sh and setup-codex-hooks.sh (Python heredocs editing ~/.claude/settings.json, ~/.codex/hooks.json and config.toml) and setup-pi-extension.sh (atomic copy). Callers are dist/debian/postinst, crates/scribe-client/src/hook_setup.rs (macOS startup repair) and the justfile.

Contracts are string-typed across Rust, sh, Python, TS, fish, nu and pwsh, and silent by design (FR-007/009). Enforcement is one Rust test scanning literal `--event=`/`--provider=` tokens, fish/nu cargo tests that skip without the interpreter, a manual `just test-install`, a host-only Pi harness, and nightly informational Docker e2e.

## pty-cli-hooks-installer-hook-source-1: setup-claude-hooks.sh ignores the --hook-source flag all three callers pass; the two installers are diverged copy-paste siblings

- **Lane:** stability (contract drift between callers and installer scripts / duplicated source of truth)
- **Reviewer verdict:** Confirmed; value 3/5; effort S; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `dist/setup-claude-hooks.sh:24-32 (no argument handling anywhere in the file)`
- `dist/setup-claude-hooks.sh:125-140 (find_scribe_install_prefix, falls back to /usr/share/scribe)`
- `dist/setup-codex-hooks.sh:19-43 (--hook-source parsed, exported as SCRIBE_INSTALL_PREFIX)`
- `crates/scribe-client/src/hook_setup.rs:55-61 (passes --hook-source to the Claude script)`
- `crates/scribe-client/src/hook_setup.rs:84-105 (claude_needs_setup expects resources_dir paths)`
- `crates/scribe-client/src/hook_setup.rs:134-147 (run_setup_script sets no env)`
- `dist/debian/postinst:1186-1190`
- `justfile:134-135 (setup-claude)`
- `tests/install/postinst-regressions.sh:253-259 (Claude driven by env, Codex by flag)`
- `dist/setup-claude-hooks.sh:36-108 == dist/setup-codex-hooks.sh:58-130 (PYTHON_PRELUDE, scribe_python)`
- `dist/setup-claude-hooks.sh:257-360 == dist/setup-codex-hooks.sh:837-940 (skill install, differs only in skill_path)`

**Evidence**

setup-claude-hooks.sh contains no `$1`, `$@`, `shift` or getopts (grep returns nothing); it honours only the SCRIBE_INSTALL_PREFIX env var. `git log -S hook-source` shows the flag was handled until e968d386 (2026-05-14), which removed it from the Claude script only. postinst, the macOS startup repair and `just setup-claude` still pass `--hook-source <dir>` to both scripts. The only test sets SCRIBE_INSTALL_PREFIX for Claude and the flag for Codex, so it matches each script's quirk instead of the real invocation and has hidden this for 7 months. Not executed here; the reading is unambiguous. Root cause: about 180 lines are duplicated verbatim between the two scripts (prelude, the 6-path prefix list twice per script, the whole skill-install step). Four of the last five commits touching either file touched both in lockstep (2257247e, f737e3d1, 89479417, 19697879); 2257247e made the identical 3-line edit in both.

**Why it matters**

Trigger A: macOS Scribe.app anywhere but /Applications (~/Applications, a renamed bundle, a translocated run from Downloads). The Claude installer finds no probe-list match and registers /usr/share/scribe/ai-hook-claude.sh, which does not exist. claude_needs_setup then never finds the expected Resources path, so every client launch re-runs the installer synchronously and Claude Code runs a missing hook command on every event. Trigger B: `just setup-claude` on a machine without the stable deb registers the same nonexistent path; with the deb it registers the installed copy, not the working tree. Debian stable is unaffected because /usr/share/scribe is the first probe. Maintenance cost: every installer change is made twice by hand, and nothing tests that the copies agree.

**What the auditor ruled out**

lat.md/server.md:1630 documents only that setup-codex-hooks.sh canonicalizes --hook-source; nothing says Claude intentionally ignores it. Searched .beads for hook-source and setup-claude-hooks (0 hits) and specs/017 items 77-80 (atomicity only). Confirmed run_setup_script passes no environment. Checked that Dockerfile.func's /usr/local/share/scribe is in the probe list, so e2e images do not expose the bug.

**Proposed change**

Step 1 (S): give setup-claude-hooks.sh the same `--hook-source DIR` / `--hook-source=DIR` loop as setup-codex-hooks.sh:19-43; change postinst-regressions.sh:253 to call both scripts with `--hook-source` exactly as postinst does; add one case with a prefix outside the probe list asserting the registered command path. Step 2 (M): move the shared parts into one sourced file `dist/setup-hooks-common.sh` holding the arg loop, PYTHON_PRELUDE, scribe_python, find_scribe_install_prefix, find_scribe_cli and `install_agent_skill <skill_path>`; both scripts source it from their own directory. The new asset must be listed in crates/scribe-server/Cargo.toml (stable and dev asset lists), dist/macos/build-dmg.sh, docker/Dockerfile.func and tests/install/dev-package-smoke.sh.

**Pinned by**

Existing: tests/install/postinst-regressions.sh 'Claude and Codex install unmatched trusted SessionEnd hooks' and the 'agent skill installs fresh, idempotently' loop. Needed: a case invoking setup-claude-hooks.sh with only --hook-source pointing at a temp prefix and asserting settings.json names that prefix.

**Enables / depends on**

Step 2 gives the Codex TOML fixture work (pty-cli-hooks-codex-toml-3) a single place for shared helpers; pty-cli-hooks-script-gates-4 would have caught this.

**Reviewer: what was re-checked**

Re-read dist/setup-claude-hooks.sh end to end (363 lines): there is no argument handling at all, and the prefix comes only from SCRIBE_INSTALL_PREFIX or the six-path probe list, falling back to /usr/share/scribe (:125-140, repeated at :267-280). `git show e968d386 -- dist/setup-claude-hooks.sh` shows that commit deleting the `--hook-source` loop and the usage line. All three callers still pass the flag: dist/debian/postinst:1188,1190; crates/scribe-client/src/hook_setup.rs:56-60 via run_setup_script (:143-147, no `.env`); justfile:135. setup-codex-hooks.sh:19-43 parses the flag and exports SCRIBE_INSTALL_PREFIX. tests/install/postinst-regressions.sh:253-259 drives Claude by env and Codex by flag, so the test mirrors each script's quirk instead of the real call. The macOS trigger holds: for a bundle outside /Applications, claude_needs_setup (hook_setup.rs:84-105) expects the Resources path, the script registers /usr/share/scribe/ai-hook-claude.sh, and the repair runs again on every launch. It is synchronous in main before the window opens (crates/scribe-client/src/main.rs:17319). Duplication verified with diff: prelude lines 36-108 vs 58-130 are byte-identical; skill step 257-360 vs 837-940 differs in exactly one line (skill_path). No intent found: lat.md/server.md:1630 only says the Codex script canonicalizes --hook-source; nothing in .beads/interactions.jsonl or specs/017 items 77-80.

**Reviewer: corrections**

Co-change is stronger than stated: all five of the Claude script's last five commits (2257247e, f737e3d1, 338db183, 89479417, 19697879) also touched the Codex script; only c8861ed7 touched Codex alone. Debian stable is unaffected only because /usr/share/scribe is the first probe; the dev package skips hook setup (AUTO_SETUP_HOOKS). The macOS exposure is limited to stable bundles outside /Applications, since repair returns early for dev (hook_setup.rs:43).

**Reviewer: assessment of the proposal**

Step 1 is right and small: copy the Codex arg loop into the Claude script, make the test call both scripts with --hook-source only, and add a case with a prefix outside the probe list. Step 2 (a sourced dist/setup-hooks-common.sh) adds a new failure mode. Both scripts run under `set -euo pipefail`, so missing the new asset in any packaging list (two lists in crates/scribe-server/Cargo.toml, the cp and chmod lists in dist/macos/build-dmg.sh:96-107, docker/Dockerfile.func:57-67, tests/install/dev-package-smoke.sh:145-149) turns every install into a hard failure at `source`. A smaller alternative gets most of the payoff: keep two files and add a drift check to postinst-regressions.sh asserting the PYTHON_PRELUDE and skill-install heredocs are identical apart from skill_path. Do Step 2 only if a third installer needs the helpers.

## pty-cli-hooks-env-capture-2: Exported-env capture is re-implemented in five shell languages although the hook helper already inherits that environment

- **Lane:** maintainability (change amplification / hand-mirrored logic across languages)
- **Reviewer verdict:** Partially confirmed; value 3/5; effort L; regression risk medium
- **Auditor scores:** Interest 4/5, Exposure 3/5, confidence 3/5; effort L; risk medium; behaviour-preserving: no

**Locations**

- `dist/shell-integration/bash/scribe.bash:234-259 (__scribe_json_escape)`
- `dist/shell-integration/bash/scribe.bash:266-385 (snapshot, build, diff, emit, baseline)`
- `dist/shell-integration/zsh/scribe.zsh:191-215 (__scribe_json_escape; command substitution per character at :205-207)`
- `dist/shell-integration/zsh/scribe.zsh:223-332`
- `dist/shell-integration/fish/vendor_conf.d/scribe.fish:211-242 (__scribe_json_escape; comment admits raw C0 controls pass through)`
- `dist/shell-integration/fish/vendor_conf.d/scribe.fish:253-352`
- `dist/shell-integration/nushell/vendor/autoload/scribe.nu:193-223 (__scribe-json-escape; comment at :204-208)`
- `dist/shell-integration/nushell/vendor/autoload/scribe.nu:229-314 and :360-393`
- `dist/shell-integration/powershell/scribe.ps1:188-286`
- `crates/scribe-hook-helper/src/main.rs:315-337 (read_payload drops the whole document on a JSON error)`
- `crates/scribe-hook-helper/src/main.rs:398-419 (EnvDelta)`
- crates/scribe-server/src/env_store/delta.rs:32-73 (EXCLUSION_SET already holds `_`, SHLVL, XDG_DATA_DIRS, SCRIBE_*)
- `crates/scribe-server/src/env_store/delta.rs:131-174 (compute_against_baseline, #[cfg(test)] only)`
- `crates/scribe-common/src/hook.rs:136-146 (EnvChanged)`
- `crates/scribe-server/src/shell_integration.rs:420-427`

**Evidence**

Each of the 5 scripts hand-writes a JSON string escaper (pwsh uses ConvertTo-Json), an env snapshot, a diff and payload assembly: about 600 lines in 5 languages. Since July the five files have 39 commits, 23 of them fixes (fish 11/6, zsh 8/5, nu 8/5, ps1 6/4, bash 6/3 per churn.txt and fix-density.txt). Fixes of this class: e0139027 (fish empty and list values collapsed the payload), 4d6af459 (fish PATH separator), 9992f2fb (fish SHLVL false removals), 269e2236 (nu emit), d92c0578 (fish/nu O(N^2) diff), 35ec2f7b (nu XDG_DATA_DIRS in baseline), and 017 items 33-35, 43-45, 72. The copies still disagree. fish passes raw control characters such as ESC and its own comment (scribe.fish:211-217) accepts that the helper then drops the payload; the nu comment (scribe.nu:204-208) says such values do occur and escapes them. So a fish session exporting any value containing ESC loses its baseline and every delta carrying it, silently. zsh runs `$(printf ...)` for every ordinary character of every emitted value (scribe.zsh:205); bash uses fork-free `printf -v` (scribe.bash:249). The zsh cost is unmeasured, no zsh on this box. The fish and nu code comments state the goal is to reproduce what a child process receives (scribe.fish:285-292, scribe.nu:225-228). The helper is that child process.

**Why it matters**

Any change to capture semantics (exclusions, encoding, caps, baseline timing, a new shell) is made five times in five quoting models. Only fish has unit coverage, and it skips where fish is absent. The bug class 'shell re-serialisation differs from what a child sees' recurs per shell and is invisible because the helper exits 0 on a bad payload.

**What the auditor ruled out**

specs/006-persist-terminal-env/research.md R1.1 lists the rejected alternatives: OSC snapshot per prompt, /proc/<pid>/environ polling, hybrid. 'Helper reads its own inherited environment' was not considered, and the PR-001 objection (whole env pushed every prompt) does not apply if the shell keeps a cheap changed/unchanged gate. Checked that the server already filters `_`, SHLVL, XDG_DATA_DIRS and SCRIBE_* and already has snapshot-vs-baseline diffing. Checked the wire: framing.rs:60 uses rmp_serde::to_vec_named and hook.rs has no deny_unknown_fields, so an added defaulted field is tolerated by an older server. The feature is off by default (config.rs:1006-1011), which limits user exposure but not maintenance cost.

**Proposed change**

1) Helper: add `--event=env_snapshot [--baseline-ready]`. It builds `added` from `std::env::vars_os()` (lossy UTF-8, drop `_SCRIBE_*` and `__scribe_*`) and sends `HookEventKind::EnvChanged { added, removed: vec![], baseline_ready, snapshot: true }`, where `snapshot` is a new `#[serde(default)] bool`. 2) Server (hook_ingress::handle_env_changed): when `snapshot` is set and not baseline, replace the session delta with `TerminalEnvDelta::compute_against_baseline(snapshot, baseline.vars)`; drop its #[cfg(test)]. 3) Each shell keeps only a one-string change gate (bash `export -p`, zsh `typeset -px`, fish `set -x | string collect`, nu snapshot equality, pwsh joined process env) and on change runs `$SCRIBE_HOOK_HELPER --provider=system --event=env_snapshot </dev/null`. Delete the five escapers, builders and diffs. 4) Keep `env_delta` with stdin payload accepted for shells started before the upgrade. Order: helper and server first (additive), then one shell at a time behind the existing e2e scripts.

**Pinned by**

Existing: delta.rs tests for compute_against_baseline; shell_integration.rs fish tests (fish_env_payload_survives_empty_and_list_values, fish_env_snapshot_joins_path_variables_like_fish_exports) would be rewritten to assert the helper's received environment; tests/e2e/func/ai-shell-env-{bash,zsh,fish}.sh and env-persistence.sh. Needed: a helper unit test building EnvChanged from a controlled environment, and a server test that a snapshot after a baseline yields the same TerminalEnvDelta as the equivalent added/removed events.

**Enables / depends on**

Shrinks the surface the nu/pwsh smoke tests in pty-cli-hooks-script-gates-4 must cover; removes the payload-key mirror for the five shells from pty-cli-hooks-silent-contract-5.

**Reviewer: what was re-checked**

Read the env sections of scribe.bash (:234-385), scribe.zsh (:191-332), scribe.fish (:211-352), scribe.nu (:193-223) and the pwsh ConvertTo-Json path (scribe.ps1:190-237). Each shell hand-writes escape, snapshot, diff and payload assembly. The live defects hold. Fish escapes only the short controls and its comment accepts that other C0 bytes fail (:211-217); the helper parses with strict serde_json and drops the whole document (crates/scribe-hook-helper/src/main.rs:335-336); with no baseline the server drops every later delta (hook_ingress.rs:327-331). So one exported value containing ESC (for example a LESS_TERMCAP_* export) silently disables env persistence for that fish session. The nu comment (:204-208) says such values do occur and escapes them. Zsh forks once per ordinary character via `hex=$(printf '%d' "'$c")`, while bash uses `printf -v`. The receipt commits all exist with the stated subjects. specs/006-persist-terminal-env/research.md R1.1 rejects OSC snapshots, /proc polling and a hybrid; it does not consider the helper reading its own environment. Server facts check out: EXCLUSION_SET (delta.rs:32-73) and compute_against_baseline behind #[cfg(test)] (delta.rs:133-174).

**Reviewer: corrections**

The '39 commits, 23 fixes' figure is a per-file sum. Distinct commits touching dist/shell-integration since July are 16; 13 of them fall in the Jul 29-Aug 7 triage burst and only one (9992f2fb, Sep 9) is later, so exposure is nearer 2 than 3. The wire claim is wrong in substance: an older running server would decode a `snapshot: true` EnvChanged, ignore the flag, and fold the full environment as `added` with no removals (hook_ingress.rs:315-326), polluting the persisted delta. 'Only fish has unit coverage' misses one nu test (shell_integration.rs:588), which also skips silently. Env capture is off by default and gated at spawn by SCRIBE_ENV_PERSIST.

**Reviewer: assessment of the proposal**

The direction is sound: the helper is a child process, so its environment is exactly what the fish and nu comments say they are trying to reproduce, and the server already has the baseline diff. Required changes to the plan: (1) use a new HookEventKind variant rather than a defaulted bool, so an old server fails to decode and drops the event instead of mis-folding it; (2) define server behaviour for a snapshot that arrives before any baseline; (3) the helper needs lossy UTF-8 and the same name filter the restore renderer applies (is_assignable_env_name, session_manager.rs:2427), because bash exports functions as BASH_FUNC_x%% entries that `compgen -e` never listed. Five per-shell change gates remain, and none of it can be verified without all five interpreters; nu and pwsh are in no CI image. Given the scripts have been quiet since early August, the L rewrite is hard to justify now. Two S fixes remove the live defects: port nu's \u00XX fallback to fish's escaper, and replace the zsh per-character fork with `printf -v hex` or `(( hex = #c ))`. Keep the helper-snapshot design for the next time capture semantics must change.

## pty-cli-hooks-codex-toml-3: Codex installer edits ~/.codex/config.toml by line matching; one legal TOML spelling yields a duplicate [features] table, and the inline-hooks branch that deletes hooks.json has no automated test

- **Lane:** stability (installer scripts editing user TOML with text processing)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 2/5, confidence 4/5; effort M; risk low; behaviour-preserving: no

**Locations**

- `dist/setup-codex-hooks.sh:149-191 (enable_hooks_feature)`
- `dist/setup-codex-hooks.sh:330-395 (hook_group_header, any_section_header, strip_scribe_inline_hooks)`
- `dist/setup-codex-hooks.sh:449-529 (parse_toml_scalar, strip_toml_comment, parse_inline_hooks)`
- `dist/setup-codex-hooks.sh:532-573 (normalized_command_hook, command_hook_trusted_hash: a mirror of Codex's private trust hash)`
- `dist/setup-codex-hooks.sh:762-800 (inline branch; os.remove(hooks_path) at :792)`
- `tests/install/postinst-regressions.sh:245-306 (only a fresh ~/.codex, hooks.json shape)`
- `specs/017-audit-findings-triage/baselines.md:233-246 (both shapes verified once by a manual rig)`

**Evidence**

About 630 lines of Python inside a bash heredoc implement a line-oriented TOML reader and writer. `enable_hooks_feature` finds the table with `line.strip() == "[features]"` (line 156). A header written `[features] # comment` or `[ features ]`, both legal TOML, is not found, so lines 164-171 append a second `[features]` table. That is invalid TOML, so Codex can no longer load its config, and each later run appends another copy. Section ends are detected without stripping (line 159), so a following header with trailing whitespace or a comment is missed. The inline branch rewrites user hooks from hooks.json into TOML via `toml_value` and then deletes hooks.json; anything in hooks.json outside the top-level `hooks` key is dropped. The only automated test covers a fresh directory in the hooks.json shape; the inline shape was verified once by hand. The script also recomputes Codex's `trusted_hash` (default timeout 600, async False, key `<path>:<event>:<group>:<hook>`); nothing detects a Codex release that changes that canonical form, which would leave Scribe's hooks untrusted. History: 4 of 6 commits since July are fixes (fix-density.txt).

**Why it matters**

Trigger: `apt upgrade scribe` runs postinst, which runs this script as the user (postinst:1196-1209); macOS startup repair does the same. Writes are atomic, so the file is never truncated, but a semantically invalid result is written atomically. Trust-index arithmetic (count_inline_groups, base indices) is positional and only exercised by hand.

**What the auditor ruled out**

Read specs/017 items 77-80 and US9: they cover atomic and minimal writes, not parse correctness or the inline branch. baselines.md records the manual two-shape rig, which confirms the absence of an automated one. Searched tests/, docker/ and crates/ for `[[hooks.`, `hooks.state`, `trusted_hash`: only the single assertion at postinst-regressions.sh:296-299. .beads has no entry for setup-codex-hooks or trusted_hash. The stdlib has no TOML writer, which explains the text approach; `tomllib` (3.11+) can still validate.

**Proposed change**

1) Parse-back guard before the write: where `tomllib` imports, `tomllib.loads(config_text)` must succeed and the parsed document must contain `features.hooks == True` and every command in SCRIBE_HOOKS; otherwise print a diagnostic, write nothing, exit non-zero. 2) Make header matching comment- and whitespace-tolerant by routing enable_hooks_feature through strip_toml_comment and one shared `section_name(line)` helper used by hook_group_header and any_section_header. 3) Golden fixtures under tests/install/fixtures/codex/ (fresh; hooks.json with a trusted third-party Stop hook; inline hooks; pre-consolidation Scribe registration; `[features] # comment`), each run twice by postinst-regressions.sh and compared with expected config.toml / hooks.json, the second run asserting unchanged inode and mtime.

**Pinned by**

Existing: postinst-regressions.sh 'Claude and Codex install unmatched trusted SessionEnd hooks'. Needed: the five golden fixtures above; the `[features] # comment` fixture fails today.

**Enables / depends on**

Needs pty-cli-hooks-script-gates-4 so the fixtures actually run in a gate.

**Reviewer: what was re-checked**

Read dist/setup-codex-hooks.sh:136-827. enable_hooks_feature matches the table with `line.strip() == "[features]"` (:156) and otherwise appends a new `[features]` table (:164-171). So `[features] # comment` or `[ features ]` produces a duplicate table, which is invalid TOML, written atomically. The section end test at :159 uses unstripped startswith/endswith. The inline branch rewrites hooks.json entries through toml_value and then calls os.remove(hooks_path) (:790-792), carrying over only the top-level `hooks` key (:765). The trust hash mirror is at :532-552 with defaults timeout 600 and async False. Test coverage is as stated: the only automated assertions are tests/install/postinst-regressions.sh:245-306 (fresh ~/.codex, hooks.json shape, one trust block); a grep for `[[hooks.`, `hooks.state` and `trusted_hash` across tests/, docker/ and crates/ finds nothing else. specs/017-audit-findings-triage/baselines.md:235-246 records the two-shape migration as a one-off manual rig. specs/017 items 77-80 cover atomic and minimal writes only.

**Reviewer: corrections**

'Each later run appends another copy' is wrong: on the second run the appended bare `[features]` line matches at :156, so exactly one duplicate is added and later runs are stable (the file stays invalid). Two more spellings hit the same bug: a root-level dotted `features.hooks = true` and an inline `features = { ... }`. The unstripped end test at :159 has a second effect: if the header after [features] carries trailing whitespace or a comment, the features range runs into the next table and the loop at :176-184 rewrites that table's `hooks =` key and deletes its `codex_hooks` key. Deleting hooks.json in the inline branch is documented intent (lat.md/server.md:1630); the gap is that it is untested, not that it is accidental.

**Reviewer: assessment of the proposal**

Workable, with three adjustments. (1) The tomllib guard should refuse only when the original text parsed and the output does not, or when the output lacks features.hooks; an unconditional 'must parse' would start failing installs whose config tomllib already rejects. It is also inactive where python3 is older than 3.11 (Ubuntu 22.04 ships 3.10, macOS system python is 3.9), so the fixtures are the real pin. (2) A non-zero exit is invisible in postinst because the call is piped into sed (postinst:1206-1208), and on macOS it makes codex_needs_setup fire on every launch; print the diagnostic and accept that. (3) Routing header matching through strip_toml_comment plus one section_name helper is correct and should also cover the end test at :159 and any_section_header. The five golden fixtures are the highest-value part and need the gate from pty-cli-hooks-script-gates-4 to matter. The trust-hash mirror cannot be pinned without a Codex binary.

## pty-cli-hooks-script-gates-4: Regression tests for the dist/ script surface run in no gate, which is why this area keeps shipping whole-script failures

- **Lane:** maintainability (testability of scripts / test-suite gating)
- **Reviewer verdict:** Confirmed; value 4/5; effort M; regression risk low
- **Auditor scores:** Interest 3/5, Exposure 4/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- `.github/workflows/quality.yml:90-113 (installs no fish/zsh/nu; runs only just clippy and just test)`
- `justfile:61-72 (ready does not include test-install)`
- `justfile:110-111 (test-install)`
- `justfile:262-270 (e2e-pi-extension-harness, host-only)`
- `crates/scribe-server/src/shell_integration.rs:329-335 (record_fish_emits returns None without fish)`
- `crates/scribe-server/src/shell_integration.rs:442-446 (test returns early)`
- `tests/install/postinst-regressions.sh:246 and :343-345 (SKIP without python3)`
- `docker/Dockerfile.func:17,32 (fish and zsh only)`
- `.github/workflows/e2e.yml:113-116 (PR-blocking set)`
- `.github/workflows/e2e.yml:141-148 (nightly, continue-on-error)`

**Evidence**

`just test-install`, the only test of the three installers, is referenced by no workflow, not by `just ready`, and not by pre-commit (grep over .github, .pre-commit-config.yaml and the justfile). The fish payload tests added for e0139027 and 4d6af459 skip silently when fish is absent, and CI installs none. nu and pwsh are in no Docker image and have no load test. The Pi harness is a manual host recipe. PR-blocking e2e is smoke, session-exit-status, cli-smoke and workspace-transfer: none touch hooks or shell integration. Receipts: 269e2236 (scribe.nu did not load on nu 0.114), 034119cf (scribe.ps1 aborted every prompt by assigning $host), 2328cf6c (all five shells passed a rejected --event token, feature dead end to end), and the 7-month-old --hook-source regression in finding 1. Churn since July: shell-integration 39 commits, pi-extension.ts 12, postinst 10, setup-codex-hooks.sh 6, with 23, 5, 6 and 4 fix commits.

**Why it matters**

A change to any dist/ script merges with green CI regardless of whether the script still loads. Defects surface on user machines, on package upgrade or first prompt, and silently, because the contract is exit 0 with no output.

**What the auditor ruled out**

CLAUDE.md lists `just test-install` under packaging regressions and states which e2e scripts block PRs; it does not claim installer or shell coverage in CI, so this is a gap rather than a contradiction of documented intent. Checked `just ready` and both workflows line by line. lat.md/test.md:2710 notes other intentionally unexercised surfaces, not these.

**Proposed change**

Add a Linux job `script-contracts` to quality.yml: apt-install fish and zsh, run `just test-install`, then run the two shell_integration tests with `SCRIBE_REQUIRE_SHELLS=fish` set. Make `record_fish_emits` (and the nu equivalent) fail instead of returning None when the interpreter is named in SCRIBE_REQUIRE_SHELLS. Add `just test-install` to `just ready`. Add `tests/install/shell-load-smoke.sh`: for each of bash, zsh, fish, nu, pwsh that is present (required ones named by the same env var), source the integration under TERM_PROGRAM=Scribe with a recording helper and assert exit 0, an OSC 133;A on stdout, and one baseline helper call whose stdin parses as JSON. Run `node tests/e2e/func/pi-extension-harness.mjs` in the same job.

**Pinned by**

No production behavior changes. The new job is the pin; shell-load-smoke.sh would have failed on 269e2236, 034119cf and 2328cf6c.

**Enables / depends on**

Prerequisite for the fixtures and tests proposed in findings 1, 3 and 5 to have any effect.

**Reviewer: what was re-checked**

Read .github/workflows/quality.yml:80-113: the job apt-installs build libraries only (no fish, zsh or nu) and runs `just clippy` and `just test`. justfile:63-70: `ready` has no test-install. A grep for test-install, postinst-regressions and pi-extension-harness over .github, .pre-commit-config.yaml and the justfile finds only the recipes themselves (justfile:110-115, 269-279); release.yml has no hit. crates/scribe-server/src/shell_integration.rs:329-335 returns None without fish and the tests return early (:442-446); the nu test does the same (:588-594). docker/Dockerfile.func installs fish and zsh only. .github/workflows/e2e.yml:111-130 lists the PR-blocking steps, none of which exercise hooks or shell integration; the nightly job is continue-on-error (:148). Receipt commits 269e2236, 034119cf and 2328cf6c exist with the stated subjects, all dated 2026-07-29. CLAUDE.md describes the narrow PR gate and lists `just test-install` as a manual command, so this is a real gap rather than a contradiction of documented intent.

**Reviewer: corrections**

Shell-integration churn is 16 distinct commits since July, not 39 (39 is the per-file sum), and 13 of them are from Jul 29-Aug 7. 'nu has no load test' is imprecise: nu_strips_the_injected_xdg_data_dirs_entry (shell_integration.rs:588) sources the shipped scribe.nu but skips silently without nu. The PR-blocking set also includes visual titlebar, the workspace-drag recipes and the beads-board contracts (e2e.yml:118-130); none are relevant. The nightly suite does contain shell-integration.sh, env-persistence.sh and ai-shell-env-{bash,zsh,fish}.sh, but only as informational runs.

**Reviewer: assessment of the proposal**

The Linux CI job is cheap and correct. Adding `just test-install` to `just ready` is not: postinst-regressions.sh reads /proc (:66, :127-128, :231) and uses sha256sum, so it fails on macOS, where `just ready` is also used. Keep it in the Linux CI job, or guard the recipe on uname. SCRIBE_REQUIRE_SHELLS turning silent skips into failures is a clean, small change, and that half is checkable by cargo test alone. GitHub ubuntu runners ship pwsh, but nu is not in apt and needs a pinned binary download; start with bash, zsh and fish as required, and nu and pwsh as best-effort. The Pi harness needs only node. shell-load-smoke.sh must scrub the environment the way seal_child and scrub_desktop_env do, or it will touch the developer's live Scribe socket (CLAUDE.md singleton-collision note).

## pty-cli-hooks-silent-contract-5: The fail-silent hook/OSC contract is pinned only for literal --event/--provider flags; the Codex and Pi adapters and shell OSC names are outside it, and one dead OSC already ships in five shells

- **Lane:** stability (contract drift between Rust and scripts)
- **Reviewer verdict:** Confirmed; value 3/5; effort M; regression risk low
- **Auditor scores:** Severity 3/5, Likelihood 3/5, confidence 4/5; effort M; risk low; behaviour-preserving: yes

**Locations**

- crates/scribe-hook-helper/src/main.rs:718-797 (shipped_flag_values, literal_values skip any value containing `$`)
- `crates/scribe-hook-helper/src/main.rs:116-129 (Payload: every key optional, unknown keys ignored)`
- `crates/scribe-hook-helper/src/main.rs:423-433 (parse_ai_state)`
- `dist/ai-hook-codex.sh:283-319 (event names and state strings inside the Python plan)`
- `dist/ai-hook-codex.sh:361-369 (--event="$event")`
- `dist/pi-extension.ts:19-27 (EventName union)`
- `dist/pi-extension.ts:1165-1168 (--event=${event})`
- `dist/ai-hook-claude.sh:96-111 (--state= literals, not scanned)`
- `crates/scribe-pty/src/metadata.rs:175-190 (parse_iterm2 accepts only ScribeContext and ScribeAiLaunch)`
- `crates/scribe-pty/src/metadata.rs:33-34 (CodexTaskLabelChanged/Cleared, never constructed)`
- `dist/shell-integration/bash/scribe.bash:126-127`
- `dist/shell-integration/zsh/scribe.zsh:69-70`
- `dist/shell-integration/fish/vendor_conf.d/scribe.fish:85-86`
- `dist/shell-integration/nushell/vendor/autoload/scribe.nu:116`
- `dist/shell-integration/powershell/scribe.ps1:91`

**Evidence**

Every failure on this channel is exit 0 with no output by contract. 2328cf6c showed the cost: all five shells passed `--event=env-delta`, clap rejected it, and env persistence was dead end to end. The pin added then scans literal `--event=` and `--provider=` values only. One day later c8861ed7 moved the Codex adapter's event names into a Python plan replayed as `--event="$event"`, which the scan skips. Pi's `--event=${event}` was never covered. Also unpinned: state strings (Claude 4 literals, Codex 3 in JSON, Pi 5) against parse_ai_state, and payload keys (text, label, last_message, fill_percent, conversation_id, issue_id, added, removed) against `Payload`, where a misspelt key deserialises to None and the event is dropped. Drift that exists today: all five shells emit `OSC 1337;CodexTaskLabelCleared` on every prompt, and parse_iterm2 has ignored it since e968d386. The two matching MetadataEvent variants are only matched (ipc_server.rs:15113 and :15121 per grep), never constructed. The only end-to-end exercise of an adapter against the real helper is nightly tests/e2e/func/codex-subagent-hooks.sh, which is continue-on-error; ai-hook-claude.sh has none.

**Why it matters**

Renaming or adding a HookEventKind, AiState or Payload key compiles and passes CI while an adapter still sends the old spelling. The user sees a stale AI indicator, a missing prompt bar or a dead context meter with no log line anywhere.

**What the auditor ruled out**

Read the test at main.rs:762-797 and confirmed the `$` skip at :746. Confirmed EventKind to HookEventKind is compile-enforced by the exhaustive match in build_kind (main.rs:346-420), so only the script side is loose. metadata.rs test `ai_hook_osc_payloads_are_no_longer_parsed` (FR-022) shows the OSC removal was deliberate, which makes the shell emits leftovers, not intent. specs/017 item 47 dispositions AI-facing silence as by design; this finding keeps the silence and adds a build-time oracle. .beads has no entry for CodexTaskLabelCleared.

**Proposed change**

1) New integration test `crates/scribe-hook-helper/tests/adapters.rs`: bind a UnixListener in a temp dir; for each event name the setup scripts register, run `sh dist/ai-hook-claude.sh <event>` and `sh dist/ai-hook-codex.sh <event>` with SCRIBE_HOOK_HELPER=env!("CARGO_BIN_EXE_scribe-hook-helper"), SCRIBE_HOOK_SOCK, SCRIBE_SESSION_ID and a fixture stdin document; assert the decoded ClientMessage::HookEvent sequence. Require python3 explicitly so the python-less fallback cannot mask a failure. 2) Extend the literal scan to the EventName union and `state: "..."` literals in dist/pi-extension.ts and to `--state=` literals. 3) New scribe-pty test scanning dist/shell-integration for `1337;<Name>` literals and asserting MetadataParser::process_osc returns Some. 4) Delete the CodexTaskLabelCleared emit from the five scripts, and MetadataEvent::CodexTaskLabelChanged / CodexTaskLabelCleared with their two match arms.

**Pinned by**

Existing: shipped_scripts_use_parseable_event_tokens, shipped_scripts_use_known_provider_ids, metadata.rs ai_hook_osc_payloads_are_no_longer_parsed. Needed: adapters.rs and the OSC-literal test above.

**Enables / depends on**

Makes later renames in scribe-common::hook and ai_state safe; runs inside `just test`, so it needs no new CI job.

**Reviewer: what was re-checked**

Read crates/scribe-hook-helper/src/main.rs:718-797: literal_values stops at a quote and drops any value containing `$` (:744-746), and only `event` and `provider` are scanned. dist/ai-hook-codex.sh builds event names and state strings inside the Python plan (:283-319), repeats them in the python-less fallback, and replays them as `--event="$event"` (:361-369). dist/pi-extension.ts has its own EventName union (:19-27) and `--event=${event}` (:1165-1168). dist/ai-hook-claude.sh uses `--state=` literals (:96-111) that no test checks against parse_ai_state (main.rs:423-433). Payload has all-optional keys and ignores unknown ones (:116-129, pinned by payload_ignores_unknown_keys). The dead OSC is real: parse_iterm2 accepts only ScribeContext and ScribeAiLaunch (crates/scribe-pty/src/metadata.rs:175-190), yet all five shells emit `1337;CodexTaskLabelCleared` on every prompt (scribe.bash:127, scribe.zsh:70, scribe.fish:86, scribe.nu:116, scribe.ps1:91). MetadataEvent::CodexTaskLabelChanged and CodexTaskLabelCleared (metadata.rs:33-34) are matched only at ipc_server.rs:15113 and :15121 and constructed nowhere. The pin test was added in 2328cf6c (Jul 29) and c8861ed7 (Jul 30) moved the Codex names out of its reach. No Rust test references ai-hook-codex.sh or ai-hook-claude.sh.

**Reviewer: corrections**

The Claude adapter has four distinct `--state=` values across six call sites. The stale-label clear the dead OSC used to provide is not lost: the server already clears AI state on PromptStart (ipc_server.rs:14382-14402), so deleting the emit removes dead bytes only. tests/e2e/visual/ai-task-label.sh exercises the ServerMessage::CodexTaskLabel* wire variants, which stay; only the two MetadataEvent variants go.

**Reviewer: assessment of the proposal**

Sound, and it separates into two tiers. Cheap and checkable by cargo test: extend shipped_flag_values to `state`; scan the EventName union and state literals in pi-extension.ts; add the scribe-pty test that every `1337;<Name>` literal under dist/shell-integration parses; delete the two MetadataEvent variants and their or-patterns (scribe-pty is consumed only by the server, and the ratchet scripts do not read these files). The adapters.rs integration test is the real oracle for the Codex plan but needs care: sh and python3 must exist on both CI platforms; HOME, XDG_RUNTIME_DIR and XDG_CACHE_HOME must be sandboxed because the Codex adapter writes a memo cache and reads ~/.codex/sessions (ai-hook-codex.sh:138-144, :191); and the listener must accept and drop each connection, since the helper waits for server close up to its 100 ms budget (main.rs:302-306). Removing the emit line from five shell scripts cannot be syntax-checked by cargo test for nu and pwsh, and it changes bytes on the PTY, so the whole finding is not strictly behaviour-preserving.

## pty-cli-hooks-action-table-6: Agent action names and their capability are kept in four unenforced copies beside the one compile-checked mapping

- **Lane:** maintainability (CLI argument surface vs documented agent API / duplicated mapping)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: yes

**Locations**

- `crates/scribe-cli/src/main.rs:366-385 (agent_command_capability, string-keyed)`
- `crates/scribe-cli/src/main.rs:407-419 (unknown path renders 'no capability policy is defined')`
- `crates/scribe-cli/src/main.rs:745-765 (to_automation_action, exhaustive)`
- `crates/scribe-cli/src/main.rs:916-949 (tests check names and the five settings paths only)`
- `crates/scribe-common/src/agent.rs:194-216 (AgentCapability::for_action, exhaustive)`
- `dist/pi-extension.ts:139-155 (AGENT_ACTION_NAMES)`
- `dist/pi-extension.ts:229-232 (destructive actions named in prose)`
- `docs/agent-api.md:307-325 (action table)`
- `docs/agent-api.md:388-392 ('never hand-authored, so it cannot drift')`

**Evidence**

The server gates actions through `AgentCapability::for_action`, an exhaustive match the compiler checks. The CLI's `agent skill` output classifies the same actions through a second table keyed by kebab-case strings with a `_ => None` arm. Pi's tool schema lists the names a third time, the docs a fourth. All four agree today (17 CLI names, 15 in Pi without the two aliases; verified by reading each). No test ties them together: `agent_skill_names_every_clap_subcommand` checks only that names appear, and the policy test checks only that each settings path appears somewhere. This is one of the two places `scribe agent skill` is hand-authored despite the docs claim.

**Why it matters**

Adding an ActionCommand, or moving one between ordinary and destructive, compiles and passes. The generated skill installed into ~/.claude and ~/.codex then says the command is unavailable or cites the wrong settings key, Pi's enum rejects the new name, and the docs table is stale. Exposure is low: the action set changed once since August (FocusSession).

**What the auditor ruled out**

lat.md/client.md:989-1001 describes the generated skill and the Pi tools and does not mention a second mapping. Confirmed docs error codes (10), exit codes and the action table against the CLI line by line: no drift today. .beads has no hit for agent_command_capability.

**Proposed change**

Tests only, in crates/scribe-cli/src/main.rs: (a) `agent_action_capabilities_match_the_server_gate`: for each clap subcommand under `agent action`, build argv with placeholders for its positionals (a fresh UUID for session_id, "x" otherwise), parse to ActionCommand, and assert `agent_command_capability(path) == Some(AgentCapability::for_action(&to_automation_action(cmd)))`. (b) `pi_extension_and_docs_list_every_action`: read dist/pi-extension.ts and docs/agent-api.md via CARGO_MANIFEST_DIR and compare AGENT_ACTION_NAMES and the table's first column with the clap names, allowing the two documented aliases to be absent from Pi.

**Pinned by**

Existing: agent.rs automation_actions_use_their_intended_capability_gate; cli agent_skill_names_every_clap_subcommand. Needed: the two tests above.

**Reviewer: what was re-checked**

Read crates/scribe-cli/src/main.rs:366-385: agent_command_capability is a string-keyed table with `_ => None`, and the None path renders 'no capability policy is defined' (:407-419). to_automation_action (:745-765) and AgentCapability::for_action (crates/scribe-common/src/agent.rs:194-216) are exhaustive matches the compiler checks. Counted 17 action names in the CLI table (3 destructive, 14 ordinary), 15 in AGENT_ACTION_NAMES (dist/pi-extension.ts:139-155, the two ai-tab aliases absent), and 17 rows in docs/agent-api.md:307-325; classifications agree across all of them today. The existing tests check only that names appear (agent_skill_names_every_clap_subcommand, :926-934) and that each settings path appears somewhere (:936-949). A grep for 'no capability policy' and agent_command_capability finds no test that would catch a missing or wrong entry. docs/agent-api.md:388-392 does claim the skill is 'never hand-authored'. Nothing in .beads or lat.md covers this.

**Reviewer: corrections**

None of substance. The server-side for_action call site is crates/scribe-server/src/agent_api/mod.rs:315. Exposure is low, as the auditor says: the action set has changed once since the agent commands landed in August.

**Reviewer: assessment of the proposal**

Works as written and is tests-only. Test (a) is feasible: iterate the clap subcommands under `agent action`, fill positionals from get_positionals() (a UUID for session_id because of parse_session_arg, 'x' otherwise), parse with Cli::try_parse_from, and compare against for_action(&to_automation_action(..)). Test (b) follows the existing precedent of reading dist/ via CARGO_MANIFEST_DIR. The docs parser must take the first backticked token's first word, because the cells carry `<name>` placeholders and '(alias of ...)' notes; the Pi comparison must allow the two aliases to be absent. No production code changes and no ratchet is touched.

## pty-cli-hooks-argv-compat-7: Hook-helper argv value flags kept 'for one release' are still accepted 21 tags later and are used only by e2e scripts

- **Lane:** maintainability (dead weight / compat shim past its sunset)
- **Reviewer verdict:** Confirmed; value 2/5; effort S; regression risk low
- **Auditor scores:** Interest 2/5, Exposure 2/5, confidence 4/5; effort S; risk low; behaviour-preserving: no

**Locations**

- `crates/scribe-hook-helper/src/main.rs:16-19 (comment: accepted for one release)`
- `crates/scribe-hook-helper/src/main.rs:76-95 (--last-message-file, --text, --label, --added-json, --removed-json)`
- `crates/scribe-hook-helper/src/main.rs:357-365 (reads then deletes the path given by --last-message-file)`
- `crates/scribe-hook-helper/src/main.rs:399-417 (argv JSON fallbacks)`
- `crates/scribe-hook-helper/src/main.rs:639-674 (dual-accept tests)`

**Evidence**

25afff32 (2026-07-30) moved value-bearing fields to `--payload-stdin` because argv is world-readable and capped at 128 KiB, and kept the old flags for shells still holding pre-upgrade functions. `git tag --contains 25afff32` lists 21 tags (current v0.3.4). No shipped script under dist/ uses the five flags (grep; the only mentions are comments explaining their removal). Remaining users are e2e scripts (grep hits in tests/e2e/visual/ai-task-label.sh, window-chrome-bands.sh, tab-switching.sh), which therefore exercise the transport the product no longer uses. The fallback doubles each field's resolution path in build_kind and keeps a branch that deletes a caller-named file.

**Why it matters**

Each new value-bearing field invites the question of an argv twin; the tests model the leaky form. Low interest, low exposure: helper main.rs has 8 commits since July.

**What the auditor ruled out**

The sunset condition is in the file's own header. Fixed selectors (--state, --conversation-id, --fill-percent, --baseline-ready) are documented as intentionally on argv (main.rs:10-11) and are not part of this. The Codex adapter's legacy `context` and `tool_processing` event names are a different shim whose condition (an un-rerun installer) can still hold, so they stay.

**Proposed change**

Remove the five flags and their fallbacks from `Cli` and `build_kind`, delete the two dual-accept tests, and switch the e2e callers to `printf '{"label":...}' | helper ... --payload-stdin`.

**Pinned by**

Existing: build_kind_reads_text_label_and_last_message_from_payload, build_kind_env_delta_reads_payload_document; tests/e2e/visual/ai-task-label.sh after migration.

**Reviewer: what was re-checked**

Read crates/scribe-hook-helper/src/main.rs:16-19 ('accepted for one release'), the five flags (:76-95), the --last-message-file branch that reads then removes a caller-named path (:357-365), the argv JSON fallbacks (:399-417) and the dual-accept tests (:639-674). 25afff32 is dated 2026-07-30 and `git tag --contains 25afff32` lists 21 tags through v0.3.4. Under dist/ the flags appear only in comments explaining their removal. The one-release window is also written down in specs/017-audit-findings-triage/spec.md:426-427 and plan.md:221-222, so the sunset is documented and passed.

**Reviewer: corrections**

The remaining callers are five e2e scripts, not three: also tests/e2e/func/ai-context-thresholds.sh and tests/e2e/func/ai-state-indicator.sh. They use only `--text=` (5 occurrences) and `--label=` (2). `--added-json`, `--removed-json` and `--last-message-file` have no caller anywhere in the repo. Two documents still describe the dual-accept and need updating with the removal: specs/003-ai-hook-channel/contracts/helper-cli.md and lat.md/server.md:1626 (then `lat check`).

**Reviewer: assessment of the proposal**

Correct but better done in two steps. Step A: remove the three unused flags, the file read-and-delete branch and the two argv env tests. Nothing calls them, and the compiler plus cargo test cover it. Step B: remove `--text` and `--label` after converting the five e2e scripts. That conversion can only be checked in the Docker func and visual suites, and several of those scripts type the helper command through `scribe-test send` strings, where a `printf ... | helper --payload-stdin` rewrite is quoting-sensitive. The only residual compat risk is a shell kept alive across handoffs since before July 30 with env persistence on; its deltas would drop silently, which is acceptable.

## Examined and found sound

- crates/scribe-pty/src/async_fd.rs register_owned: the single unsafe allow is sound; the OwnedFd is moved into AsyncFd, the SAFETY comment matches, and all production callers (session_manager, child_watch, handoff) go through it.
- AsyncPtyFd poll_read/poll_write: standard readiness loop with clear_ready on WouldBlock; no cancel-safety or busy-loop issue found.
- OscInterceptor running beside alacritty's parser: the double-emit bugs (TitleChanged, Bell) were fixed in 407b6b49 and 3b30840b and the ownership split is documented on the enum variants.
- MetadataParser OSC 7 handling: percent-decode, normalise, then re-check absolute; context fields are sanitised and length-capped.
- crates/scribe-pty/src/graphics_framing.rs: large, but no commits since 2026-08-05; the KittyCommand / KittyCommandControls field duplication (dups.txt 440-456 == 468) is a deliberate projection with no co-change evidence.
- hook-helper EventKind to HookEventKind: exhaustive match in build_kind, so the Rust side is compile-enforced.
- hook-helper try_send waiting for server EOF: documented macOS getpeereid race with a dedicated test; bounded by EMIT_BUDGET.
- hook-helper read_payload: drains stdin before any early exit, bounded at 8 MiB and 5 s; correct for a prompt hook.
- CLI agent envelope and exit codes vs docs/agent-api.md: 10 error codes, exit codes 0/1/2/3, the 3 s handshake and 375 s completion deadlines, and the 17-row action table all match the implementation.
- CLI hand-formatted JSON envelope: each interpolated part goes through serde_json::to_string; no injection or invalid-JSON path.
- AgentCapability::for_action: exhaustive, with a test listing every action.
- dist/setup-pi-extension.sh: marker-guarded, atomic temp+rename, refuses symlinks and foreign files, and has seven regression cases.
- ai-hook-codex.sh transcript handling: realpath plus commonpath containment under ~/.codex/sessions, and subagent payloads are dropped before any emit.
- Installer write atomicity and idempotence (spec 017 items 77-80): implemented via atomic_write_text and write_text_if_changed; not re-reported.
- parse_ai_state duplicating AiState's serde names: six strings with a direct test; too small to matter on its own.

## Not covered

Nothing was executed (read-only; no zsh, fish, nu or pwsh on this machine), so the zsh fork-per-character cost and the fish ESC payload drop in finding 2, and the installer behaviours in findings 1 and 3, are from reading only.

Not read beyond their names: ed3_filter.rs, claude_picker_filter.rs, sync_update_filter.rs, lf_crlf_filter.rs, event_listener.rs. graphics_framing.rs was outlined, not read. In dist/pi-extension.ts I read lines 1-70, 125-365 and 1140-1199 plus a symbol outline; the tab-mirror section (about 520-960) and the lifecycle handlers were not audited. scribe.ps1 lines 1-60, zsh/.zshenv, most of dist/debian/postinst and tests/e2e/func/*.sh bodies were not read. The nu test in shell_integration.rs (around line 588) was not read.

One lead not verified: bare `scribe` with no subcommand (crates/scribe-cli/src/main.rs:673-723) sends CreateSession with a fresh WorkspaceId and exits when stdin closes. I did not trace what the server does with that session afterwards; if it survives, every accidental bare invocation of /usr/bin/scribe leaves a hidden shell. lat.md/test.md:2710 says this path is intentionally unexercised. Whoever audits ipc_server.rs should check it.
