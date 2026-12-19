# Contributing to Scribe

Scribe is free software under the GNU General Public License, version 3 or
later (see [LICENSE](LICENSE)). Contributions are welcome through pull
requests.

## Licensing of contributions

You keep the copyright in what you contribute. By contributing you license it
to everyone on the terms the files you touch are already under:

- Everywhere in the repository: GPL-3.0-or-later.
- Under `apps/mobile/` and `crates/scribe-remote-core/`: GPL-3.0-or-later
  **with the Scribe App Store Exception** in
  [LICENSE-APP-STORE-EXCEPTION](LICENSE-APP-STORE-EXCEPTION). The phone app
  is built from these two directories and distributed through app stores,
  whose terms the GPL alone would not allow. The exception only adds a
  permission; it takes nothing away from anyone's GPL rights.

Because of that exception, code copied from another GPL project cannot go
into those two directories unless its authors have granted the same
permission. Code under permissive licenses (MIT, Apache-2.0, BSD and the
like) is fine anywhere, with its notice kept.

## Sign your commits off

Every commit in a pull request carries a `Signed-off-by` line with your real
name and an address you can be reached at:

```
Signed-off-by: Ada Lovelace <ada@example.org>
```

Git adds it when a commit is made with the `-s` flag. The line certifies the
[Developer Certificate of Origin 1.1](https://developercertificate.org/): that
you wrote the change or otherwise have the right to submit it under the
license stated above for the files it touches.

## Before you open a pull request

`just ready` runs the checks CI runs: formatting, lints and tests. The
repository guide for the build, the test suites and the phone app is in
[AGENTS.md](AGENTS.md) and [apps/mobile/README.md](apps/mobile/README.md).
