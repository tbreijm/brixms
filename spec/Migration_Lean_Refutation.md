# Lean FD refutation profile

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

## Certified fragment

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

The proved slice is refutation. General symbolic matching and substitution,
canonical scheduling, saturation, resource accounting and grounding require
their own refinement proofs. A successful legacy replay has the historical
status and carries no Lean claim.

```sh
cargo nextest run --locked -p brix-kb --features lean-chase-refutation \
  --test categorical_migration_constraints -E 'test(lean_fd_profile)'
```
