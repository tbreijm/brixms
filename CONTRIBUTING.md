# Contributing to the BrixMS toolchain (Ring 0)

Ring 0 is the only code that may touch engine internals. It is built by a small
set of lane owners (see each crate's `OWNER.md`) against one shared discipline.

## The governing documents are the single truth

`spec/BrixMS_v9_0.md` described the pre-SOC "Living Model" v9 language and is
**not** normative; it is archived at
[`spec/archive/BrixMS_v9_0.md`](./spec/archive/BrixMS_v9_0.md) for historical
reference only. The current normative set is:

- [`spec/adr/ADR-0002_SOC_Constitution.md`](./spec/adr/ADR-0002_SOC_Constitution.md)
  — the accepted engineering constitution (one category of configurations and
  witnesses, the epistemic outcome lattice, the O(Δ) invariant);
- [`spec/SOC_Semantic_Laws.md`](./spec/SOC_Semantic_Laws.md) — the law
  registry and executable conformance map;
- [`spec/Type_Realization_Contract.md`](./spec/Type_Realization_Contract.md)
  — the native typing regime's contract, per-clause evidence status;
- the accepted ADRs for the current language surface,
  [`ADR-0030`](./spec/adr/ADR-0030_Finite_Decision_Alpha.md) through
  [`ADR-0037`](./spec/adr/ADR-0037_Bounded_Lists_And_Folds.md) (check each
  ADR's own Status line — not all of this range are ratified yet; several are
  "Proposed implementation" or "Proposed design").

When behavior and one of these disagree, the governing document wins — unless
it is ambiguous, in which case you do **not** guess. Every ambiguity becomes a
drafted erratum in `spec/errata/` with a proposed ruling and the affected
conformance IDs; it is ruled by Tony and merged before the lane proceeds. See
[`spec/README.md`](./spec/README.md) for the full document map and reading
order.

## The feedback protocol (the only coupling)

Every failure triages into exactly one bin:

1. **Package bug** (Ring 1) → the owning package fixes it; nobody else notices.
2. **Toolchain bug** (Ring 0) → a minimal repro *as a fixture* attached to its
   `diag` code, filed to the Ring 0 queue; fixes ride the versioned toolchain
   release train, lockfile-pinned. Ring 1 upgrades deliberately, never ambiently.
3. **Spec ambiguity** → an erratum, as above.

## Determinism discipline (enforced mechanically)

- `HashMap`/`HashSet` are clippy-denied in semantic paths (`clippy.toml`); use
  `BTreeMap`/`BTreeSet` or a sorted `IndexMap`. Observable order = canon byte order.
- `unsafe` is denied workspace-wide except an allowlisted arena module.
- No floats in a semantic path except behind the strict-IEEE ops module.
- Everything semantic is serialized through **brix-canon** and nothing else.
  Never introduce a second encoder (`DEPS.md`, Ring0 §1.7).

## The bar for every change

```
python3 scripts/cargo_local.py fmt --all --check
python3 scripts/cargo_local.py clippy --workspace --all-targets -- -D warnings
python3 scripts/test_workspace.py
```

For faster local test runs, use the same parallel runner as CI:

```sh
python3 scripts/test_workspace.py
# Focused iteration; this does not replace the workspace release gate:
python3 scripts/test_workspace.py -p brix-kb -j 4
```

This requires [cargo-nextest](https://nexte.st/docs/installation/). The script
runs all non-ignored unit/integration tests, then Cargo doctests, preserving a
failure from either phase. It reports phase timings and writes test timings and
failures to `target/nextest/local/junit.xml` under the workspace root (nextest's
report directory is separate from Cargo's configurable build directory).
The runner and `scripts/cargo_local.py` default to
`<common-git-root>/target/cargo/workspaces/<workspace-root-sha256>`. The hash
uses the canonical absolute workspace-root path, so builds, tests, and captures
for that workspace reuse one cache while linked worktrees keep separate
first-party outputs even when checkout mtimes overlap. Source archives use
their own `<workspace-root>/target/cargo`. Cargo registry downloads remain
shared through `CARGO_HOME`; compiled dependencies are duplicated between
workspace caches to preserve correctness.

Both wrappers honor `--target-dir` first, then `CARGO_TARGET_DIR`; relative
paths resolve from the calling directory. These explicit paths are used exactly
as supplied after path resolution, without workspace namespacing. Sharing an
explicit target directory across source roots is caller-managed and can re-use
stale artifacts if their source paths and mtimes collide.
Use the wrapper for ordinary `build`, `check`, `clippy` and `run` commands too,
so they reuse that cache. Direct Cargo commands retain Cargo's normal directory
selection and do not acquire the scripts' lock. The scripts serialize operations
in the same cache; do not mix direct Cargo builds into it during verification
or benchmark capture. Run long-lived servers from their built executable so
they do not hold the wrapper's build lock for the server's lifetime.

`--build-jobs` controls compilation concurrency and `-j` controls test concurrency. The default
is two build jobs and four test processes. There are no automatic retries or
new timeouts that terminate slow tests. Ignored large acceptance workloads must
still be run explicitly for release qualification. Avoid running the full suite
twice concurrently against an actively changing checkout.

Development and test profiles use line-table debug information for useful
file/line backtraces, with incremental compilation disabled. This trades some
recompilation speed for less retained disk space. For variable inspection, use
`python3 scripts/cargo_local.py build --profile dev-debug`; this deliberately
keeps a separate full-debug, incremental cache. Avoid repeatedly changing
`RUSTFLAGS` or `CARGO_PROFILE_*` in the routine cache: each combination can leave
another set of artifacts. Release settings are unchanged.

Compiler caches are disposable; keep packages, captured worlds, qualification
logs and source snapshots outside the shared `target/cargo` directory. The
Studio capture script reuses this compiler cache and copies Cargo's reported
executable into each capture's scratch directory before hashing and running it.
Scratch sources and measurements remain independent of cache cleanup.

Review retained cache size after a milestone or toolchain change. Preview and
then explicitly clean individual profiles when they are no longer needed:

```sh
# Run this size check in the main checkout:
du -sh target/cargo
python3 scripts/cargo_local.py clean --profile dev --dry-run
python3 scripts/cargo_local.py clean --profile dev
# Optional profiles have independent lifetimes:
python3 scripts/cargo_local.py clean --profile dev-debug --dry-run
python3 scripts/cargo_local.py clean --profile release --dry-run
```

Legacy caches such as `target/debug` or `target/alpha9-build/debug` need a
one-time, explicitly targeted cleanup. From the main checkout, preview the old
default development cache, then remove `--dry-run` after review:

```sh
python3 scripts/cargo_local.py clean --target-dir target --profile dev --dry-run
```

Never recursively delete the top-level `target` directory: historical checkouts, release packages
and qualification artifacts may also be stored there. Nothing auto-deletes old
files or changes test selection.

On macOS, a long pause even for a test binary's `--list` command is launch
overhead, not time spent in its test bodies. Nextest documents
[XProtect/Gatekeeper startup delays and Developer Tools settings](https://nexte.st/docs/installation/macos/).
Check that separately from compile time; rerun unchanged binaries before
attributing a cold-to-warm improvement to the test runner. The script does not
change system security settings.

CI green-gates all three. PRs are kept small (≤ ~500 generated lines); `insta`
snapshots make canon-vector and codegen drift reviewable at a glance. Frozen
artifacts — `vectors/` after G0, the oracle after G1 — change only through a
spec erratum plus, for canon, a new `CANON_VERSION` tag.

## Adding a dependency

Only from the whitelist in `DEPS.md`. Anything new needs a justification entry
there first.
