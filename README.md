# BrixMS

[![CI](https://github.com/tbreijm/brixms/actions/workflows/ci.yml/badge.svg)](https://github.com/tbreijm/brixms/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tbreijm/brixms?include_prereleases&sort=semver&label=release)](https://github.com/tbreijm/brixms/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)

BrixMS is a language and runtime for decisions made from incomplete or
changing information. A Brix model declares facts, the views derived from
them, and the rules that choose among candidates. The runtime keeps the
evidence behind those choices so they can be explained, revised, and replayed.

**Beta 1 adds managed worlds whose changes are checked against a policy,
migration plans, impact analysis, and an independent verifier.** A
managed world with a policy is created from Rust; `brix world transition` then
plans, previews, applies and verifies its changes. Ordinary worlds work as
before. Read the [release notes](https://github.com/tbreijm/brixms/blob/v0.1.0-beta.1/docs/planning/beta1-release-notes.md)
before you open an alpha.12 world with it.

## Install beta.1

The [v0.1.0-beta.1 prerelease](https://github.com/tbreijm/brixms/releases/tag/v0.1.0-beta.1)
provides CLI archives and SHA-256 checksums for macOS Apple Silicon and Linux
x86_64.

```sh
VERSION=v0.1.0-beta.1
TARGET=aarch64-apple-darwin # use x86_64-unknown-linux-gnu on Linux x86_64
ARCHIVE="brix-${VERSION}-${TARGET}.tar.gz"
curl -fLO "https://github.com/tbreijm/brixms/releases/download/${VERSION}/${ARCHIVE}"
curl -fLO "https://github.com/tbreijm/brixms/releases/download/${VERSION}/${ARCHIVE}.sha256"
shasum -a 256 -c "${ARCHIVE}.sha256" # on Linux, use sha256sum -c
tar -xzf "${ARCHIVE}"
cd "brix-${VERSION}-${TARGET}"
./brix --version
```

The archive includes the examples used below. To build from a source
checkout, install the pinned toolchain with [rustup](https://rustup.rs/), run
`cargo build --locked --release -p brix-cli`, and use `./target/release/brix`
in place of `./brix`.

## Make the model required context for coding agents

A project hook can require `describe` at the start of every agent session
and load its JSON into context before work begins. Refresh the map when any
imported module changes and use `check` as the validation gate after a model
edit. Both commands run directly against source, including entry points that
only contain imports.

```sh
./brix describe examples/world-linked/main.brix --json
./brix check examples/world-linked/main.brix --json
```

- **`describe`** returns `brix.describe@1` with module paths and imports,
  qualified declarations, types, doc comments, source locations, and both
  `depends_on` and `used_by`. A viewer, hook, or MCP wrapper can consume this
  map directly.
- **`check`** validates the linked relational program. Its structured source
  errors give hooks a file, line, column, code, and message.
- **`describe --world DIR`** adds the revision and active row counts for a
  world built from the same source closure.

The project owns hook enforcement and any policy for accepted check failures.
The [world tooling guide](./docs/world-profile.md#compiler-inspection-and-declared-checks)
documents the JSON contracts and import resolution.

## Declare a world check

A declared check is a derived relation that should be empty. This model reports
tasks whose stage is still unset. The entry point composes the model with
`use tasks`.

```sh
MODEL_DIR=$(mktemp -d)
cat > "$MODEL_DIR/main.brix" <<'BRIX'
use tasks
BRIX
cat > "$MODEL_DIR/tasks.brix" <<'BRIX'
/// Tasks and their current stage.
rel input tasks: { id: Str, stage: Int } key id

/// Tasks whose stage needs review.
rel check missing_stage severity error message "Tasks must have a stage" =
  select { id: t.id } from t in tasks where t.stage == 0
BRIX

./brix check "$MODEL_DIR/main.brix" --json
./brix describe "$MODEL_DIR/main.brix" --json
./brix world init "$MODEL_DIR/world" "$MODEL_DIR/main.brix"
./brix world checks "$MODEL_DIR/world" --json
```

An empty world passes this check. On a populated world, `world checks` returns
each check's severity, pass or fail state, count, sample rows, and a
revision-bound handle. Failed `error` checks give a nonzero exit status.
`warning`, `report`, and `info` findings are included in the output. Pass the
handle to `brix world explain DIR HANDLE --json` for the check details and
dependencies.

Load facts with an atomic [world batch](./examples/world-atlas/seed.json)
or use `brix world sync DIR --bindings bindings.json --json`. A
[SQLite binding file](./docs/world-profile.md#sqlite-input-bindings) maps Brix
inputs to tables and columns. Sync validates the schema and data before it
commits. This command uses Python 3's standard-library SQLite module.

For large inputs, `brix world batch DIR batch.json --chunk-operations N` opts
into independent commits of at most `N` input operations each. Earlier
revisions remain durable if a later commit fails. The command applies repeated
keys across chunks in input order and checks conflicts within each chunk.
Before committing, it spools and validates the input, including a check for
duplicate envelope fields. The spool uses disk space proportional to the JSON
file. Peak memory also depends on row size, world state, indexes, and evaluation.

Retry with the exact same input bytes, chunk size, base revision, and
`--skip-unknown-relations` setting to reuse completed chunks. Concurrent
commits can prevent the remaining chunks from applying. JSON output reports
attempted, committed, and reused chunks, the skipped operation count, and the
last completed revision, including on failure. The default batch mode applies
one atomic commit and supports `--profile`.

Read several relations at one revision with `world query-many`:

```bash
printf '%s\n' '["tasks::tasks", {"relation":"tasks::missing_stage","count_only":true}]' |
  ./brix world query-many "$MODEL_DIR/world" --json
```

The command writes one typed result per request, including the exact row count.
Set `limit` to choose a page size and pass the result's `next_cursor` to resume
at the same revision. Multi-view pages use persisted trie order. A result for
an invalid item contains an error, and the command processes the rest of the
list.

Use `brix check --deny-pruned-inputs PROGRAM` to catch inputs outside the world
program. For a smaller test world, pass `--modules tasks` to `world init` and
`--skip-unknown-relations` to `world batch` or `world check-batch`. The latter
evaluates the proposed state without committing. Repeat `--check NAME` to
choose which checks to evaluate. Use a qualified check name.

An input can declare a pure constraint using its row fields:

```brix
rel input tasks: { id: Str, stage: Int } key id
  constraint stage_range where stage >= 0 message "stage must be nonnegative"
```

For data changes already known to the caller, use
`brix world sync DIR --changes BATCH.json --since-revision N`. The file uses
the ordinary batch envelope, and its base revision must match `N`.

Declare an interval with `valid from FIELD` or `valid from FIELD until FIELD`
on an input or a view. Endpoints are UTC epoch seconds. The end may be a
`None | Some(Int)` sum. Query the relation with `--as-of SECONDS` or
`"as_of": SECONDS` in a query-many request. A row is in force at its start and
expires at its end.

Derive positive-length reachability with
`rel derived routes = closure edges from source to target witness`. The two
edge fields must have the same `Str` or `Int` type. The result has `source` and
`target` fields. The optional `witness` adds a shortest `path`, with ties
resolved by canonical key order. Cycles can make a node reachable from itself.

Use `brix world upgrade DIR PROGRAM --dry-run` to preview a proposed program
against a populated world. To activate it, run `brix world upgrade DIR PROGRAM`.
The command keeps the input catalog and existing trie roots, rebuilds changed
materializations, and commits a revision bound to the new program. Materialized
state with stable operator identities and identical dependencies can be reused.
Edits to scalar helpers, nominal schemas, or input constraints trigger a full
rebuild from the stored input facts. The upgrade requires a pinned execution
profile and a relational program. It rejects catalog and input schema changes
and programs with `decide` blocks. Historical relation reads and audit bundles
use the program pinned to each revision. Scoped named queries require a revision
bound to the active program.

The [norm citations example](./examples/world-norms.brix) checks references
from rules to a clause catalog. [Plan workflow measurements](./docs/performance/alpha12-plan.md)
record timings for multi-view reads and peak memory for batch transport.

## Run and explain decisions

The [shipping policy](./examples/shipping.brix) declares three candidates and
commits the eligible candidate with the lowest priority number.

```brix
config Decision = Expedite | Ship | Hold

rule stock() = 12
rule threshold() = 10

propose expedite(stock) priority 5 when stock >= 50 = Expedite
propose ship(stock, threshold) priority 10 when stock >= threshold = Ship
propose hold() priority 100 when true = Hold

commit shipping from (expedite, ship, hold)
show shipping
```

```sh
./brix run examples/shipping.brix
./brix why examples/shipping.brix --candidate ship
./brix run examples/shipping-input.brix --input examples/shipping-input.json
```

With 12 in stock, `ship` wins. Brix records which candidates were eligible,
and the settled result is `@Derived`. Independent verification of an audit
bundle can produce a separate `@Audited` receipt. Unsupported work, incomplete
search, and exhausted resource budgets surface as `Unknown`.

A persistent world binds one program to a revision history. It maintains
joins, aggregates, derived relations, and decisions incrementally as batches
of facts arrive. `world explain` traces a result to its inputs and candidates.
`world verify` independently replays the journal. The
[linked world](./examples/world-linked/) and [Atlas example](./examples/world-atlas/)
show typed relations, multi-stage decisions, and persistent queries.

## Compatibility and performance

Beta 1 and alpha.12 can take turns on a world that alpha.12 created. Alpha.12
cannot open a world that Beta 1 created.

Since alpha.11, BrixMS reuses the verified operator network when opening a
world from its source closure. On the recorded 300-song Studio fixture, median source-bound reopen
fell from 1,036 ms to 424 ms in the final paired series. Those measurements
apply to that fixture and its recorded conditions. The
[Studio performance report](./docs/performance/next-release-studio-latency.md#alpha11-implementation)
also records the remaining edit latency work.

[The world tooling guide](./docs/world-profile.md#synthetic-cli-timings)
reports synthetic measurements for source-only model validation, description,
and scoped named queries. BrixMS is pre-release software for bounded policies
and settlement workflows. The [beta contract](./spec/Beta_Contract.md) and
[semantic status ledger](./spec/SOC_Semantic_Laws.md) define the evidence and
execution guarantees supported today.

## Integrate or contribute

- [Language guide](./docs/brix-language.md) for types, inputs, and decisions.
- [World profile](./docs/world-profile.md) for persistent relations, queries,
  batches, and evidence.
- [Stdio protocol](./spec/adr/ADR-0044_Serve_Protocol.md) and
  [Python client](./bindings/python/README.md) for embedding.
- [Alpha.10 release notes](./docs/planning/alpha10-release-notes.md) for
  optional joins, filtered counts, and compact physical storage.
- [Contributing](./CONTRIBUTING.md) for formatting, lint, and test gates.

BrixMS continues Tony Reijm's Brix formalism and its earlier open-source
implementations. The [scientific article outline](./docs/BrixMS_Scientific_Article_Outline.md)
covers its Settlement-Oriented Computing foundations and lineage.

Licensed under [Apache-2.0](./LICENSE).
