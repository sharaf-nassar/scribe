<p align="center"><img src="dist/scribe-icon-256.png" width="128" /></p>

<h1 align="center">Scribe</h1>

<p align="center">A GPU-accelerated terminal emulator with a client-server architecture and first-class AI awareness.</p>

<p align="center">
  <a href="#license"><img src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue" alt="License: GPL-3.0-or-later" /></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.95%2B-orange" alt="Rust: 1.95+" /></a>
</p>

<p align="center">
  <a href="#features">Features</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#configuration">Configuration</a> ·
  <a href="#keyboard-shortcuts">Keyboard shortcuts</a> ·
  <a href="#feature-guide">Feature guide</a> ·
  <a href="#architecture">Architecture</a>
</p>

---

## Features

Each area links to its part of the [feature guide](#feature-guide), where every feature is a one-line summary that expands for detail.

| Area | What you get |
|------|--------------|
| [Sessions that survive](#sessions-that-survive) | Server-owned sessions, zero-downtime upgrades, restore after a restart or crash, environment persistence |
| [AI agents](#ai-agents) | Live state for Claude Code, Codex, and Pi, AI tabs, prompt bar, split-scroll, notifications, clipboard cleanup, local agent API |
| [Workspaces, tabs, panes, and windows](#workspaces-tabs-panes-and-windows) | Project tab groups, splits, moving tabs between windows, tab mirrors, tab references, window manager |
| [Project tools](#project-tools) | Beads board with a dependency graph, GitHub CI run bar, status bar with system stats |
| [Remote control and phone app](#remote-control-and-phone-app) | Drive another computer's windows over Tailscale or the local network, share a window, Android and iPhone app |
| [Terminal](#terminal) | GPU rendering, inline images, find, vi mode, Smart Selection, prompt jumps, links, paste and clipboard safety |
| [Customization and tooling](#customization-and-tooling) | Settings window, 192 themes, keybindings, command palette, profiles, `scribe` CLI, in-app updates, accessibility |

## Why Scribe?

Crash your terminal, lose every shell. Update it, same story. Scribe splits the terminal into a headless server that owns your sessions and a GPU client that connects on demand, so your shells, tunnels, and builds are never at risk.

- **Unkillable sessions.** Close the lid, crash the client, come back days later. Your scrollback and cursor are exactly where you left them.
- **AI agent awareness.** Scribe tracks your agent's state, active tool, model, and context usage in real time. A prompt bar tracks your conversation and shows context fill on the right. Scribe cleans hard wraps and indentation out of copied text.
- **Zero-downtime upgrades.** The running server hands PTY file descriptors to the new binary. Your shells don't notice.
- **Crash recovery.** If the server dies, the next launch restores your layout, tabs, pane splits, scrollback, and AI conversation IDs.
- **Reachable from your other devices.** Open the same windows from another computer or a phone, over Tailscale or the local network.
- **GPU rendering.** The client is built on GPUI, the UI framework behind Zed, and draws through Vulkan on Linux and Metal on macOS.

## Quick start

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
graphics off. There is no separate opt-in and no environment variable.

With it on, Scribe renders images that applications such as Yazi, Chafa, and
gnuplot send inline over the Kitty graphics protocol or Sixel, including over an
SSH session. Only image data sent directly over the terminal is accepted.
Scribe never opens a file, a shared-memory segment, or a URL on an
application's behalf, and every transfer is bounded before it is decoded or
uploaded to the GPU. Image data stays in memory: it is never written to a log,
a crash report, a cache, or this configuration file. Rendering inside tmux, GNU
screen, or Zellij is not supported and depends entirely on the multiplexer's own
passthrough behaviour.

Turn it off to disable terminal graphics completely. Scribe stops advertising
image support to applications, releases the image data it is holding, and
applies the change to running sessions immediately, with no restart needed. Text
output, scrollback, and each application's own text-only fallback are
unaffected. Turning it back on lets new sessions use images again; images that
were already on screen do not come back, and a Scribe window that was started
while the switch was off picks images back up the next time it connects.

When Scribe refuses an image it shows a short one-line notice in the pane
explaining the category of the problem, for example that the image was too
large, that the format is unsupported, or that terminal images are turned off.
The notice never contains any data from the application, so it is safe to quote
verbatim in a bug report.

## Keyboard shortcuts

These are the Linux defaults. macOS uses Cmd-based equivalents, for example `Cmd+T` for a new tab, `Cmd+D` to split, and `Cmd+F` to find. Settings → Keybindings lists the combos active on your machine and rebinds any of them with a keystroke.

### Panes

| Action | Default Shortcut |
|--------|-----------------|
| Split vertical | `Ctrl+Shift+\` |
| Split horizontal | `Ctrl+Shift+-` |
| Close pane | `Ctrl+Shift+W` |
| Cycle focus | `Ctrl+Tab` |
| Focus direction | `Ctrl+Shift+Alt+Arrow` |
| Equalize splits | `Ctrl+Shift+E` |

### Workspaces

| Action | Default Shortcut |
|--------|-----------------|
| Split workspace vertical | `Ctrl+Alt+\` |
| Split workspace horizontal | `Ctrl+Alt+-` |
| Focus workspace in a direction | `Ctrl+Alt+Arrow` |

### Tabs

| Action | Default Shortcut |
|--------|-----------------|
| New tab | `Ctrl+Shift+T` |
| New Claude tab | `Ctrl+Alt+C` |
| Resume Claude tab | `Ctrl+Alt+R` |
| New Codex tab | `Ctrl+Alt+X` |
| Resume Codex tab | `Ctrl+Alt+E` |
| New Pi tab | `Ctrl+Alt+Z` |
| Suspend foreground job | `Ctrl+Z` (silently suppressed in Scribe-launched AI tabs unless configured as an action) |
| Close tab | `Ctrl+Shift+Q` |
| Next/Previous tab | `Ctrl+PageDown/Up` |
| Select tab 1-9 | `Alt+1-9` |

### Search and navigation

| Action | Default Shortcut |
|--------|-----------------|
| Find in scrollback | `Ctrl+Shift+F` |
| Vi / copy mode | `Ctrl+Shift+Space` |
| Jump to previous/next prompt | `Ctrl+Shift+Z` / `Ctrl+Shift+X` |
| Jump to last failed command | `Ctrl+Shift+B` |
| Scroll a page up/down | `Shift+PageUp/PageDown` |
| Scroll to top/bottom | `Shift+Home/End` |

### General

| Action | Default Shortcut |
|--------|-----------------|
| Command palette | `Ctrl+Shift+P` |
| Copy | `Ctrl+Shift+C` |
| Paste | `Ctrl+Shift+V` |
| Zoom in/out/reset | `Ctrl+=/-/0` |
| Settings | `Ctrl+,` |
| New window | `Ctrl+Shift+N` |

Every action in these tables except vi mode is configurable in `config.toml` under `[keybindings]`. Vi mode uses a fixed chord, and a binding you put on that chord takes precedence.

## Feature guide

Click a line to expand it. Shortcuts quoted here are the Linux defaults.

### Sessions that survive

<details>
<summary><b>Client-server architecture.</b> A headless server owns your shells and the window is a replaceable client.</summary>

Scribe separates the terminal into two processes. `scribe-server` manages PTY sessions, and `scribe-client` provides the GPU-rendered UI. They communicate over a Unix domain socket (`/run/user/{uid}/scribe/server.sock`) using length-prefixed msgpack serialization. The server runs as a systemd user service. Clients are stateless. Crash one, start another, and it reattaches to your sessions.

</details>

<details>
<summary><b>Session persistence.</b> Sessions keep running with no window attached.</summary>

Sessions are owned by the server and survive client disconnects. The PTY reader task continues feeding the terminal state even when no client is attached. On reconnect, the client sends `AttachSessions` and receives a `ScreenSnapshot`, a full ANSI-encoded dump of the visible terminal content. Scrollback, cursor position, and all terminal state are preserved.

</details>

<details>
<summary><b>Zero-downtime upgrades.</b> A new server binary takes over the running shells.</summary>

When a new server binary is available, the running server hands off all PTY file descriptors and serialized session state to the new process via `SCM_RIGHTS` on a dedicated handoff socket (`/run/user/{uid}/scribe/handoff.sock`). The new server reconstructs sessions, workspaces, and pane layouts from the handoff state. Supports up to 256 PTY file descriptors and 16 MiB of serialized state. Triggered via `scribe-server --upgrade`.

</details>

<details>
<summary><b>Restore after a restart or crash.</b> Layout, scrollback, AI conversations, and window placement come back.</summary>

The client saves workspace splits, tabs, pane trees, and per-pane launch commands after every layout change and restores them on the next launch. AI panes also save their `conversation_id`, so a resumed session picks up the prior conversation.

The server checkpoints session contents to disk every 30 seconds while something has changed, and once more on a normal stop. After a crash or a reboot, each restored pane gets its earlier scrollback back. The checkpoint is encrypted with a key held in the OS keystore. If the keystore is unavailable, Scribe skips the checkpoint and never writes plaintext.

Windows return to their monitor and size, to their maximized, minimized, or fullscreen state, and to the font zoom you left them at. On X11 they also return to their virtual desktop.

</details>

<details>
<summary><b>Program resume.</b> A program can tell Scribe how to bring it back, and trusted ones come back.</summary>

Scribe implements the terminal side of the [Program Resume Protocol (OSC 7577)](https://www.superlogical.com/rex/docs/build/program-resume). Each pane gets its own `OSC7577_TOKEN`. A program that knows it, Pi for one, reports the command that resumes it, and after a cold restart Scribe runs that command in the pane instead of starting the program fresh.

A reported command is run later without you typing it, so two checks apply. A report is believed only when it is signed with the pane's token, which text printed by `cat` or a remote host over `ssh` cannot do. A believed command is run only when a rule in `terminal.program_resume.trust` names it. The default rule covers what a Pi started without flags reports:

```toml
[terminal.program_resume]
enabled = true
trust = [
  ["pi", "--session", "*"],
]
```

A rule matches a command with the same number of arguments, each equal to the rule's or covered by `*`, which stands for exactly one argument. Add a rule for every flag combination you start a program with, in the order you type the flags, and keep the default rule when you add your own, because your list replaces it:

```toml
trust = [
  ["pi", "--session", "*"],
  ["pi", "--session", "*", "-t", "read,grep,find,ls"],
  ["pi", "--agent-dir", "/home/you/.pi/work/agent", "--session", "*"],
]
```

A command no rule names comes back as a plain shell, not as the program without its flags: a Pi started with a read-only tool list never returns with every tool. The command runs through your shell after its startup files, each argument is passed as data and never as shell text, and the tab closes when the program exits. Bash, zsh, fish, Nushell, and PowerShell are supported; panes running any other shell get no token. When a program that reported started another one that also did, only the first comes back, since it is expected to bring back what it started. A server running as root keeps the protocol off unless `allow_root = true`.

</details>

<details>
<summary><b>Environment persistence.</b> Opt-in restore of the variables you exported in each shell.</summary>

With `terminal.env_persistence.enabled` on, Scribe records the variables a shell exports and applies them again when that terminal is restored after a cold restart. The recorded values are encrypted on disk with a key in the OS keystore. Turning the setting on first checks that the keystore is reachable. The toggle lives on Settings → Environment and is off by default.

</details>

<details>
<summary><b>IPC security.</b> Only your own user can connect to the server.</summary>

Both the main IPC socket and the handoff socket verify the connecting peer's UID via `SO_PEERCRED`. Connections from different users are rejected. Socket directories are created with `0700` permissions. All sockets are located under `/run/user/{uid}/scribe/`.

</details>

### AI agents

<details>
<summary><b>AI process awareness.</b> Tabs and pane borders show what Claude Code, Codex, and Pi are doing.</summary>

Scribe tracks Claude Code, Codex, and Pi through the same local structured hook
channel. Shared chrome covers idle/prompt, processing, waiting for input,
waiting for background work, error, prompt/task labels, and context usage.
Claude Code and Codex can also report permission waits. Pi exposes no
permission lifecycle event, so Scribe never invents a Pi `PermissionPrompt`.
The extension talks only to Scribe's local Unix socket and makes no network
requests.

Each state has its own tab indicator, pane border, colour, pulse, and timeout
on Settings → AI. A tab shows the session's context usage once it passes the
warn threshold (70% by default) and changes colour again at the danger
threshold (90%).

Bare `Ctrl+Z` is protected only for AI sessions launched or replayed by Scribe.
Configured bindings and modal, editor, overlay and vi owners keep precedence.
Alt, Shift, platform and function modifiers are excluded. Plain/custom sessions
and AI started manually in a shell retain native suspend/`fg` job control.
Older peers can lose launch metadata across a downgrade. A fresh client leaves
unknown-origin sessions native unless it independently retained the launch intent.

</details>

<details>
<summary><b>AI tabs.</b> One shortcut opens or resumes Claude Code, Codex, or Pi.</summary>

`Ctrl+Alt+C` opens a Claude Code tab and `Ctrl+Alt+R` resumes one. `Ctrl+Alt+X` and `Ctrl+Alt+E` do the same for Codex. `Ctrl+Alt+Z` opens a Pi tab, which has no resume action. The command palette has the Claude and Codex rows too, and each provider can be turned off on Settings → AI.

</details>

<details>
<summary><b>Pi integration.</b> A Scribe-owned Pi extension reports Pi's state, with a documented rollback.</summary>

`terminal.pi_integration` defaults to `true`. Packages install one marked,
Scribe-owned extension at
`~/.pi/agent/extensions/scribe-ai-integration.ts`. Scribe never edits Pi's
`settings.json` or creates a project-local extension. Setup atomically refreshes
that file when Scribe owns it and refuses regular-file, directory, or symlink
collisions it does not own.

Pi sessions started after installation load the extension automatically. After
repairing the file or re-enabling the setting, open a new Pi tab. An already
running Pi process does not reload extensions. Scribe starts Pi in the focused
workspace's project root when available. A cold restore reopens the session each Pi pane was running. A current Pi
reports its own resume command, flags included, and Scribe runs it when a
[program resume](#sessions-that-survive) rule trusts it. For a Pi that reports
none, the extension names the session file and the restore is
`pi --session <file>` without the flags it was started with. A Pi started
with `--no-session` restarts fresh. There is no Pi resume shortcut.

Disabling Pi integration hides and ignores Pi state but deliberately leaves the
flavor-neutral extension file installed. To roll back completely, set
`terminal.pi_integration = false`, close existing Pi tabs, then remove
`~/.pi/agent/extensions/scribe-ai-integration.ts`. Re-enabling the setting
repairs the managed file, and packaged Scribe startup does the same whenever the
setting is enabled. The extension is
inert outside a root Pi process launched by Scribe and suppresses Pi subagents
when `PI_SUBAGENT_CHILD=1`. Third-party launchers without an equivalent child
marker cannot be distinguished.

</details>

<details>
<summary><b>Prompt bar.</b> Your first and latest prompt stay visible in each AI pane.</summary>

A per-pane bar that tracks AI prompts at the top or bottom of the terminal content. It shows the first and latest prompt with icons, a prompt count, an elapsed timer for the current turn, and a context meter. Click a prompt line to copy it. Click the dismiss button to hide the bar until a new conversation starts. Font size, position, and colors are all configurable in settings.

</details>

<details>
<summary><b>Split-scroll and jump to bottom.</b> Read earlier output while the live prompt stays in view.</summary>

With `terminal.scroll_pin = true` in `config.toml` (off by default), scrolling up in an AI pane splits the view. The top part shows the scrollback where you scrolled to, and the bottom part keeps the live prompt, so you can type while you read. Pressing Enter or pasting returns to the bottom.

Any pane you have scrolled up, AI or not, shows a jump-to-bottom button.

</details>

<details>
<summary><b>Clipboard cleanup.</b> Text copied from an AI session pastes without hard wraps or indentation.</summary>

When copying text from a supported AI coding session, Scribe strips common leading whitespace (dedent) and joins hard-wrapped prose lines (unwrap). It leaves bullets, headings, code blocks, and tables as they are.

</details>

<details>
<summary><b>Desktop notifications.</b> Get told when an agent finishes or needs you.</summary>

Scribe sends a desktop notification when an AI session stops processing and is ready, waiting for input, or asking for permission. The notification names the workspace and carries your last prompt. Clicking it focuses that session.

By default notifications fire only while the window is unfocused. `[notifications] condition` can also include background tabs of a focused window, or fire always. On Linux, `timeout_mode` picks the desktop's default expiry, a custom number of seconds, or never. On macOS the settings page links to the system Notifications pane instead.

</details>

<details>
<summary><b>Local agent API.</b> A default-off CLI lets a local agent read and drive Scribe.</summary>

A supported, default-off control surface that lets a local AI agent read and
drive Scribe through the `scribe agent` CLI. It lists windows, workspaces, and
sessions with their AI state (`world`, `siblings`), reads another pane's screen
text (`read`), dispatches automation actions (`action`), types into a session
(`write`), and queries what the build supports (`capabilities`). Every data
command returns a versioned JSON envelope with typed error codes and documented
exit codes, so agents integrate with no Scribe-specific adapter code, and
`scribe agent skill` generates provider guidance directly from the binary and
the live policy so instructions can never drift from the contract.

Every capability is gated by its own Allow / Prompt / Deny policy and
everything defaults to Deny. The API is inert until you opt in under
Settings → Agent API (or `[agent_api]` in `config.toml`). While an agent uses a
session through the API, that session's tab shows an agent indicator, and every
call leaves a metadata-only audit record. Scribe opens no network connection
for this feature. Requests ride the existing local Unix socket. Granting a
capability discloses data to the local agent only, but that agent may forward
what it reads to its own model provider, so granting read access to a
cloud-backed agent is an explicit egress opt-in. The policy constrains
cooperative same-user callers. It is not a sandbox against arbitrary processes
running as your user. Full contract, JSON schemas, policy keys, and trust
notes are in [docs/agent-api.md](docs/agent-api.md).

</details>

### Workspaces, tabs, panes, and windows

<details>
<summary><b>Workspaces.</b> Tabs group themselves by project, and regions keep projects side by side.</summary>

In **Settings → Workspaces**, add the folder that contains your projects. For example, with `~/work` in `workspaces.roots`, tabs in `~/work/api` and `~/work/api/tests` share one colored outline. A tab in `~/work/web` gets its own group in the same strip. Change directories to move a tab between groups. Tabs outside configured roots stay together under **Ungrouped**.

Click a group name to return to its last selected tab. Scroll the strip or search the command palette by project, path, or tab title. **Open workspace folder in new tab…** opens a local directory without splitting the window. Drag tabs to reorder within a group. For a split tab, the original shell sets the group, and changing focus between panes does not move the tab.

Drag a workspace label onto another group in the same strip to move all its tabs together. Hold it at either edge to scroll, or press Escape to cancel. You can also use **Move tab group left** or **Move tab group right** in the command palette. The tabs keep their order and your selected tab stays active.

Use workspace splits to keep projects visible side by side. Each region has its own groups and selected tab. Drag a label onto another region's pane to rearrange the entire region, including all its groups.

</details>

<details>
<summary><b>Tabs.</b> Each workspace region has its own tab bar.</summary>

Each workspace has its own tab bar with independent sessions. Create, close, and switch tabs with keyboard shortcuts, and select a tab directly with `Alt+1` through `Alt+9`. A tab's title comes from the OSC 0, 1, or 2 escape sequences the program sends. A terminal bell in a tab you are not looking at puts an attention badge on it.

</details>

<details>
<summary><b>Panes.</b> Split a tab side by side or top and bottom.</summary>

Panes split the active tab's content area using a binary tree layout. Split vertically (side-by-side) or horizontally (top/bottom). A new pane starts in the directory of the pane it was split from. Move between panes with directional focus (`Ctrl+Shift+Alt+Arrow`) or cycle through them with `Ctrl+Tab`. Drag a divider to resize, and press `Ctrl+Shift+E` or the status bar's balance button to make every split equal again.

`terminal.focus_follows_mouse` moves focus to the pane under the pointer. See [Configuration](#configuration).

</details>

<details>
<summary><b>Moving tabs and workspaces.</b> Drag a tab to another region, another window, or out into a new window.</summary>

Drag a tab onto another workspace region to move it there, with its panes. Drag it out of the window to open it in a new window. On X11 you can also drop it onto another Scribe window. Dragging a window's only tab carries the whole window.

The command palette does the same without a pointer on every platform, through **Move tab to new window** and a **Move tab to …** row for each other window. For whole workspaces it has **Move workspace left/right/up/down** and **Move workspace to new window**.

</details>

<details>
<summary><b>Tab mirrors.</b> Pop a tab out into a floating window that stays on top.</summary>

Hover a tab and click the magnifier beside its close button. The tab's focused pane opens in a floating window centred over the source window and repaints as the pane does. You can open several.

A mirror re-wraps the pane's text to its own width, has its own zoom (the zoom shortcuts), and scrolls through the pane's whole scrollback with the wheel. Typing and pasting in the mirror go to the session. Selection, links, find, inline images, and mouse clicks are not mirrored. A mirror remembers the size you last gave one, and on X11 a pin switch turns always-on-top off.

</details>

<details>
<summary><b>Tab references.</b> Copy a <code>scribe://tab/…</code> link to a tab and jump to it from anywhere.</summary>

Right-click a tab and choose **Copy Tab Reference** to get a `scribe://tab/<uuid>` link. Ctrl+click that link in any pane, as plain text or as an OSC 8 hyperlink, to switch to the tab, including one in another window. An agent that prints a reference therefore prints a working jump. The `scribe` CLI accepts the same reference wherever it takes a session id.

</details>

<details>
<summary><b>Windows and the window manager.</b> Several windows on one server, and one list to reach all of them.</summary>

Open additional terminal windows with `Ctrl+Shift+N`. Each window connects independently to the server, and tabs move between windows. Launching Scribe again focuses the running client and does not start a second one.

The command palette's **Window manager…** row lists every window the server holds. That includes windows shown on this machine, windows only another device is attached to, and background windows whose sessions run with no client. Enter raises an open window and opens any other one here. A row that would take control away from another device says so before you confirm it. While remote control is on, a window another device creates in a shared mode also opens on the owning machine by itself.

</details>

### Project tools

<details>
<summary><b>Beads board.</b> A workspace's issue board above its terminal, with a dependency graph.</summary>

In a workspace whose project uses the Beads issue tracker, the workspace label gains a connected-node mark. Hover it to peek at the board over the terminal, or click it to pin the board above the terminal across that workspace's tabs. Scribe reads the board through the installed `bd` command and refreshes a focused pinned board every 60 seconds.

Click a card to open its detail panel. From there you can edit priority, type, and labels and post comments. Drag a card to another queue to move it there, with a keyboard equivalent for the same move. Blocked and Done collapse into side tabs that open on hover and can be pinned.

A card that belongs to an epic switches the strip to **Flow**, a graph of the epic's issues ordered by what blocks what. Hover a node to light the whole chain it waits on and releases. A halo on a node means an agent session in Scribe is working on that issue right now.

</details>

<details>
<summary><b>GitHub CI run bar.</b> Workflow status for the commit you just pushed, inside the workspace.</summary>

Opt in with `[github_ci] enabled = true` or the **GitHub CI run status** toggle on Settings → Terminal. It needs `gh auth login` on the machine running the Scribe server, and the repository's parent folder under Settings → Workspaces. Turning the toggle on sends no GitHub request by itself.

After Scribe sees a push in the local Git refs, a band appears under the workspace's tab bar with one cell per workflow and its state. Branches running at the same time stack. Click the band to expand a job trace on a shared timeline. The owner's window also gets buttons to open the run on GitHub and to dismiss it. A passed run leaves after ten minutes and a failed one after a day.

</details>

<details>
<summary><b>Status bar and system stats.</b> Connection, last command result, directory, git branch, and live graphs.</summary>

The status bar shows a connection dot, a `✓`/`✗`/`?` glyph for the focused pane's last command, the workspace, the working directory, the git branch, the session count, and the time. A settings gear and the balance button sit at the right, and update prompts appear in the centre.

CPU, memory, GPU, and network sparklines refresh every 2 seconds. GPU detection reads AMD sysfs or NVIDIA sysfs/nvidia-smi on Linux. Each stat can be turned off in settings.

</details>

### Remote control and phone app

<details>
<summary><b>Remote control between computers.</b> Open another machine's Scribe windows over Tailscale or the local network.</summary>

Remote control is off by default. On the machine you want to reach, turn it on under Settings → Remote. `[remote] enabled` covers Tailscale and `[remote.lan] enabled` covers the local network, and the local network route works only on networks you have marked as trusted. Both apply without a restart.

On the machine you sit at, run **Connect to remote machine…** from the command palette. The picker lists machines found on your tailnet and local network, plus a field for a manual address. Pick a machine, then one of its windows or **New window**. The window opens as a separate client with a tinted frame and the host's name in its title.

Every connection is mutual TLS between devices that have approved each other. The first time a device connects, the owning machine shows its fingerprint and asks you to approve or decline, and Settings → Remote shows this machine's own fingerprint so you can compare the two. One approval covers both routes.

A remote window that loses its link retries by itself and shows the attempt. Escape cancels. Remote windows never start or upgrade the other machine's server.

</details>

<details>
<summary><b>Sharing a window.</b> Choose whether a second device takes over or types alongside you.</summary>

`remote.sharing_mode` decides what happens when another device connects to a window that is already in use.

- **Take control** (`single_controller`, the default). One device drives the window. The displaced device sees its last frame frozen under a banner naming who took over, and gets control back with Enter or a click.
- **Share** (`free_for_all`). Every attached device stays live and types. A status bar badge names who is attached.

`remote.participant_limit` caps how many remote computers can join one shared window. The owning machine's status bar always shows when remote control is allowed and which device controls which window.

</details>

<details>
<summary><b>Phone app.</b> Watch and type into your sessions from Android or iPhone.</summary>

The phone app connects to a computer over the same Tailscale and local network routes, with the same device approval. It lists the computer's windows, draws each workspace's tabs and panes, and opens a session to watch or type into. Sessions waiting on a person are listed first.

Typing follows the computer's sharing setting. In Share mode the phone types alongside the computer. In Take control mode the phone watches until it takes control, and `remote.control_acquisition` decides whether that happens at once or after the computer approves. A session in a project also shows its CI runs and Beads board, read-only.

The app includes a demo computer with sample sessions, so you can try every screen without pairing anything. Settings → Remote on the desktop shows a QR code for the Android download, which every Scribe release publishes as `scribe-mobile.apk`. The installed Android app finds newer releases itself and installs one on a tap. The iPhone app builds from `apps/mobile`.

</details>

### Terminal

<details>
<summary><b>GPU rendering.</b> GPUI draws the terminal through Vulkan on Linux and Metal on macOS.</summary>

The client is built on GPUI, which owns text shaping, the glyph atlas, and DPI scaling. Scribe hands it immutable snapshots of each pane and repaints only the rows that changed. It supports font ligatures, configurable font weight, block, beam, and underline cursors, cursor blink, and window opacity. `appearance.animations = false` turns motion off.

</details>

<details>
<summary><b>Inline images.</b> Kitty graphics and Sixel images render in the pane, including over SSH.</summary>

Applications such as Yazi, Chafa, and gnuplot can draw images inline. Scribe accepts only image data sent over the terminal and never opens a file or URL for an application. One switch turns it all off. See [Terminal images](#terminal-images).

</details>

<details>
<summary><b>Shell integration.</b> Prompt marks, working directory, and command results from your shell.</summary>

Scribe detects your shell (Bash, Zsh, Fish, Nushell, PowerShell) and injects lightweight startup scripts that emit OSC escape sequences for prompt marks, working directory, and session context. The status bar's directory and command result, the scrollbar's prompt marks, prompt jumps, and the remote host display all read from it.

</details>

<details>
<summary><b>Find in scrollback.</b> Search a pane's whole history with <code>Ctrl+Shift+F</code>.</summary>

The find box opens in the focused pane's top-right corner and searches that pane's full scrollback on the server. Enter and Shift+Enter, or the arrow buttons, step through matches, and the view scrolls to centre a match that is off screen. A counter shows your position. Escape closes it. The field is a full editor with selection, word motion, and paste.

</details>

<details>
<summary><b>Vi / copy mode.</b> Move a keyboard cursor over the grid with <code>Ctrl+Shift+Space</code>.</summary>

`Ctrl+Shift+Space` puts a keyboard cursor on the terminal, independent of the shell. Move it with `h` `j` `k` `l` or the arrows, `w` and `b` by word, `0`, `^`, and `$` within the line, and `g` and `G` to the top and bottom of the view. Other bare keys are swallowed so nothing leaks into the shell, while your configured shortcuts keep working. `Esc` or `q` leaves the mode.

</details>

<details>
<summary><b>Smart Selection.</b> Quad-click selects a whole path, URL, email, or quoted string.</summary>

Smart Selection matches configurable regex rules against the line under the pointer and selects the best match. The built-in rules recognize paths, URIs, emails, quoted strings, and namespaced identifiers. Quad-click is the default trigger, which leaves double-click for words and triple-click for lines. It can be moved to double-click.

A rule can also add actions to the right-click menu, such as Open File, Open URL, Run Command, Send Text, and Copy. Selecting text never runs an action. Settings → Terminal has a rule editor that validates each regex and tests it against sample text.

</details>

<details>
<summary><b>Prompt jumps and the scrollbar.</b> Step between commands and see which ones failed.</summary>

With shell integration, `Ctrl+Shift+Z` and `Ctrl+Shift+X` jump to the previous and next prompt, and `Ctrl+Shift+B` jumps to the last command that failed. Each command leaves a tick on the scrollbar, coloured by whether it succeeded.

The scrollbar is an overlay that fades in on scroll activity and fades out after 1.5 seconds of inactivity. It supports click-to-jump and drag-to-scroll.

</details>

<details>
<summary><b>Links.</b> Ctrl+click opens URLs, file paths, and OSC 8 hyperlinks.</summary>

Ctrl+click (Cmd+click on macOS) opens URLs (http, https, ftp, file) and file-system paths detected in terminal output. File paths with a `:N` line-number suffix open in VS Code at that line. Relative paths resolve against the pane's working directory. Only the hovered span is underlined, and the pointer cursor appears while Ctrl is held.

OSC 8 explicit hyperlinks emitted by tools like `ls --hyperlink=auto`, `git`, GCC/Clang, and modern build systems are honoured. Ctrl+click opens the URI the tool emitted, not a guess from the displayed text. Hovering a hyperlinked cell shows the real URI in the status bar, and the right-click menu adds a "Copy hyperlink address" item alongside "Open URL". URIs with disallowed schemes (`javascript:`, `data:`, etc.) require explicit confirmation before opening.

When a link fails to open, an inline note says why, for example that the file does not exist or that no opener is installed.

</details>

<details>
<summary><b>Right-click menu.</b> Copy, paste, select all, and actions for whatever is under the pointer.</summary>

The menu always starts with Copy, Paste, and Select All. Over a link it adds Open URL, and Copy hyperlink address for OSC 8 links. Over text a Smart Selection rule matches, it adds that rule's actions.

</details>

<details>
<summary><b>Drag and drop.</b> Drop files onto a pane to insert their paths.</summary>

Drop files or directories onto a pane to insert their paths into the shell. Paths are quoted for the session's actual shell (POSIX, Fish, PowerShell, or Nushell) with a trailing space.

</details>

<details>
<summary><b>Paste and clipboard safety.</b> Confirm risky pastes and control what programs do with your clipboard.</summary>

`terminal.paste_confirmation` (off by default) asks before a paste that contains line breaks or control characters, when the program in the pane has not enabled bracketed paste. The dialog shows the text with control characters escaped, and Cancel is the default.

Programs can ask for the clipboard through OSC 52. `[terminal.clipboard]` sets `read_mode` and `write_mode` to allow, prompt, or deny, caps the write size with `max_write_bytes`, and with `focus_gate_writes` ignores writes from an unfocused window. A prompt offers allow or deny, once or always.

</details>

<details>
<summary><b>Keyboard and input.</b> Kitty keyboard protocol, input methods, and line-editing shortcuts.</summary>

`terminal.keyboard_protocol_enhanced` (on by default) lets applications use the Kitty keyboard protocol. Input methods compose inline with an underlined preview. `Ctrl+Left/Right` move by word, `Ctrl+Backspace` and `Alt+Backspace` delete the previous word, `Ctrl+Delete` deletes the next, and `Ctrl+Home/End` jump to the ends of the line. All of these can be rebound.

</details>

### Customization and tooling

<details>
<summary><b>Settings window.</b> Eleven pages, applied live, fully usable from the keyboard.</summary>

The settings window opens with `Ctrl+,`, from the status bar's gear, from the command palette, or with `scribe-client --settings`. Changes apply without restarting. The pages are Appearance, Colors, AI, Terminal, Environment, Keybindings, Workspaces, Updates, Notifications, Remote, and Agent API. Everything it writes lands in `~/.config/scribe/config.toml`.

</details>

<details>
<summary><b>Themes.</b> 192 presets, or define your own.</summary>

Ships with 5 curated presets (Minimal Dark, Tokyo Night, Catppuccin Mocha, Dracula, Solarized Dark) plus 187 community presets imported from popular terminal color schemes. Themes control both terminal ANSI colors and UI chrome (tab bar, status bar, dividers, accent colors). The picker on Settings → Colors filters as you type and previews each preset's colours in its row. Custom themes can be defined inline in `config.toml`, loaded from external `.toml` files, or edited colour by colour on the same page.

</details>

<details>
<summary><b>Keybindings.</b> More than 50 actions, each with up to five combos.</summary>

Every action is configurable in `config.toml` under `[keybindings]`, or on Settings → Keybindings, where you rebind by pressing the new combo. Each action supports up to 5 alternative key combinations. The file accepts both single strings and arrays, `close_pane = "ctrl+shift+w"` or `close_pane = ["ctrl+shift+w", "ctrl+w"]`. Actions cover panes, workspaces, tabs, clipboard, scrolling, prompt jumps, find, zoom, and line editing.

</details>

<details>
<summary><b>Command palette.</b> Fuzzy-search every action with <code>Ctrl+Shift+P</code>.</summary>

The palette lists settings, find, pane, tab, and workspace actions, AI tabs, tab and workspace moves, the window manager, remote connect, saved profiles, and available updates. Typing filters the list, and it also matches projects, paths, and tab titles. The basic rows run through the same handlers as `scribe action`, so you can script them.

</details>

<details>
<summary><b>Profiles.</b> Save whole configurations by name and switch between them.</summary>

A profile is a named copy of your configuration, stored in `~/.config/scribe/profiles.toml` beside `config.toml`. Switch from the command palette (**Switch Profile: name**) or the CLI.

```bash
scribe profile save work        # save the current config as "work"
scribe profile switch work
scribe profile list
scribe profile export work ./work.toml
scribe profile import laptop ./laptop.toml --activate
```

</details>

<details>
<summary><b><code>scribe</code> CLI.</b> List windows and run actions from scripts.</summary>

`scribe windows` lists the server's windows. `scribe action <name>` runs an action in a window, chosen with `--window` when you have several.

```bash
scribe action new-tab
scribe action split-vertical
scribe action new-claude-tab
scribe action focus-session scribe://tab/<uuid>
scribe action open-settings
```

The other actions are `open-find`, `resume-claude-tab`, `new-codex-tab`, `resume-codex-tab`, `split-horizontal`, `close-pane`, `close-tab`, `new-window`, `switch-profile <name>`, and `open-update-dialog`. `scribe profile` manages [profiles](#customization-and-tooling) and `scribe agent` is the [local agent API](#ai-agents).

</details>

<details>
<summary><b>Updates.</b> Scribe checks for new releases and installs them from the status bar.</summary>

When a release is available, a prompt appears in the centre of the status bar. Clicking it opens a dialog to install now or later. Settings → Updates has the automatic-check toggle (`[update] enabled`), a **Check for updates** button that works even with automatic checks off, and the release notes for every version. See [Upgrade rollback](#upgrade-rollback) if a Debian upgrade goes wrong.

</details>

<details>
<summary><b>Accessibility.</b> Keyboard operation and screen-reader labels for the app's own controls.</summary>

The settings window, the titlebar's tabs and window controls, the status bar, and the CI and find controls are reachable from the keyboard and expose roles and labels to screen readers. Command results and CI states pair a glyph or a word with their colour, so colour is never the only signal.

</details>

## Architecture

```
crates/
├── scribe-common        # Shared types: protocol, config, themes, IDs
├── scribe-remote-core   # Portable wire types and client core shared with the phone app
├── scribe-pty           # PTY I/O, OSC interceptor, metadata parser
├── scribe-server        # Session/workspace management, IPC, handoff
├── scribe-client        # GPUI terminal and settings windows
├── scribe-cli           # `scribe` CLI: agent API, automation, headless IPC
├── scribe-hook-helper   # Tiny binary AI-tool hooks and shell integration call
├── scribe-image-decode  # Decoder for inline terminal images
└── scribe-test          # E2E test harness with subcommands
apps/
└── mobile               # Flutter phone app for Android and iPhone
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
