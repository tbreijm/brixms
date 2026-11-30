# Alpha 10 rollout, 2026-12-01

[Alpha 10 is published](https://github.com/tbreijm/brixms/releases/tag/v0.1.0-alpha.10)
as a prerelease. The signed tag `v0.1.0-alpha.10` points to
`91029d94ad1268330f6c9156d476b0ed52e2667c`. Both commit and tag signatures were
verified against the configured ED25519 signing key. The release tag is unchanged
by this later delivery record.

[Release run 46530687450](https://github.com/tbreijm/brixms/actions/runs/46530687450)
passed every job: the full workspace test gate, formatting, Clippy with warnings
denied, both platform builds, numeric conformance, packaged CLI/world smoke
checks and publication. The release has two archives and two checksum sidecars:

| Archive target | SHA-256 |
|---|---|
| `aarch64-apple-darwin` | `af75ba4c591e19931df80d63120a1b5bbdf3af070e833811a54b8a3c7f040c1a` |
| `x86_64-unknown-linux-gnu` | `c0cc1fb179332a74efe50d050f712b867cdc83f36073d57ef13c4a7cd23406e1` |

Both published archives were downloaded and their bytes matched their sidecars
and GitHub asset digests. The downloaded macOS archive passed all ten package
smoke stages and the full World Atlas smoke suite on the local Mac. Linux
execution was validated by its release CI job.

## Studio adoption

[Studio PR #12](https://github.com/tbreijm/sweet-tea-studio/pull/12) pins both world
crates and Cargo.lock to the released Brix commit. Its signed adoption commit is
`930cf940e8db1956695c939f0ba7485e21086244`, based on current Studio main
`953826fc8d093c3b6ebe24776f8babc7e6cc5a3e`.

The current claims-and-context model uses typed optional fallbacks for belief,
lift and ending goals, direct filtered unjudged counts, and compact storage for
revision-zero worlds. Seven helper views are removed. Tests preserve nonempty
V1 storage, compare canonical HEAD bytes across V1/compact replay, and check
retries after restart. A changed program still requires a new projection rebuilt
from authoritative inputs; no artist data was rebuilt or modified here.

All 282 Studio workspace tests, Clippy, formatting, whitespace and requirement
checks pass. Five synthetic current-model 300-song runs contain 33,310 facts,
twenty edits, all history and no GC. They measure a 14.5-second median rebuild
(13.9–15.6 seconds) and 279,126,195 bytes. All five HEADs and all 51 revision files
match. One rebuild exceeds 15 seconds and one edit p95 exceeds 100 ms. Host
activity and caches were uncontrolled; timings use the example's 0.1-second
precision. The PR contains every output and source/binary fingerprints.

This is a different program from the older pinned Studio fixture in the
[13.57-second Alpha 10 qualification](../performance/alpha10-studio-followup.md).
The older adoption patch was not applied to current Studio: its pair and harmony
views were removed before the claims-and-context cut.

Studio's `AGENTS.md` reserves merging `main` for the artist. PR #12 is ready for
that merge; the artist's existing checkout and original files were left alone.
