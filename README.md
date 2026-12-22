<p align="center"><img src="dist/scribe-icon-256.png" width="128" /></p>

<h1 align="center">Scribe</h1>

<p align="center">A GPU-accelerated terminal emulator with a client-server architecture and first-class AI awareness.</p>

<p align="center">
  <a href="#license"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License: GPL-3.0-or-later" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.95%2B-orange" alt="Rust: 1.95+" /></a>
</p>

---

## Features

- [Client-Server Architecture](#client-server-architecture)
- [Zero-Downtime Upgrades](#zero-downtime-upgrades)
- [AI / LLM Process Awareness](#ai--llm-process-awareness)
- [Local Agent API](#local-agent-api)
- [Prompt Bar](#prompt-bar)
- [Clipboard Cleanup](#clipboard-cleanup)
- [Cold Restart Restore](#cold-restart-restore)
- [GPU-Accelerated Rendering](#gpu-accelerated-rendering)
- [Shell Integration](#shell-integration)
- [Command Palette](#command-palette)
- [Workspaces](#workspaces)
- [Panes](#panes)
- [Tabs](#tabs)
- [Session Persistence](#session-persistence)
- [Themes](#themes)
- [Configurable Keybindings](#configurable-keybindings)
- [Settings UI](#settings-ui)
- [URL & Path Detection](#url--path-detection)
- [Drag and Drop](#drag-and-drop)
- [Scrollbar](#scrollbar)
- [System Stats](#system-stats)
- [Multi-Window Support](#multi-window-support)
- [IPC Security](#ipc-security)

## Why Scribe?

Crash your terminal, lose every shell. Update it, same story. Scribe splits the terminal into a headless server that owns your sessions and a GPU client that connects on demand — so your shells, tunnels, and builds are never at risk.

- **Unkillable sessions** — close the lid, crash the client, come back days later. Your scrollback and cursor are exactly where you left them.
- **AI agent awareness** — Scribe tracks your agent's state, active tool, model, and context usage in real time. A prompt bar tracks your conversation and shows context fill on the right. Copied text is auto-cleaned of hard wraps and indentation artifacts. No window-switching needed.
- **Zero-downtime upgrades** — the running server hands PTY file descriptors to the new binary. Your shells don't notice.
- **GPU rendering** — wgpu-powered (Vulkan / Metal / OpenGL ES), single draw call, smooth at any pane count or DPI.
- **Cold restart recovery** — if the server crashes, layout, tabs, pane splits, and AI conversation IDs are restored on next launch.

## Quick Start

### Prerequisites

- Rust 1.95.0 or newer.
- Linux (Debian/Ubuntu):
  ```bash
  sudo apt install clang libfontconfig-dev libssl-dev libvulkan1 \
    libwayland-dev libx11-xcb-dev libxkbcommon-x11-dev libzstd-dev
  ```
  The client needs a Vulkan ICD at runtime; `mesa-vulkan-drivers` supplies
  Lavapipe when no hardware driver is available.
- macOS: Xcode Command Line Tools

Debug builds optimize GPUI at `opt-level = 3` so local client iteration stays
responsive. This package-specific setting does not change optimization for
Scribe's own debug code.

### Build from source

```bash
git clone https://github.com/scribe-terminal/scribe
cd scribe
just build-release
```

Use `just build` for a debug build, `just check` for a quicker type check, and
`just ready` for the formatter, lints, and workspace tests.

### Run

```bash
just server &   # start the PTY server
just client     # launch the GPU client
```

### Install on Linux (Debian/Ubuntu)

```bash
just install    # builds, packages .deb, and installs
```

Scribe keeps the desktop's native terminal window frame. On GNOME/Ubuntu
Wayland, which does not offer native Wayland decorations, it automatically uses
XWayland after verifying the window manager. No launcher override is needed.
Wayland compositors advertising native decorations keep the Wayland backend.
If neither native-frame path is available, startup reports how to enable one
rather than opening a window without controls. Settings has its own designed
client-side frame and is unchanged.

### Install on macOS

```bash
just dmg        # builds the GPUI .app bundle and .dmg installer
```

Release tags build signed, notarized DMGs for Apple Silicon and Intel Macs.

### Upgrade rollback

If a Debian upgrade needs to be rolled back for a reason other than a missing
Vulkan runtime, reinstall a prior release with `apt install scribe=<version>`.
Pin that version until the regression is resolved. The installer separately
restores the previous client automatically when its Vulkan probe fails.

## Configuration

Scribe reads its configuration from `~/.config/scribe/config.toml`. Both the server and client share the same config file.

```toml
[appearance]
font = "JetBrains Mono"
font_size = 14.0
theme = "catppuccin-mocha"
opacity = 1.0
cursor_shape = "block"

[terminal]
scrollback_lines = 10000
copy_on_select = true
focus_follows_mouse = false
claude_code_integration = true
pi_integration = true
keyboard_protocol_enhanced = true

[terminal.images]
enabled = true

[workspaces]
roots = ["~/work", "~/projects"]
```

Open the graphical settings editor with `Ctrl+,` to modify configuration without editing the file directly.

JetBrains Mono's regular, bold, italic and bold-italic faces are bundled in the
client; no font installation or runtime download is needed. An unavailable
configured font falls back to the bundled face without changing your saved
configuration.

`terminal.focus_follows_mouse` defaults to `false`, keeping click-to-focus.
Turn on the Terminal page's **Focus follows mouse** toggle to let button-free
pointer motion into a different painted pane move terminal focus there without
raising the window or sending mouse input to the application. Changes apply to
running windows.

### Terminal images

`[terminal.images] enabled` is the master switch for inline terminal graphics,
shown in the settings editor as the **Terminal images** toggle on the Terminal
page. It is on by default, and clearing it is the only way to turn terminal
graphics off — there is no separate opt-in and no environment variable.

With it on, Scribe renders images that applications such as Yazi, Chafa, and
gnuplot send inline over the Kitty graphics protocol or Sixel, including over an
SSH session. Only image data sent directly over the terminal is accepted —
Scribe never opens a file, a shared-memory segment, or a URL on an
application's behalf, and every transfer is bounded before it is decoded or
uploaded to the GPU. Image data stays in memory: it is never written to a log,
a crash report, a cache, or this configuration file. Rendering inside tmux, GNU
screen, or Zellij is not supported and depends entirely on the multiplexer's own
passthrough behaviour.

Turn it off to disable terminal graphics completely. Scribe stops advertising
image support to applications, releases the image data it is holding, and
applies the change to running sessions immediately — no restart is needed. Text
output, scrollback, and each application's own text-only fallback are
unaffected. Turning it back on lets new sessions use images again; images that
were already on screen do not come back, and a Scribe window that was started
while the switch was off picks images back up the next time it connects.

When Scribe refuses an image it shows a short one-line notice in the pane
explaining the category of the problem — for example that the image was too
large, that the format is unsupported, or that terminal images are turned off.
The notice never contains any data from the application, so it is safe to quote
verbatim in a bug report.

## Keyboard Shortcuts

### Panes

| Action | Default Shortcut |
|--------|-----------------|
| Split vertical | `Ctrl+Shift+\` |
| Split horizontal | `Ctrl+Shift+-` |
| Close pane | `Ctrl+Shift+W` |
| Cycle focus | `Ctrl+Tab` |
| Focus direction | `Ctrl+Alt+Arrow` |

### Workspaces

| Action | Default Shortcut |
|--------|-----------------|
| Split workspace vertical | `Ctrl+Alt+\` |
| Split workspace horizontal | `Ctrl+Alt+-` |
| Cycle workspace | `Ctrl+Alt+Tab` |

### Tabs

| Action | Default Shortcut |
|--------|-----------------|
| New tab | `Ctrl+Shift+T` |
| New Pi tab | `Ctrl+Alt+Z` |
| Suspend foreground job | `Ctrl+Z` (silently suppressed in Scribe-launched AI tabs unless configured as an action) |
| Close tab | `Ctrl+Shift+Q` |
| Next/Previous tab | `Ctrl+PageDown/Up` |
| Select tab 1-9 | `Ctrl+1-9` |

### General

| Action | Default Shortcut |
|--------|-----------------|
| Copy | `Ctrl+Shift+C` |
| Paste | `Ctrl+Shift+V` |
| Zoom in/out/reset | `Ctrl+=/-/0` |
| Settings | `Ctrl+,` |
| New window | `Ctrl+Shift+N` |
| Jump to last failed command | `Ctrl+Shift+B` |

All keybindings are fully configurable in `config.toml` under `[keybindings]`.

## Feature Details

### Client-Server Architecture

Scribe separates the terminal into two processes: `scribe-server` manages PTY sessions, and `scribe-client` provides the GPU-rendered UI. They communicate over a Unix domain socket (`/run/user/{uid}/scribe/server.sock`) using length-prefixed msgpack serialization. The server runs as a systemd user service. Clients are stateless and replaceable — crash one, start another, and reattach to your sessions instantly.

### Zero-Downtime Upgrades

When a new server binary is available, the running server hands off all PTY file descriptors and serialized session state to the new process via `SCM_RIGHTS` on a dedicated handoff socket (`/run/user/{uid}/scribe/handoff.sock`). The new server reconstructs sessions, workspaces, and pane layouts from the handoff state. Supports up to 256 PTY file descriptors and 16 MiB of serialized state. Triggered via `scribe-server --upgrade`.

### AI / LLM Process Awareness

Scribe tracks Claude Code, Codex, and Pi through the same local structured hook
channel. Shared chrome covers idle/prompt, processing, waiting for input, error,
prompt/task labels, and context usage. Claude Code and Codex can also report
permission waits; Pi exposes no permission lifecycle event, so Scribe never
invents a Pi `PermissionPrompt`. The extension talks only to Scribe's local
Unix socket and makes no network requests.

Bare `Ctrl+Z` is protected only for AI sessions launched or replayed by Scribe.
Configured bindings and modal, editor, overlay and vi owners keep precedence.
Alt, Shift, platform and function modifiers are excluded. Plain/custom sessions
and AI started manually in a shell retain native suspend/`fg` job control.
Older peers can lose launch metadata across a downgrade: a fresh client leaves
unknown-origin sessions native unless it independently retained the launch intent.

### Pi integration

`terminal.pi_integration` defaults to `true`. Packages install one marked,
Scribe-owned extension at
`~/.pi/agent/extensions/scribe-ai-integration.ts`; Scribe never edits Pi's
`settings.json` or creates a project-local extension. Setup atomically refreshes
that file when Scribe owns it and refuses regular-file, directory, or symlink
collisions it does not own.

Pi sessions started after installation load the extension automatically. After
repairing the file or re-enabling the setting, open a new Pi tab; an already
running Pi process does not reload extensions. Pi is launch-only: Scribe starts
it in the focused workspace's project root when available, cold restore starts
a fresh Pi process, and there is no resume action, conversation target, or
resume argument.

Disabling Pi integration hides and ignores Pi state but deliberately leaves the
flavor-neutral extension file installed. To roll back completely, set
`terminal.pi_integration = false`, close existing Pi tabs, then remove
`~/.pi/agent/extensions/scribe-ai-integration.ts`. Re-enabling the setting
repairs the managed file; packaged Scribe startup does the same whenever the
setting is enabled. The extension is
inert outside a root Pi process launched by Scribe and suppresses Pi subagents
when `PI_SUBAGENT_CHILD=1`; third-party launchers without an equivalent child
marker cannot be distinguished.

### Local Agent API

A supported, default-off control surface that lets a local AI agent read and
drive Scribe through the `scribe agent` CLI — list windows, workspaces, and
sessions with their AI state (`world`, `siblings`), read another pane's screen
text (`read`), dispatch automation actions (`action`), type into a session
(`write`), and query what the build supports (`capabilities`). Every data
command returns a versioned JSON envelope with typed error codes and documented
exit codes, so agents integrate with no Scribe-specific adapter code, and
`scribe agent skill` generates provider guidance directly from the binary and
the live policy so instructions can never drift from the contract.

Every capability is gated by its own Allow / Prompt / Deny policy and
everything defaults to Deny — the API is inert until you opt in under
Settings → Agent API (or `[agent_api]` in `config.toml`). While an agent uses a
session through the API, that session's tab shows an agent indicator, and every
call leaves a metadata-only audit record. Scribe opens no network connection
for this feature: requests ride the existing local Unix socket. Granting a
capability discloses data to the local agent only — but that agent may forward
what it reads to its own model provider, so granting read access to a
cloud-backed agent is an explicit egress opt-in. The policy constrains
cooperative same-user callers; it is not a sandbox against arbitrary processes
running as your user. Full contract, JSON schemas, policy keys, and trust
notes: [docs/agent-api.md](docs/agent-api.md).

### Prompt Bar

A per-pane bar that tracks AI prompts at the top or bottom of the terminal content. Shows the first and latest prompt with icons, and a prompt count. Click a prompt line to copy it; click the dismiss button to hide the bar until a new conversation starts. Font size, position, and colors are all configurable in settings.

### Clipboard Cleanup

When copying text from a supported AI coding session, Scribe automatically strips common leading whitespace (dedent) and joins hard-wrapped prose lines (unwrap). Structural elements — bullets, headings, code blocks, tables — are preserved. The result is clean, paste-ready text without manual reformatting.

### Cold Restart Restore

If the server crashes, the client restores your full window layout on next launch. Workspace splits, tabs, pane trees, and per-pane launch commands are persisted after every layout change. AI panes also save their `conversation_id`, so resumed sessions can pick up the prior conversation directly.

### Shell Integration

Scribe detects your shell (Bash, Zsh, Fish, Nushell, PowerShell) and injects lightweight startup scripts that emit OSC escape sequences for prompt marks, working directory, and session context. This powers features like the status bar CWD, scrollbar prompt indicators, and remote host display.

### Command Palette

A GPU-rendered fuzzy action picker opened via keybinding. Lists settings, pane/tab/workspace actions, saved profiles, and available updates. Entries execute through the same handlers as keyboard shortcuts, so every command-palette action is also automatable via the CLI.

### GPU-Accelerated Rendering

Built on wgpu with backends for Vulkan, Metal, and OpenGL ES. Text is shaped by cosmic-text with a shared glyph atlas across all panes. All visible panes are rendered in a single instance-buffered draw call per frame. Supports font ligatures, variable font weight, configurable cursor shapes (block/underline/bar), and cursor blink.

### Workspaces

In **Settings → Workspaces**, add the folder that contains your projects. For example, with `~/work` in `workspaces.roots`, tabs in `~/work/api` and `~/work/api/tests` share one colored outline. A tab in `~/work/web` gets its own group in the same strip. Change directories to move a tab between groups. Tabs outside configured roots stay together under **Ungrouped**.

Click a group name to return to its last selected tab. Scroll the strip or search the command palette by project, path, or tab title. **Open workspace folder in new tab…** opens a local directory without splitting the window. Drag tabs to reorder within a group. For a split tab, the original shell sets the group; changing focus between panes does not move the tab.

Drag a workspace label onto another group in the same strip to move all its tabs together. Hold it at either edge to scroll, or press Escape to cancel. You can also use **Move tab group left** or **Move tab group right** in the command palette. The tabs keep their order and your selected tab stays active.

Use workspace splits to keep projects visible side by side. Each region has its own groups and selected tab. Drag a label onto another region's pane to rearrange the entire region, including all its groups.

### Panes

Panes split the active tab's content area using a binary tree layout. Split vertically (side-by-side) or horizontally (top/bottom). Navigate between panes with directional focus (`Ctrl+Alt+Arrow`) or cycle through them with `Ctrl+Tab`. Dividers are draggable for custom sizing.

### Tabs

Each workspace has its own tab bar with independent sessions. Create, close, and switch tabs with keyboard shortcuts. Direct tab selection via `Ctrl+1` through `Ctrl+9`. Tabs display the session title derived from OSC 0/2 escape sequences.

### Session Persistence

Sessions are owned by the server and survive client disconnects. The PTY reader task continues feeding the terminal state even when no client is attached. On reconnect, the client sends `AttachSessions` and receives a `ScreenSnapshot` — a full ANSI-encoded dump of the visible terminal content. Scrollback, cursor position, and all terminal state are preserved.

### Themes

Ships with 5 curated presets (Minimal Dark, Tokyo Night, Catppuccin Mocha, Dracula, Solarized Dark) plus 187 community presets imported from popular terminal color schemes. Themes control both terminal ANSI colors and UI chrome (tab bar, status bar, dividers, accent colors). Custom themes can be defined inline in `config.toml` or loaded from external `.toml` files.

### Configurable Keybindings

Every keyboard shortcut is configurable in `config.toml` under `[keybindings]`. Each action supports up to 5 alternative key combinations. Accepts both single strings and arrays: `close_pane = "ctrl+shift+w"` or `close_pane = ["ctrl+shift+w", "ctrl+w"]`. Over 30 bindable actions covering panes, workspaces, tabs, clipboard, zoom, and terminal navigation.

### Settings UI

The GPUI settings window opens with `Ctrl+,` or `scribe-client --settings`.
Changes apply live without restarting and cover appearance, terminal behavior,
keybindings, and workspace configuration.

### URL & Path Detection

Ctrl+click (Cmd+click on macOS) opens URLs (http, https, ftp, file) and file-system paths detected in terminal output. File paths with a `:N` line-number suffix open in VS Code at that line. Relative paths resolve against the pane's working directory. Only the hovered span is underlined, and the pointer cursor appears while Ctrl is held.

OSC 8 explicit hyperlinks emitted by tools like `ls --hyperlink=auto`, `git`, GCC/Clang, and modern build systems are honoured: Ctrl+click opens the URI the tool emitted (not a heuristic guess of the displayed text), hovering a hyperlinked cell shows the real URI in a tooltip, and the right-click menu adds a "Copy hyperlink address" item alongside "Open URL". URIs with disallowed schemes (`javascript:`, `data:`, etc.) require explicit confirmation before opening.

### Drag and Drop

Drop files or directories onto a pane to insert their paths into the shell. Paths are quoted for the session's actual shell (POSIX, Fish, PowerShell, or Nushell) with a trailing space.

### Scrollbar

macOS-style overlay scrollbar that fades in on scroll activity and fades out after 1.5 seconds of inactivity. Supports click-to-jump and drag-to-scroll. Minimal visual footprint with smooth opacity transitions (0.3s fade duration).

### System Stats

CPU, memory, GPU, and network sparklines in the status bar, refreshed every 2 seconds. GPU detection reads AMD sysfs or NVIDIA sysfs/nvidia-smi on Linux. Individually toggleable in settings.

### Multi-Window Support

Open additional terminal windows with `Ctrl+Shift+N`. Each window connects independently to the server. The server tracks window ownership for session management. Windows share the same session pool — a session can be moved between windows.

### IPC Security

Both the main IPC socket and the handoff socket verify the connecting peer's UID via `SO_PEERCRED`. Connections from different users are rejected. Socket directories are created with `0700` permissions. All sockets are located under `/run/user/{uid}/scribe/`.

## Architecture

```
crates/
├── scribe-common     # Shared types: protocol, config, themes, IDs
├── scribe-pty        # PTY I/O, OSC interceptor, metadata parser
├── scribe-server     # Session/workspace management, IPC, handoff
├── scribe-client     # GPUI terminal and settings windows
├── scribe-cli        # `scribe` CLI: agent API, automation, headless IPC
└── scribe-test       # E2E test harness with subcommands
```

The client sends `ClientMessage` (key input, resize, session operations) serialized as length-prefixed msgpack over a Unix domain socket. The server responds with `ServerMessage` (PTY output, screen snapshots, metadata changes) using the same framing. Terminal emulation state is managed server-side by `alacritty_terminal`, with a parallel OSC interceptor for AI-specific escape sequences.

## License

Scribe is licensed under the [GNU General Public License, version 3 or
later](LICENSE). See [NOTICE](NOTICE) for project, Zed, and GPUI
attributions.

The phone app (`apps/mobile`) and the core it shares with the desktop
(`crates/scribe-remote-core`) carry one additional permission, the [Scribe
App Store Exception](LICENSE-APP-STORE-EXCEPTION), so that they can be
distributed through app stores whose terms the GPL alone would not allow.
[CONTRIBUTING.md](CONTRIBUTING.md) says how contributions are licensed.
