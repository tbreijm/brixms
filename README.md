# BrixMS

[![CI](https://github.com/tbreijm/brixms/actions/workflows/ci.yml/badge.svg)](https://github.com/tbreijm/brixms/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tbreijm/brixms?include_prereleases&sort=semver&label=release)](https://github.com/tbreijm/brixms/releases)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](./LICENSE)

**One model. Verifiable change.**

BrixMS is a language and runtime for building executable models of changing systems.
Describe a world once. Simulate a change, commit it under the same rules, and
independently verify what happened.

A person or an AI agent can propose a change. **You define what the system may accept.**
In Beta 1, a managed world can require evidence of authorization before a change
and proof that the resulting state satisfies its policy.

[Try Beta 1](#try-beta-1) · [How it works](#how-it-works) · [Build with BrixMS](#build-with-brixms) · [What's coming](#whats-coming-in-beta-11)

## Can we retire a supplier while parts still depend on it?

Supplier A reports an outage. Two parts, a bolt and a nut, still depend on A.
An agent proposes removing A. BrixMS refuses the change and identifies a reference
that would break.

In this Beta 1 run, the policy requires every allocation to point to a certified
supplier at completion. Retiring a supplier requires proof that no allocation
still points to it at the start of that commit.

| Stage | What happened in the supplier run |
| --- | --- |
| **Decide** | Brix rejected preferred supplier C because it lacked certification. It selected B and recorded why. |
| **Simulate** | Given the goal “replace A with B,” the planner found five edits that fit into two commits. The live world stayed at revision 2. |
| **Commit** | Revision 3 moved both allocations to B. With no references left to A, revision 4 retired A. |
| **Verify** | Both committed states matched the simulation. The independent verifier accepted both transition records and rejected a modified proof. |

The application passed the decision to the planner as a migration goal.
BrixMS worked out which references to replace and when it could safely retire A.
Deleting A in the first commit would have violated the policy, even if the final
state looked identical.

<details>
<summary>See the Brix decision that chose the replacement</summary>

```brix
input certified_b: Bool
input certified_c: Bool

propose prefer_c() priority 1 when certified_c = "C"
propose use_b() priority 2 when certified_b = "B"
commit replacement from (prefer_c, use_b)
show replacement
```

With `certified_b = true` and `certified_c = false`, only `use_b` is eligible.
Here `commit replacement` settles a decision. Updating the persistent world is a
separate operation. The decision audit and the migration records can each be checked.

</details>

## Try Beta 1

Download the [v0.1.0-beta.1 prerelease](https://github.com/tbreijm/brixms/releases/tag/v0.1.0-beta.1)
for macOS on Apple Silicon or Linux on x86-64. It includes the examples below.

```sh
VERSION=v0.1.0-beta.1
TARGET=aarch64-apple-darwin # use x86_64-unknown-linux-gnu on Linux x86-64
ARCHIVE="brix-${VERSION}-${TARGET}.tar.gz"
curl -fLO "https://github.com/tbreijm/brixms/releases/download/${VERSION}/${ARCHIVE}"
curl -fLO "https://github.com/tbreijm/brixms/releases/download/${VERSION}/${ARCHIVE}.sha256"
shasum -a 256 -c "${ARCHIVE}.sha256" # on Linux, use sha256sum -c
tar -xzf "${ARCHIVE}"
cd "brix-${VERSION}-${TARGET}"
BRIX=./brix
"$BRIX" --version
```

Or build it from a source checkout. Install [Rust with rustup](https://rustup.rs/);
the repository pins the toolchain.

```sh
cargo build --locked --release -p brix-cli
BRIX=./target/release/brix
"$BRIX" --version
```

**Upgrading from alpha.12?** Back up the entire world and stop older processes
that have it open. Alpha.12 cannot open worlds created by Beta 1.
Read the [operator notes](https://github.com/tbreijm/brixms/blob/v0.1.0-beta.1/docs/planning/beta1-release-notes.md)
before upgrading.

### Explain a decision and check it independently

The [shipping model](./examples/shipping.brix) has 12 units in stock.
Expedited shipping needs 50. Standard shipping needs 10 and takes priority
over holding the order.

```sh
"$BRIX" run examples/shipping.brix
"$BRIX" why examples/shipping.brix --candidate ship
```

The result is `ship = Ship @Derived`. The explanation shows the guard
`stock >= threshold`, the values that made it true, and why `ship` won.

Create an audit bundle and replay it against the expected identity of the
unchanged example. In your own application, obtain the expected program ID
from a source you trust independently of the bundle.

```sh
DEMO=$(mktemp -d)
"$BRIX" audit examples/shipping.brix --bundle "$DEMO/shipping.bundle"
"$BRIX" verify --expect-program 3a815590c807a8af7e7756d8f0edef99a4938e15830de282b24949fe88ba0d5e \
  examples/shipping.brix "$DEMO/shipping.bundle"
```

The verifier reports `status: audit-bundle-verified` on success.

### Change the facts and revisit the past

The [Atlas model](./examples/world-atlas/) links order lines to quotes, reviews,
and dispatch decisions. Keep the same `BRIX` setting.

```sh
WORLD="$(mktemp -d)/atlas"
"$BRIX" world init "$WORLD" examples/world-atlas/atlas.brix
"$BRIX" world batch "$WORLD" examples/world-atlas/seed.json
"$BRIX" world explain "$WORLD" o1 --decide atlas::dispatch
"$BRIX" world batch "$WORLD" examples/world-atlas/retract.json
"$BRIX" world decide "$WORLD"
"$BRIX" world explain "$WORLD" o1 --decide atlas::dispatch --rev 1
```

At revision 1, order `o1` ships with a quote of 12. Removing its two lines
withdraws the quote, review, and dispatch together. The first explanation
shows the candidates. The historical query retrieves the original winner
and value after the inputs have gone.

### Run the supplier example from source

The [supplier test](./crates/brix-kb/tests/supplier_example.rs) goes through every
stage in the table above. It settles the decision shown there, plans and commits
both revisions, and has the independent verifier check each record.

```sh
cargo test --locked -p brix-kb --test supplier_example
```

## How it works

### Settlement determines what the world accepts

A **world** holds typed facts, relationships, rules, and a history of revisions.
As inputs change, BrixMS incrementally maintains derived views and decisions.
**Settlement** is the point at which the system accepts a decision or a change
under those rules. Simulation leaves the current revision untouched. At commit
time the managed writer checks the actual starting revision and policy again.

That boundary matters. If your system owns approvals, committing an approval
makes it effective there. Recording a supplier outage establishes that the
system accepted a report. Whether the supplier is actually offline still
depends on the source.

### Evidence-bearing types and proof-carrying judgments

Brix distinguishes three questions. Does an expression have type `Bool`?
Did it evaluate to `true`? Does this particular change satisfy the policy?
Each requires its own evidence.

| Grade | What it establishes |
| --- | --- |
| `@Derived` | The runtime computed a result, such as a selected shipping decision. |
| `@Audited` | The kernel checked how the claim is put together, while some of its basic steps are still open. An independent replay of a decision also issues a separate `@Audited` receipt. |
| `@Proven` | The proof kernel checked a supported judgment with all required proof obligations discharged. |

For example, `brix check` can prove that `42` is an `Int`. A refinement such as
`type PositiveInt = { x: Int | x > 0 }` also requires checking a predicate.
The checker reports when a runtime check supplied that evidence.

A runtime decision stays `@Derived` after audit. A finite decision that runs out
of evaluation budget returns `unknown`. See [evidence grades](./docs/brix-language.md#6-epistemic-grades-and-honest-status)
and the [semantic laws](./spec/SOC_Semantic_Laws.md).

### Category theory does practical work

A checked **schema mapping** describes how entities and relationships in two
models correspond. BrixMS can read target data through a source schema (Δ),
construct target data and merge identities the mapping equates (Σ), or build
compatible families of source records (Π).

For migrations, the **chase** applies rules until the required rows and links
are accounted for. The planner searches for a permitted sequence, trying
fewer commits first. A **blocked** plan names an obstacle. An **unfinished**
search ran out of resources before it could settle the question. Beta 1 allows
up to 64 steps. Above 10 steps the planner tries at most 5,000 simulated units. See the [mapping tests](./crates/brix-kb/tests/categorical_mapping.rs)
and [planner limits](https://github.com/tbreijm/brixms/blob/v0.1.0-beta.1/docs/planning/beta1-release-notes.md#limits).

## Build with BrixMS

- **Give agents structured context.** Use `brix describe` to expose types and
  dependencies and `brix check` to validate edits. Your application controls
  who can call the writer and perform external actions.
- **Embed decisions.** Use [the Brix language](./docs/brix-language.md),
  the [Python client](./bindings/python/README.md), or
  [`brix serve --stdio`](./spec/adr/ADR-0044_Serve_Protocol.md).
- **Maintain a live model.** [Load and query relational worlds](./docs/working-with-worlds.md),
  preview batches, and [trace decisions to their inputs](./docs/world-profile.md).
- **Manage transitions.** Initialize a policy-managed world from Rust.
  Use `brix world transition` to preview, plan, execute, and verify changes.
  The [CLI tests](./crates/brix-cli/tests/world_transition.rs) show the request formats.
- **Verify independently.** Build the separate verifier with
  `cargo build --locked --release -p brix-csets-oracle`. Supply a trusted
  starting revision and the [required evidence](https://github.com/tbreijm/brixms/blob/v0.1.0-beta.1/docs/planning/beta1-release-notes.md#independent-verification).

The [beta compatibility contract](./spec/Beta_Contract.md) covers the finite-decision
profile. Rust APIs, kernel internals, and experimental proof features can change.

## What's coming in Beta 1.1

The goal is to **build BrixMS under its own control**. AI agents would work
within explicit grants and budgets that owners can withdraw. A compiler
written in Brix would reproduce itself byte for byte. The release policy
would produce a go or no-go decision anyone could verify.

These are roadmap goals. Performance claims will follow measurement.

---

BrixMS builds on Tony Reijm's Brix formalism and
[Settlement-Oriented Computing](./docs/BrixMS_Scientific_Article_Outline.md).
[Contributing](./CONTRIBUTING.md) · [Apache 2.0](./LICENSE)
