---
title: Remote desktop stops repainting after a burst or during restore
date: 2026-12-22
component: remote desktop
tags: [latency, tls, replay, backpressure, tailscale]
problem_type: bug
---

# Remote desktop stops repainting after a burst or during restore

## Distinguish a stalled frame from a slow route

A final echo that appears only after another write can be stuck inside TLS.
An empty kernel send queue does not rule this out. With tokio-rustls 0.26.4,
[`write_all` can finish with ciphertext still buffered](https://docs.rs/tokio-rustls/0.26.4/tokio_rustls/#why-do-i-need-to-call-poll_flush).
Both desktop writers must flush before waiting for the next message.

If the restore overlay stays up, compare the guest's `remote desktop stopped
responding` log with the owner's attach and disconnect times. A server-side
attach log confirms enqueue, not client receipt. The first `WindowList` is
ordered behind the replays. Progress within a frame now extends the reply
wait, but only the reply and completion of earlier pane batches release input.
An image replay quota warning reports the rejected size, not bytes sent.

For persistent latency, check `tailscale status --active`, `tailscale ping
<peer>` and `tailscale netcheck` on both machines. Compare the same workload
on a trusted LAN or direct tailnet path. [Tailscale's troubleshooting guide](https://tailscale.com/docs/reference/troubleshooting/poor-performance-tailnet)
explains why a DERP relay adds delay and limits throughput. Destination-dependent
NAT on one side alone does not identify which network to change. Keep Scribe's
listener restricted to the trusted network or tailnet.

## Reproduction and measurements

- With a 4 KiB in-memory mutual TLS pipe, a 32 KiB burst and a final probe,
  the pre-fix writer missed a 100 ms read deadline in 10/10 trials per direction.
  Flushing reduced this to 0/10. A 64 KiB pipe saw 0/10 in both versions.
  All delayed reads completed when the writer flushed without another message.
- A synthetic 1 MiB pane rebuild delayed local IPC key delivery by 143 to 186 ms
  inline versus 0.145 to 0.233 ms with one ordered worker batch. This excludes
  network RTT, shell processing and display refresh.
- A replay fixture fell from 166,417 to 111,840 frame bytes with negotiated
  binary output. Old tagged message decoders reject binary fields, so an absent
  `Hello.binary_output` must keep the original integer arrays. Forcing byte
  iterators produced the same bytes but encoded 9 to 21 times more slowly than
  field-specific byte serialization in the isolated codec comparison.

Run the regression cases without restarting the installed server:

```sh
cargo test -p scribe-server --lib -- desktop_tls remote_pty overflow_resync
cargo test -p scribe-client --lib --bins -- remote_restore slow_replay replay_batch published_modes
cargo test -p scribe-common --lib -- binary_output
```

The PTY fixtures hold one pane's writer and exercise another pane, ordered
paste completion, link probes, control changes, disconnect and queue overflow.
The overflow fixture checks that a final echo survives a concurrent replacement
and that the healthy participant gets only the echo.
