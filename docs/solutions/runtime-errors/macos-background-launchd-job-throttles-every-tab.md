---
title: Programs in Scribe tabs run throttled on macOS
date: 2026-11-30
component: crates/scribe-common (macos_launchd.rs), dist/macos LaunchAgent plists
tags: [macos, launchd, process-type, scheduler-priority, pi, performance, packaging]
problem_type: bug
---

## Problem

Pi lagged in Scribe on macOS. Typed text showed up late, while the same Pi in
Terminal.app on the same Mac was smooth.

The same report had sessions that looked stuck. A Pi prompt that stops taking
typing after a click is a separate bug in the tab mirror's pi-tui patches. See
`pi-tui-method-copy-froze-click-routing.md`. This entry covers the slowness.

## Root cause

Both bundled LaunchAgent plists declared `ProcessType` `Background`. launchd
starts such a job with `spawn type = background (5)`, and macOS gives that type
to everything the job spawns. Scribe's shells are children of `scribe-server`,
not of the GUI client, so every tab's shell and every program run in it sat at
scheduler priority 4. Terminal.app's shells are children of the app and run at
31.

Measured on an M1 Max in a `Scribe Dev.app` built from the shipped 0.2.3
binaries. The only difference between the two runs was the plist value.

| In the tab | `Background` | `Interactive` |
|---|---:|---:|
| `ps -o pri= -p $$` | 4 | 31 |
| Fixed CPU loop | 12.5 s | 3.65 s |
| 10 ms of work every 20 ms for 4 s, ticks done | 122 | 200 |
| Same test, median lateness | 34 ms | 10.4 ms |

The `Interactive` column matches a Terminal.app tab. The background band is
also uneven. In a throwaway `Background` launchd job the same CPU loop once
took 23.8 s while Spotlight workers were busy at the same priority.

## What didn't work

**Looking for a hang.** `sample` showed Pi, the server and the client all idle
in their event loops. A throttled process looks healthy. Only `ps -o pri`
showed the difference.

**`just server` and `just client`.** A server started from a terminal is not a
launchd job, so it never gets the type. The bug and the fix are both invisible
there. It takes an app bundle that registers through Service Management.

**`taskpolicy -B -p <pid>`.** It exits 0 and the priority stays at 4, from
inside the process or from outside. "After updating" below has what does work
for a tab that is already open.

**Removing the key.** With `Standard`, or with no `ProcessType` at all, a
launchd job ran at priority 20 and the CPU loop took 3.8 to 5.0 s. That is
still below a normal shell.

## Fix

`ProcessType` is `Interactive` in `macos_launchd::plist_contents` and in both
`dist/macos` plists. `managed_plist_runs_the_server_unthrottled` pins the
value, and `dist_plist_matches_generated_launchd_plist` keeps the three copies
equal.

On a build that still has the bug, `taskpolicy -a <program>` starts one program
with app policy. It ran at priority 46 and its children at 31.

## After updating

Tabs that were open during the update stay throttled. The kernel copies a
process's type to every child (`task_policy_create` in XNU's
`osfmk/kern/task_policy.c`) and nothing can change it from outside afterwards,
which is why `taskpolicy -B -p` did nothing. A warm handoff moves the PTYs to
the new server, but the shells are the same processes the old `Background`
server forked.

A process can only replace itself with a new type, which is what
`taskpolicy -a` does. To get a tab back to normal priority, open a new tab, or
replace its shell in place with `exec taskpolicy -a "$SHELL" -l`. Programs that
were already running in the tab have to be restarted from the new shell.
`ps -o pri= -p $$` shows the result.

The server side of the update needs nothing new. The updater compares the
bundled plists, so a plist change alone makes it start a new server, and the
new bundle's client registers the inactive slot from the new bundle. That code
is the same in 0.2.3.

The client side did need a fix. The update relay descends from the server job,
and it started the replacement client by spawning its executable, so the new
client kept the server's type until Scribe was quit and opened again.
`spawn_replacement_client` now runs `open -n -a` on the bundle, which makes
LaunchServices start it as an app. Measured on a GitHub macOS 15.8 runner with
the real relay under a `Background` agent:

| Replacement client | Spawned executable | `open -n -a` |
|---|---|---|
| Parent | the relay | launchd |
| Task type | `DAEMON_BACKGROUND` | `APP_DEFAULT`, foreground role |
| Thread priorities | all 4 | 31 to 47 |
| I/O tier | throttled (tier 2) | tier 0 |

Under an `Interactive` agent a spawned app is not throttled, but it keeps the
daemon type, is capped at priority 37 and never gets the foreground role. So
the relaunch goes through LaunchServices in every case.

The runner checks used plain launchd agents. Nobody has run a signed update end
to end yet, and the `exec taskpolicy` line is unmeasured in that exact form.
After an update, `launchctl print` on the active label should show
`spawn type = interactive (4)`, and `sudo taskinfo <pid>` shows the task type
of any process.

## Prevention

When a macOS-only slowness report comes in, check the priority first. Run
`ps -o pri= -p $$` in a tab (31 is normal, 4 is the background band) and
`launchctl print gui/$(id -u)/com.scribe.server | grep 'spawn type'`, or the
`.alternate` label when that slot is the active one.

Choose a launchd process type for what the job's children do. This server has
no window, but it spawns the programs the user types into.

Start a GUI app through LaunchServices, never by spawning its executable from a
launchd job or one of its descendants.

A launchd change can be tested without replacing the installed app. A bundle
named `Scribe Dev.app` selects the dev flavor by name, so it gets its own
labels, sockets and state. Copy the four binaries in as `scribe-dev`,
`scribe-dev-server`, `scribe` and `scribe-hook-helper`, give `Info.plist` its
own bundle identifier and executable name, add the two plists as
`plist_contents` would generate them for the dev flavor, and sign ad hoc.
Service Management accepted that registration.
