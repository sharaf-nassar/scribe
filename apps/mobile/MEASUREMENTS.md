# Scribe mobile: measurements

What the device tests measured, on which phone and build, in the order it
was measured. This is a log: add an entry, and leave earlier ones as they
were written, since each is evidence for the build of its day. How to run
the tests is in `README.md` beside this file; what they check is in
`lat.md/test.md` under "Mobile Session Observer".

Two targets are measured against: 256 MiB of process memory for a release
build on a mid-range phone, and 100 ms from a key press to its painted echo.
Memory is PSS as the reconnect soak samples it (`--soak`). Latency figures
are evidence only from a profile build on a real device over Wi-Fi
(`--latency --lan ADDRESS`).

## 2026-09-30: reconnect soak, emulator, debug build

On the x86_64 API 36 emulator with a debug build and the integration harness
attached: PSS 183 MB at launch, 323 MB plateau, 324 MB late maximum, no
growth across the run.

## 2026-12-16: reconnect soak, Pixel 8 Pro, profile build

On a Pixel 8 Pro (Android 17) over USB with a profile build and the harness
attached: PSS 202 MB at launch, a flat plateau near 290 MB from the tenth
connection on, 292 MB late maximum. A debug build on the same phone reached
595 MB and was still rising, so debug figures say little. The profile
plateau is about 27 MiB over the 256 MiB release target, and the phone is a
flagship, not the mid-range device the target is written for. Android's
summary puts 134 MB of that under Graphics, already present on the idle host
screen of a plain profile build (235 MB total without the harness).

## 2026-12-16: latency, Pixel 8 Pro, profile build, Wi-Fi

On a Pixel 8 Pro, profile build, over Wi-Fi with a 12 ms average round trip:
key press to painted echo 41 ms median, 55 ms at the 95th percentile and
65 ms worst, against a 100 ms target. Reconnect to a painted viewport took
208 ms. Over 387 frames, build time was 10.0 ms at the 95th percentile and
14.3 ms at the 99th; raster time was 5.3 ms and 7.0 ms. Before the fixes of
that day the same test measured a 253 ms echo: the host was invalidating the
phone's images on every line of output, input waited on the 50 ms read
pacing, and each frame rebuilt the whole screen with one text layout per
cell.

## 2026-12-17: latency after the interface was rebuilt

On the same phone and network after the interface was rebuilt: key press to
painted echo 40 ms median, 51 ms at the 95th percentile and 69 ms worst;
reconnect to a painted viewport 211 ms; over 408 frames, build time 8.2 ms
at the 95th percentile and 10.6 ms at the 99th, raster time 5.2 ms and
5.6 ms. A plain profile build idles on the first screen at 241 MB with
134 MB of graphics, as before.

## 2026-12-17: memory with a keyboard on screen

Written down the same day as the entry above; the text gave no date of its
own.

Memory with a keyboard on screen is higher than the figures above, which
never raised one: the earlier soak filled its text field through the
controller. The first time any on-screen keyboard appears, window-buffer
memory (Android's "EGL mtrack") grows by 64 MB, four full-screen buffers on
this display, and does not come back when the keyboard hides. A
stage-by-stage probe showed nothing else moving it, and focusing the plain
session search field alone reproduces it, so it is not the terminal or the
key row. With the harness attached the soak therefore plateaus near 355 MB
once it types, against the 256 MiB target. Whether those buffers can be
avoided or released is open. Screen transitions slide and never fade, which
keeps a transition from needing a full-screen offscreen buffer.

## 2026-12-18: latency and soak with the window picker

With the window picker in place, same phone and network: key press to
painted echo 41 ms median, 54 ms at the 95th percentile and 87 ms worst.
From tapping a saved computer to a painted session passed through the
windows screen and a separate window screen, since removed, and took 455 ms.
Build time was 7.9 ms at the 95th percentile and 11.1 ms at the 99th, raster
time 5.1 ms and 5.8 ms. The 20-reconnect soak plateaued near 350 MB with
202 MB of graphics, unchanged, so drawing the previews did not move memory.
