# Working with relational worlds

Create a small task tracker, preview a batch that fails a check, then correct
it and commit it. The examples use an ordinary relational world. Your application
decides whether to proceed after a failed check. For policy-enforced changes,
see [managed transitions](../README.md#build-with-brixms).

Follow the [Beta 1 setup](../README.md#try-beta-1) and keep the same shell open.
Set `BRIX=./target/release/brix` in a source checkout or `BRIX=./brix` in an
extracted CLI archive. The examples use a fresh temporary directory.

## Give coding agents the model

A project hook can require `describe` at the start of every agent session
and load its JSON into context before work begins. Refresh the map when any
imported module changes and use `check` as the validation gate after a model
edit. Both commands run directly against source, including entry points that
only contain imports.

```sh
"$BRIX" describe examples/world-linked/main.brix --json
"$BRIX" check examples/world-linked/main.brix --json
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
The [world tooling guide](./world-profile.md#compiler-inspection-and-declared-checks)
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

"$BRIX" check "$MODEL_DIR/main.brix" --json
"$BRIX" describe "$MODEL_DIR/main.brix" --json
"$BRIX" world init "$MODEL_DIR/world" "$MODEL_DIR/main.brix"
"$BRIX" world checks "$MODEL_DIR/world" --json
```

An empty world passes this check. On a populated world, `world checks` returns
each check's severity, pass or fail state, count, sample rows, and a
revision-bound handle. Failed `error` checks give a nonzero exit status.
`warning`, `report`, and `info` findings are included in the output. Pass the
handle to `brix world explain DIR HANDLE --json` for the check details and
dependencies.

## Preview a failing change

Stage zero means a task has no stage. Try to add task `T1` at stage zero
and check the proposed state before writing anything.

```sh
cat > "$MODEL_DIR/draft.json" <<'JSON'
{
  "schema": "brix.world.batch@1",
  "expected_base_revision": 0,
  "idempotency_key": "draft-T1",
  "operations": [
    {"op": "upsert", "relation": "tasks::tasks", "key": "T1",
     "tuple": {"id": "T1", "stage": 0}}
  ]
}
JSON

"$BRIX" world check-batch "$MODEL_DIR/world" "$MODEL_DIR/draft.json" --json || test "$?" -eq 1
"$BRIX" world checks "$MODEL_DIR/world" --json
```

The preview reports one row in `tasks::missing_stage` and exits with status 1.
The shell accepts that expected status so you can continue. The second command
reads the stored world. It still passes with zero rows in the check at revision 0.

## Correct the task and commit

Give the task stage 1 and the revised request a new idempotency key.
Run the check and apply the same file only if the preview succeeds.

```sh
sed -e 's/"stage": 0/"stage": 1/' -e 's/draft-T1/create-T1/' \
  "$MODEL_DIR/draft.json" > "$MODEL_DIR/create.json"

"$BRIX" world check-batch "$MODEL_DIR/world" "$MODEL_DIR/create.json" --json &&
  "$BRIX" world batch "$MODEL_DIR/world" "$MODEL_DIR/create.json" --json
```

The batch names revision 0 as its expected base. If another writer advances
the world between preview and commit, review the new state and preview again.

## Read several relations at one revision

Use `world query-many` to read both relations from the same revision.

```bash
printf '%s\n' '["tasks::tasks", {"relation":"tasks::missing_stage","count_only":true}]' |
  "$BRIX" world query-many "$MODEL_DIR/world" --json
```

The command writes one typed result per request, including the exact row count.
Set `limit` to choose a page size and pass the result's `next_cursor` to resume
at the same revision. Multi-view pages use persisted trie order. A result for
an invalid item contains an error, and the command processes the rest of the
list.

The first result now contains `T1` at stage 1. The second reports zero
tasks with a missing stage. Both results should name revision 1.

## Load and retry batches

Load facts with an atomic [world batch](../examples/world-atlas/seed.json)
or use `brix world sync DIR --bindings bindings.json --json`. A
[SQLite binding file](./world-profile.md#sqlite-input-bindings) maps Brix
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

## Select checks and enforce input constraints

Use `brix check --deny-pruned-inputs PROGRAM` to catch inputs outside the world
program. For a smaller test world, pass `--modules tasks` to `world init` and
`--skip-unknown-relations` to `world batch` or `world check-batch`. `world check-batch`
evaluates the proposed state without committing. Repeat `--check NAME` to
choose which checks to evaluate. Use a qualified check name.

A declared check reports a finding. An input constraint rejects a write at
the point of entry. For example, this alternative declaration rejects
negative stages while leaving stage zero available for the missing-stage check.

```brix
rel input tasks: { id: Str, stage: Int } key id
  constraint stage_range where stage >= 0 message "stage must be nonnegative"
```

For data changes already known to the caller, use
`brix world sync DIR --changes BATCH.json --since-revision N`. The file uses
the ordinary batch envelope, and its base revision must match `N`.

## Query time intervals and reachability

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

## Upgrade a compatible program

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

The [norm citations example](../examples/world-norms.brix) checks references
from rules to a clause catalog. [Plan workflow measurements](./performance/alpha12-plan.md)
record timings for multi-view reads and peak memory for batch transport.
