# Lean migration refutation profiles

Set `"refutation_profile": "lean_fd_v1"` in the migration spec to require
a Lean check whenever plot or migration-log verification reports a
contradiction. The goal and optional spec reference cover the profile. A
changed profile uses a new expected goal and intent. Omission selects the
historical replay profile and preserves historical document encodings.

Build the CLI with the checker by installing the pinned Lean toolchain and
running the following command. The build kernel-checks the Lean source with
warnings treated as errors, compiles the checker and embeds the resulting
executable. `BRIX_LEAN` selects the toolchain at build time. Execution uses
the embedded checker.

```sh
cargo build --locked -p brix-cli --features lean-chase-refutation
```

## Direct key-FD profile

This profile covers original-goal key-FD contradictions on rigid `Str`
fields. The terminal witness must name two source-rule occurrences at the
original pin. A source key comes from either a rigid source projection or
an existential tied to its source rule and row. An existential key can
establish a specific key in this checker only through an original declared
EGD of the form `R(k) → k = "fixed"` with an unrestricted single row in
the body. The checker verifies the claimed relation, key, field and distinct
values against obligations projected from the selected sources.

The current bridge checks the original unbound intent and accepts the
source-rule and EGD shapes above. A case beyond the fragment, a missing
checker or a checker failure yields a refusal. A metered interruption
yields `Unfinished`. The independent oracle reports this profile as outside
its own verification capabilities.

## Typed equality trace profile

Set `"refutation_profile": "lean_trace_v1"` to check a sequence of
original declared key EGDs leading to a key-FD contradiction. This fragment
admits source rules with source-projected or Skolem keys and rigid `Str`
head fields. An EGD may join several body atoms on variables of the same
relation-key sort and test literal `Str` fields. At least one equality
operand is a key variable. Its other operand is a key variable of that
sort or a rigid key literal. Target TGDs, denials, revisions, retires,
rewires and operator assignments are outside this fragment.

The producer and independent replay allocate a Skolem label away from
occupied keys and declared rigid key literals of its relation. They try
the usual birth label followed by `-1`, `-2`, and so on. This gives a
satisfiable source witness an admissible key when its usual label collides.
The Lean checker interprets each null as the key of one joint source-head
witness. A rigid key is a separate constructor. Its text can equal a
source key or generated label without implying a logical equality.

The bridge selects source occurrences from fired rules and the terminal
clash's sources. It also supplies the original declared EGDs and the
recorded equality prefix. Lean checks the body of each instantiated EGD
against the currently known rows and derives its equality before updating
any key. Fields from different occurrences can satisfy a guard at a shared
key by catalogue row uniqueness. The final check proves that distinct
rigid strings occupy one field at the same forced key, whether that key
has a rigid name or is still existential. A body guard needs support from
the selected pinned-source obligations. A retained destination row alone
does not supply a proof premise. The bridge requires the unbound intent
at the original destination pin, with no enrolled source pins.

`declaredTraceSound` proves refutation of every legal concrete target
satisfying the original inputs that support these premises. Its invariant
interprets every projected row in a model of the source obligations and
preserves that interpretation at every accepted equality. It uses
`propext`, `Classical.choice` and `Quot.sound`.

## Proof and integration boundary

`declaredRefutationSound` proves that acceptance rules out a legal concrete
target of any declared input set that supports the checked premises.
`selectedPremisesAdequate` shows that choosing verified memberships from
the original scope preserves every legal solution. `modelAdequacy` obtains
one target row witnessing the source rule’s joint head. `forcedKey` derives
key equality, and `concreteRowsFunctional` derives the key FD from uniqueness
of the keyed row and its fields. The theorem uses Lean’s standard
`propext` and `Quot.sound`.

The Rust bridge is trusted for authenticated pin reads, typed catalogue
admission, source and rule membership and the exact wire-to-Lean encoding.
Both the producer and public migration-log verifier call the checker before
reporting a contradiction under this profile. Production execution also
trusts the pinned compiler, generated executable and runtime.

The proved slice is refutation. Lean checks the equality prefix as logical
implications over selected source obligations. Rust still checks canonical
scheduling and complete replay, and checks satisfaction on the concrete
published target. General chase matching, target TGDs, saturation, resource
accounting and grounding require their own refinement proofs.

```sh
cargo nextest run --locked -p brix-kb --features lean-chase-refutation \
  --test categorical_migration_constraints -E 'test(lean_fd_profile) | test(lean_trace_profile)'
```
