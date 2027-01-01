# BrixMS 0.1.0-beta.1

Beta 1 is a prerelease. Before you use it on a world that alpha.12 has open, stop that process first; the reason is below. Back up a world as a whole.

## Changes for operators

- A managed world binds the original schema and policy documents, including named grants, to its program. Requests previewed under a different grant cannot be reused even when the rows and world name match.
- Gated legacy transition documents are refused at initialization, preview, publication and verification. Use a managed proof policy with explicit authorization and integrity roles. Issue credentials separately through the owner entry point. Ungated structural transitions remain available.
- Protected grants resolve a digest-bound permits document. The writer checks subject scope, immutable values, and successor obligations before a unit advances the world. The Rust admission entry point for protected grants is `admit_schema2_with_permits`. Derived successor keys use the canonical `brix.world.policy-replacement@1` document and chase birth digest.
- A permit is a standing grant. It allows its change each time the change is requested, not once.
- An adoption document carries no signature. Whoever may call the writer may also write one, and may name another class of the same log as long as that class fired there. Restrict who can call the writer accordingly.
- The writer checks each successor obligation against the row at that step and requires the replacement in the final result. Removing a newly added row later in the same unit can no longer erase that obligation. The net change is checked separately.
- Authorization formulas respect nested variable bindings when identifying credential relations. Reusing a variable name inside a quantifier no longer marks the outer relation as a credential.
- Plans retain gate obligations for individual steps, the net change and the final integrity check. An empty gate list is omitted to preserve the existing encoding. Enrolled sources with obligations have their own replayable chase logs.
- Impact analysis charges the caller's work budget for each gate, guard and denial registered, as well as for evaluating standing claims. The Rust function `resolve_projection_inventory` now takes a mutable meter and returns `Result<Run<(Inventory, Inventory)>, DepError>`. Exhaustion returns an unfinished run. A state-only authorization claim reports whether a pin meets a parent precondition. A finish claim reports whether the pin meets that integrity requirement. Neither conveys authority to publish. Row-triggered gates and template guards require an edge.
- A migration goal that declares its replacements out of order now replays. Earlier builds published such a goal, then refused their own record. Production derives the finish requirement in canonical order.
- Production refuses an adoption document that no adoption names, including when the goal has no source rules.
- A gate that refuses a change now outweighs one that cannot be decided, whatever the two are called. The writer and the planner used to stop at the first gate they could not decide, in the order of the gates' names. A plan could then stay unfinished although one exists, and a refused change could be reported as undecided. Nothing was accepted that should have been refused.
- The planner also continues past a unit it cannot decide, to see whether the units after it can succeed at all. If they cannot, it tries the next schedule instead of giving up.
- The planner no longer calls a goal blocked because it ran out of budget or disk space while trying out a unit. The first is now an unfinished plan and the second an error.
- A goal that needs no change is still judged by the policy's finish gates. If one of them cannot be decided, the answer is now unfinished instead of blocked, and the same holds when a completed migration is checked. The independent verifier used to skip these gates in that case and called the goal satisfied.
- Lowering a program now works out each operator's field types once. The time was quadratic in program size. A studio program with 3,436 operators lowers in about 18 ms instead of 3.3 s in a release build. The result is unchanged.
- A world no longer slows down with its number of commits. Each commit still writes one pack, and the writer now merges 32 packs of similar size into one when that many have collected. Every node is kept, so history and old revisions read as before. `brix world gc` is still the way to remove what no revision needs. An existing world catches up by one merge for each commit. The pack format is unchanged.
- `brix world gc` removes nothing until it has read every node that the kept revisions and the current state need, and has read the new packs back. It used to take whatever a damaged index or a missing pack hid for garbage, and could remove history that was still intact. It now stops, removes the copies it made and leaves every old pack in place. A damaged index is named in the message and is made again from its pack once it is deleted. A missing pack has to come back from a backup. The fault is older than Beta 1.
- `brix world gc` also stops when the record of a revision is missing (`revisions/N.json`). It used to take that for history dropped on purpose. The Rust function `compact_history` now notes exactly which records it removed. After an older version used it, or after it was cut off, `gc` can stop because of that. Then call it again with the same revision, or give up that history with `--keep-revisions`.
- `gc` and `compact_history` check the files that say what has to be kept before they remove anything. `HEAD` must match its revision record. Each record must match the receipt of its commit and the record that comes after it. The list of pins and the marker of the last collection (`objects/GC_EPOCH`) now have a checksum, and the marker names a revision of its history. A damaged file, or one from a copy of the world that went on differently, used to pass for permission to remove more, and rows could be lost that the right file would still have needed. A second copy of the marker (`given-up.copy`) takes over when the marker is lost, damaged or rewritten by alpha.12, which leaves half of it out. Only if both are unusable does `gc` stop, and `gc --keep-revisions` then replaces them. It accepts no more revisions than are still there.
- This holds for one wrong file at a time. If several of these files are replaced together, for example by part of a backup, `gc` cannot always tell. Restore a world as a whole.
- A Beta 1 session that stays open while `gc` runs also notices it when the marker is lost or is put back to an older one, whatever it reads in between. It used to rely on the marker alone, and its next commit could then need data that was gone, so that the world did not open any more. The same could happen with the right marker in a session that had to compute its state again when it opened the world, because another version had written it. Such a session now computes it once more after a collection.
- `gc` no longer stops when `state-cache.json` or `idempotency.json` names something that is not there, and a world opens in that case too. Both are caches that are made again when needed.
- Without `--keep-revisions`, `gc` keeps every revision that can still be read in full. So the space of a revision that was pinned while older history was dropped, and then released, is only freed by the next `gc --keep-revisions`. Plain `gc` used to free it.
- The next merge of packs finishes one that was cut off. The list of packs it removes then (`objects/PACKS_RETIRED`) has a checksum too. A damaged list, or one that names no pack that took over, removes nothing.
- `brix world gc` works again on a world whose older history was dropped with `--keep-revisions`. It used to report a missing node there.
- Checkpoint pins, which are set from Rust, now protect a revision in every case. Two open sessions no longer overwrite each other's pins. `gc` and `compact_history` read the list from disk and stop if it cannot be read, or if the record of a pinned revision is missing. A second copy of the list (`pins.copy`) protects a pin when `pins.json` is damaged. Older versions do not know that copy: a pin that alpha.12 releases stays until Beta 1 releases it, and a pin that alpha.12 set has no copy until Beta 1 changes the list. A revision whose history was already dropped can no longer be pinned. These faults are older than Beta 1 too.
- The Rust functions that count nodes and list packs take into account that another process may have merged the packs. `FileNodeStore::node_count` now returns a `Result`, because a pack that cannot be read used to be left out of the count without a word.
- Looking up a node in a world with many packs uses one table in memory instead of asking each pack.
- Stop older programs before Beta 1 commits to a world they have open. An alpha.12 process does not notice that packs were merged and reports a missing file until it opens the world again. The same already applied to `brix world gc`. After that it can read and write the world as before.
- Alpha.12 cannot open a world that Beta 1 created. It reports an unsupported execution profile. A world that alpha.12 created stays usable by both, also after Beta 1 has committed to it, collected its garbage or upgraded its program.
- A request for dispatch or decision evidence waits up to half a second for the writer lock, as a commit does. It used to be refused at once.
- On a Mac, a commit empties the drive's cache 3 times instead of 11. A one-row commit to a small world took 15 ms instead of 51 ms on the test machine. The guarantee is unchanged: an acknowledged commit survives a power cut, and an unfinished one leaves the previous revision intact. The scratch worlds that the planner deletes afterwards are no longer flushed at all.
- Use native dates for chronological comparisons. Finite decisions still lack string ordering. The compiler rejects `<` on strings, and `<=`, `>` and `>=` can fault at runtime.
- The CLI's `brix world transition init` creates a managed world without a policy. One with a policy is created from Rust (`proof_publication::v2::init`). The commands that judge by a policy, such as `match`, `plot` and `execute-next`, say so when it is missing.
- The verifier's program, `brix-csets-oracle`, is not in the archives. Build it with `cargo build --locked --release -p brix-csets-oracle`. It reads one fixture from stdin, writes the answer to stdout, and says on stderr why it refuses one. The answer itself names the reason only by its digest.
- The Rust workspace uses `0.1.0-beta.1` and the Python package uses `0.1.0b1`. The current runtime retains support for alpha.12 execution profiles.

## Independent verification

For a proof transition record, the oracle's `record` operation requires the record, a trusted base pin, parent rows, catalogue, Schema2 and its dependencies. Supply these additional inputs to bind the evidence to the base.

- The required `world` input uses `brix.oracle.world@1`. Its body contains `world_id` and `program_hex`, the lowercase hex of the exact retained `transition-proof-policy.json` bytes. The oracle compares the embedded Schema2 and reconstructs the manifest.
- After genesis, supply `revision` as `brix.oracle.revision@1` with the body from `revisions/<base revision number>.json`. The oracle rebuilds relation roots and counts from the rows and checks the revision digest. At genesis it checks the empty state and genesis digest. If fixture roots are listed, they must include the base.

A successful answer reports `manifest_checked` and `parent_checked`. The caller must establish trust in the base independently. Verification covers one transition. It does not judge how earlier revisions were published.

The oracle replays direct steps and credential issuance. It reproduces guarded `Unique`, `Explicit` and `ForEach` expansions, including fresh keys, referenced rows and declared preserved aliases. It compares the ordered rules and intermediate results.

- The verifier reconstructs row, every-unit and final integrity reports. The request digest binds the declared order of the finish constraints and final goal. It checks the request, subject, snapshot, read footprint, evidence and certificate.
- Formula gates may combine comparisons, conjunction, disjunction, implication and both quantifiers. The verifier evaluates the formula, builds the canonical proof term and applies the policy's own limits for nodes, extent rows, steps and depth. Integers, strings and native dates support all six comparisons. Booleans support equality and inequality.
- For finite decision gates, the verifier runs the program itself, then passes the retained audit bundle to the public bundle checker. The bundle must settle the proposal that the verifier computed. A genuine bundle for another proposal is refused.
- Finish checks cover dependencies, denials and equalities in both the read-only specification and the final goal. Each final goal constraint body or head must have 1 to 32 atoms. The verifier infers variable types from the catalogue and rejects a variable used as both a key and a string. It also checks revisions, frames, presence, absence and keyed or existential source-to-target witnesses.

### Migration history and retained intent

A migration record retains its goal and any adoption documents. Supply `history` as `brix.oracle.history@1` to verify them. Its `revisions` list holds the body of every ancestor needed, contiguous and ending just below the base. Its `snapshots` list holds `{seq, rows}` for each pin the goal or an adoption reads. The oracle follows the digest chain back from the base and rebuilds the relation roots of each snapshot. A successful answer reports `intent_checked`.

The oracle derives the finish requirement and final obligations from the retained goal. It refuses a request that omits or changes any of them. It replays each adoption at its own base under the adoptions agreed before it, and the adopted class must have fired there.

`verify_plan` requires `world` whenever a `policy` is supplied, and `revision` and `history` back to the goal's pins, whether or not the plan relies on adoptions. The policy must be the one the world was initialized with. The revision numbers, digests and world identities in the plan, and its `now`, `frame` and source rows, must be those of the pins that the plan names. The answer then says `inputs_checked: true`. `plot` compares what it is given. It still requires every document an adoption refers to as an object in the fixture.

### Selection guards in plans

With Schema2, both `plot` and `verify_plan` expand each triggered `Unique`, `Explicit` or `ForEach` guard on the unit parent. Each unit must match the complete ordered expansion, including unchanged fields and referenced rows. A guard may apply to an intermediate step even when its effect disappears from the net change.

A fresh key names the exact revision it is created at. The planner uses the supplied intent target for the first unit. The revision that a later unit starts from does not exist yet, so a schedule that creates a fresh key there is rejected and the search continues. If no other schedule works, the plan is blocked. Publish the earlier units, then plan again from the new revision. Production follows the same rule.

### Formula gates in plans

The independent planner applies the policy's proof limits to every formula gate, for a formula that fails as well as for one that holds, since both need a proof. A gate that cannot be decided within the limits, or that reads a missing row, is undecided. A unit that any check refuses is refused, even if a gate on it is undecided. Otherwise an undecided gate leaves the unit open, and a plan that needs an open unit is unfinished. Production follows the same rule, and the names and the order of the gates make no difference to either. A test compares the two planners on random policies.

### Decision gates in plans

The independent planner uses the finite decision source and input bindings for `plot` and `verify_plan`. The Studio comparison exercises the same program as the writer. With Schema2, gates come from the admitted policy. In a standalone plan fixture, supply a `decision` field containing the tagged `decision_allows` requirement in place of `formula`.

Supported programs have one commit pool containing all proposals, distinct priorities and Boolean results. Guards can use Boolean inputs, literals, equality or inequality against string, nonnegative integer or Boolean literals, and conjunctions. The verifier accepts up to 2,048 tokens per program, 64 proposals and 32 tests per guard. It rejects comments and string escapes.

The oracle checks the profile and resolves fixed fields, subject fields, paths and incoming counts against the appropriate snapshot. Unsupported programs are refused. The same limits apply to decision evidence in records, where native date inputs are also refused.

## How this version was checked

All workspace tests, the lints, the dependency checks and the packaged archive pass on macOS (Apple silicon) and on Linux. The tests with the Lean trace checker, the Studio cutover and a 5,000-row scale test ran on macOS only.

Independent reviewers attacked the storage code, the planner and the faster lowering before the release. They found faults that could lose intact history through `gc`, `compact_history` or a session left open during a collection, and two wrong answers about finish gates. All are fixed, and every fault has a test that fails on the code before its fix.

- Every storage node of two small worlds is lost in turn. `gc` notices each loss and removes nothing, except where only a cache needed the node.
- Every byte of `HEAD`, both pin lists and the marker is damaged in turn, and samples of the revision records. Each file is also swapped for one from a copy of the world that went on differently. After the right file is put back, everything is still there that it would have kept.
- A reviewer tried 2,051 swapped files, 453 sessions open across a collection and 120 long runs in turn with alpha.12. Nothing was lost.
- Another reviewer attacked the release as a whole. The verifier and production refused the same 3,364 altered plans, and accepted only the 57 that decode to the original. They accepted none of 80 false completions, 111 altered projections and 15 attempts to use an adoption document from elsewhere. Programs were killed at random moments during batches, collections and imports, and no acknowledged commit was missing.
- The planner was compared with a plain search on 6,000 random goals, production with the independent verifier on 186 random worlds, and the lowering with the one before it on every program in the repository and 7,812 variants. All agreed.
- The verifier refuses two published records and a plan when any single field is changed or left out. The one exception is the caller's own name for a request in a record without gate reports.
- Alpha.12 and Beta 1 produced the same digests for 45 commits to an example world, apart and taking turns, and verified each other's audits.
- On copies of a world with 8,122 packs, all 145 relations read the same before and after merging, and no node was lost. This ran on an earlier commit (`c7af67c`) and was not repeated.

## Limits

These limits remain. Each one produces a refusal or a blocked plan, never an unchecked acceptance.

- Decision programs outside the supported subset cannot be verified independently.
- A goal that names the trace refutation profile cannot be verified independently.
- The planner blocks a removal when the same migration updates one of the rows it depends on.
- The verifier needs the Schema2 document that a world was initialized with. It cannot verify records from a proof policy built without one.
- A migration may have at most 64 steps. Replacing a motif takes two steps for each use, one for the motif and one for its directive, so 31 uses is the maximum. A larger migration is blocked with a named reason. With more than 10 steps, the planner stops as unfinished if 5,000 simulated units have not settled the answer.

`brix world transition verify` and `preview` answer `refused` with the kind `replay_limit` when `--limit kernel_steps` or `kernel_depth` is used up. The other limits answer `unfinished`. Both exit with 1.

Two checks are left to the caller, as in alpha.12.

- `brix world verify` binds the data of an audit bundle: its revision, program, roots and counts. It does not compare descriptive fields, such as the names of key fields or the profile, with the program. A bundle with only those changed still passes.
- A batch may give a row a `key` that differs from the field which the relation declares as its key. The row is stored under the given `key`, and two rows can then hold the same value in that field.

Three more limits concern damaged worlds and failed commits.

- No command rebuilds a world whose pack is lost for good. `gc` refuses it and a backup is the only remedy.
- If a commit fails while it writes its data and `gc` runs before that session tries again, the session can commit nothing more until the world is opened again. The world itself is fine.
- If the marker or its copy is replaced by one from a copy of the world that dropped more history, `compact_history` can make revisions unreadable that are still there. The next `gc` makes them readable again.
