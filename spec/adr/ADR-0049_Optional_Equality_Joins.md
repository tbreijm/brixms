# ADR-0049 — Optional equality joins in world relations

Status: Implemented for the local alpha.10 candidate. The grammar below defines its supported implementation profile.

## Model and surface

Studio's belief decision needs a result for every layer subject, including those with no confirmed run. The author supplies both projections. The matched projection can read either binding. The missing projection can read only the left binding. Both produce the same field names and resolved field types. This permits the model to express absence with its own named sum and distinguish an empty string payload from a missing run.

```brix
config Confirmation = ConfirmedRun(Str) | NoConfirmation

rel derived confirmation_by_subject =
  select { id: s.id, confirmation: ConfirmedRun(c.run) }
  from s in layer_subjects
  optional c in live_confirmed on s.id == c.subject
  otherwise { id: s.id, confirmation: NoConfirmation }
```

Admit one left relation and one optional right relation, including previously derived relations. Both aliases must be distinct. Admit one or more typed field equalities between opposite bindings, combined by conjunction. Match the complete equality tuple. Reject unsupported predicates, grouping and additional bindings in this profile. A filtered right-hand relation can express right-local eligibility before testing presence. Recognize optional and on in clause position and reuse the existing otherwise token.

For each left row with any matching right rows, evaluate the matched projection for every matching pair. For each left row with no matches, evaluate the missing projection once. The output is the set of distinct projected records. Two distinguishable right rows may therefore yield one visible output row when the projection drops their distinguishing fields. Choose a right identity field in the projection when distinct matches must remain visible. Repeated or overlapping projected rows retain the existing union support semantics. Retracting one witness removes a visible record only after its last support disappears. The missing projection resumes when the last matching right support retracts. A new left row arriving after a matching right row immediately takes the matched branch.

## Lowering, identities and evidence

Bind the two source outputs once. Feed the same pair of bindings and equality keys to an EquiJoin and an AntiJoin. Project the matched schema from the former and the missing schema from the latter. Combine the projections with UnionDistinct. The two branches are mutually exclusive per left row but may produce equal records from different left rows. Ordinary disjoint keyed union would wrongly refuse those results. Each new source occurrence gets the usual module resolution, reachability and cycle checks, including the negative dependency on the optional relation. Link the constructors and helper dependencies in both projections.

Reuse the existing world sum value representation, canonical projection comparison, typed evidence and persisted operator schemas. Continue to bind the program identity to both projections, source names and the match predicate. Validate that changing only the missing projection changes the program identity and its answers on unmatched input. Old programs retain their existing DAGs and frozen identity vectors. The absent branch has a left witness at a pinned revision and a zero-support condition at the matched key. Evidence must never invent a right-hand fact to justify absence.

Both match indexes and the distinct support index can cost space. Measure their combined cost against Studio's maintained workaround. The language feature alone supplies no performance guarantee.

## Authorization and acceptance

A scoped execution must resolve the entire input closure of both sources and evaluate presence in the authorized input partition. A right row visible only in another tenant cannot suppress local absence. If the host cannot authorize either required dependency, refuse the query. Apply existing work, output and match limits to the lowered plan and retain batch atomicity.

Test hand-calculated outputs through zero, one, two, one and zero right matches, a right-key move, a left deletion, both insertion orders, equal projected values from independent witnesses, and a replacement within one batch. Include a self join with separate aliases. Compare incremental evaluation, cold reopen and independent snapshot evaluation. A hand-calculated fixture detects shared lowering mistakes. Verify pinned evidence, chunking, scoped execution, budget refusal and successful retry. Compare Studio belief, harmony-plan and lift-goal results with the original workaround over the same ledger prefixes, including uncovered entities. Record helper counts and measured costs separately.

This proposal composes existing equality, absence, set-union and sum-value contracts. An incompatibility uncovered with a governing law or frozen encoding requires the erratum procedure in CONTRIBUTING.md. The clause spelling, branch typing, supported equality fragment and operator composition are additive implementation decisions within the authorized alpha.10 build.
