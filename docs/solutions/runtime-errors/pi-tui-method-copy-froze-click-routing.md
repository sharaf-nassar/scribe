---
title: Pi prompt stops accepting typing after a click
date: 2026-11-30
component: Pi extension tab mirror (dist/pi-extension.ts)
tags: [pi, pi-tui, tab-mirror, monkey-patch, focus, mouse, upstream-drift]
problem_type: bug
---

# Pi prompt stops accepting typing after a click

## Problem

After Pi updated to 1.7.0, a Pi tab in Scribe could stop accepting typing.
The prompt looked normal and the process was healthy, but keystrokes changed
nothing on screen. It happened in sessions that had never opened a tab mirror.

## Root cause

The tab mirror renders Pi's UI a second time at the mirror's size, and to keep
that affordable it patched `Container.prototype.render` to discover child
classes that cache one rendered width. The patch did not call pi-tui's method.
It was a copy of its body, including the line that records the layout
`Container.handleMouse` routes clicks by, `this.mouseLayout`.

pi-tui 1.6.0 ([earendil-works/pi#11968](https://github.com/earendil-works/pi/pull/11968))
replaced `mouseLayout` with `childLines`. From then on the copy rendered
correctly but wrote a field nothing read, so every container's click layout
stayed frozen at the last frame drawn before the patch went in. Pi's prompt
slot is a container whose child is replaced when an extension installs its own
editor. A click on the prompt was routed by the frozen layout to the editor
that had been replaced, pi-tui gave it keyboard focus, and typing went into a
component that was never drawn. Inspecting the live process showed exactly
that: focus on Pi's detached default editor holding the invisible text, and
the mounted editor empty and unfocused.

The patch was installed at `session_start` in every Pi session, mirrored or
not, which is why an optional feature broke the prompt everywhere.

The same release broke the mirror a second way. `doRender` now reads and
clears a `contentChanged` flag to decide whether it may reuse the previous
frame's component output. The mirror restored only the fields it knew by name
around its own render, so that render consumed the flag and the tab's render
reused stale output: with a mirror open the tab stopped drawing changes.

## What didn't work

Feature detection did not help. The mirror checked that the methods and
fields it swaps exist and disabled itself when one was missing, but both
failures were additions the old code had no name for, so every check passed.

The harness could not have caught it either. It never loaded pi-tui, and
since the mirror landed it could not load the extension at all: a constructor
parameter property is not erasable TypeScript, so
`node tests/e2e/func/pi-extension-harness.mjs` failed at import.

## Fix

Three rules, in `dist/pi-extension.ts`:

- pi-tui is patched only while a mirror is open. The patches go in when a
  viewport arrives and come out when it is cleared.
- A patch wraps pi-tui's method and calls it. Nothing copies a method body.
- Before the tab's render, every own field of the TUI is put back as the tab
  left it. The named list only says what the mirror keeps between its own
  frames.

The harness now resolves the pi-tui of the Pi on `PATH` and drives a real
`TuiAltScreen` through an open and closed mirror
(`lat.md/test.md`, "Mirror rendering on the installed pi-tui").

## Prevention

- Never reimplement a method of a library you patch. Wrap it and delegate, so
  whatever else the method does keeps happening when the library changes.
- Scope a monkey patch to the time its feature is in use. A patch installed
  for every session turns a drift in an optional feature into an outage.
- When borrowing an object for a second pass, restore all of its fields, not
  a list of names. New fields are the ones a list cannot contain. Fields that
  hold a resource, such as a timer the pass may cancel, are the exception: a
  restored handle to a cancelled timer is worse than a shared one.
- Test integrations with another project's internals against the real
  package, and treat a harness that cannot start as a failing test.
