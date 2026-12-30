# BrixMS 0.1.0-beta.1 candidate

This branch is for qualification. No Beta 1 release has been approved.

## Changes for operators

- A managed world binds the original schema and policy documents, including named grants, to its program. Requests previewed under a different grant cannot be reused even when the rows and world name match.
- Gated legacy transition documents are refused at initialization, preview, publication and verification. Use a managed proof policy with explicit authorization and integrity roles. Issue credentials separately through the owner entry point. Ungated structural transitions remain available.
- Protected grants resolve a digest-bound permits document. The writer checks subject scope, immutable values, and successor obligations before a unit advances the world. The Rust admission entry point for protected grants is `admit_schema2_with_permits`. Derived successor keys use the canonical `brix.world.policy-replacement@1` document and chase birth digest.
- The writer checks each successor obligation against the row at that step and requires the replacement in the final result. Removing a newly added row later in the same unit can no longer erase that obligation. The net change is checked separately.
- Authorization formulas respect nested variable bindings when identifying credential relations. Reusing a variable name inside a quantifier no longer marks the outer relation as a credential.
- Plans retain gate obligations for individual steps, the net change and the final integrity check. An empty gate list is omitted to preserve the existing encoding. Enrolled sources with obligations have their own replayable chase logs.
- Impact analysis charges the caller's work budget for each gate, guard and denial registered, as well as for evaluating standing claims. The Rust function `resolve_projection_inventory` now takes a mutable meter and returns `Result<Run<(Inventory, Inventory)>, DepError>`. Exhaustion returns an unfinished run. A state-only authorization claim reports whether a pin meets a parent precondition. A finish claim reports whether the pin meets that integrity requirement. Neither conveys authority to publish. Row-triggered gates and template guards require an edge.
- Use native dates for chronological comparisons. Finite decisions still lack string ordering. The compiler rejects `<` on strings, and `<=`, `>` and `>=` can fault at runtime.
- The Rust workspace uses `0.1.0-beta.1` and the Python package uses `0.1.0b1`. The current runtime retains support for alpha.12 execution profiles.

## Independent verification

For a proof transition record, the oracle's `record` operation requires the record, a trusted base pin, parent rows, catalogue, Schema2 and its dependencies. Supply these additional inputs to bind the evidence to the base.

- The required `world` input uses `brix.oracle.world@1`. Its body contains `world_id` and `program_hex`, the lowercase hex of the exact retained `transition-proof-policy.json` bytes. The oracle compares the embedded Schema2 and reconstructs the manifest.
- After genesis, supply `revision` as `brix.oracle.revision@1` with the body from `revisions/<base revision number>.json`. The oracle rebuilds relation roots and counts from the rows and checks the revision digest. At genesis it checks the empty state and genesis digest. If fixture roots are listed, they must include the base.

A successful answer reports `manifest_checked` and `parent_checked`. The caller must establish trust in the base independently. Verification covers one transition and does not establish the entire history.

The oracle replays direct steps and credential issuance. It reproduces guarded `Unique`, `Explicit` and `ForEach` expansions, including fresh keys, referenced rows and declared preserved aliases. It compares the ordered rules and intermediate results.

- For direct and finish requests without retained intent, the verifier reconstructs row, every-unit and final integrity reports for literal true and supported scalar comparisons. The request digest binds the declared order of the finish constraints and final goal. It checks the request, subject, snapshot, read footprint, proof term and certificate. Integers, strings and native dates support all six comparisons. Booleans support equality and inequality. The verifier requires a proof budget of at least eight steps, one node and one level of depth.
- Finish checks cover dependencies, denials and equalities in both the read-only specification and the final goal. Each final goal constraint body or head must have 1 to 32 atoms. The verifier infers variable types from the catalogue and rejects a variable used as both a key and a string. It also checks revisions, frames, presence, absence and keyed or existential source-to-target witnesses.

### Selection guards in plans

With Schema2, both `plot` and `verify_plan` expand each triggered `Unique`, `Explicit` or `ForEach` guard on the unit parent. Each unit must match the complete ordered expansion, including unchanged fields and referenced rows. A guard may apply to an intermediate step even when its effect disappears from the net change.

Fresh keys depend on the exact revision digest. The planner uses the supplied intent target for the first unit. If a later guard requires a fresh key, verification stops because the simulated parent has no independently reconstructed revision digest.

### Decision gates in plans

The independent planner uses the finite decision source and input bindings for `plot` and `verify_plan`. The Studio comparison exercises the same program as the writer. With Schema2, gates come from the admitted policy. In a standalone plan fixture, supply a `decision` field containing the tagged `decision_allows` requirement in place of `formula`.

Supported programs have one commit pool containing all proposals, distinct priorities and Boolean results. Guards can use Boolean inputs, literals, equality or inequality against string, nonnegative integer or Boolean literals, and conjunctions. The verifier accepts up to 2,048 tokens per program, 64 proposals and 32 tests per guard. It rejects comments and string escapes.

The oracle checks the profile and resolves fixed fields, subject fields, paths and incoming counts against the appropriate snapshot. Unsupported programs are refused.

## Release decision

**No-go.** Keep Beta 1 on `beta1/release-closure` pending independent verification of the remaining evidence.

- The record verifier still refuses retained migration intent, compound or quantified formula evidence and finite decision audit bundles. Migration verification needs to establish the source history and any adoptions.
- The independent planner cannot derive fresh keys for later simulated units. Its decision evaluation establishes schedule feasibility only. Publication requires independent verification of the settlement receipt and audit bundle.

The GPU changes and integration-test reorganization on the main checkout are outside this candidate.
