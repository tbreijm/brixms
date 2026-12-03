# Alpha.10 decision on conflicting proposals and input uniqueness

Alpha.10 retains atomic refusal when the final supports for one entity and one candidate propose distinct values. This applies even when another candidate would win on priority. Multiple supports for the same value are valid. A refused batch publishes no revision, evidence, or unrelated writes. Downstream consumers continue to see the last committed revision. The release adds no contested value, policy switch, persisted encoding, or program identity change for conflict handling.

## Studio album positions

If the modeled entity is an album slot, the existing declaration suffices.

```brix
rel input slots: { album: Str, position: Int, track: Str } key (album, position)
```

Each album has at most one current row at a given position. An upsert of another track at the same tuple replaces the occupant. Two albums may both have a position 1. Moving a track involves removing its old slot and writing its new slot. The slot key permits the same track in multiple slots.

If the modeled entity is a placement with a stable ID, Studio may need to reject a second placement that claims an occupied slot. A primary key on the slot would identify the two placements as the same row. A primary key on the placement ID preserves both identities but permits a collision. Adding the ID to the slot tuple also permits the collision.

## Proposed secondary uniqueness declaration

Reserve this design for a subsequent implementation. The following spelling is proposed.

```brix
rel input placements: { id: Str, album: Str, position: Int, track: Str } key id unique album_position (album, position)
```

A named constraint would apply within one input relation to an ordered tuple of one or more distinct key-eligible fields. Resolve and type-check each field at link time. Reject duplicate constraint names within the relation. Compare typed tuple components using input key equality. Bind the constraint name and ordered fields to a versioned schema identity, preserving existing program identities for declarations without constraints. Validate the final relation after all batch operations. A collision diagnostic should identify the relation, constraint and colliding primary keys in canonical order. Reopen and authoritative replay must validate the same invariant.

## Derived fanout and regression cases

Two confirmations can occupy distinct input keys and still match one subject in an optional join. If their projected run IDs differ and feed one candidate for the subject, the candidate conflicts. If their projections coincide, independent witnesses can support the same result. An input constraint can only enforce uniqueness on its declared tuple in its own relation.

- Retain the refusal tests in `crates/brix-kb/tests/world_p6_core.rs` and `crates/brix-kb/tests/r0_chunked_persist.rs`. Exercise both insertion orders, unrelated writes, a late conflicting chunk and a transient conflict resolved by the end of the batch. Compare a successful retry with a clean run and check the committed revision after cold reopen.
- For optional joins, add two matching right rows with equal projections, retract one, and verify continued presence. Try distinguishable conflicting values for one candidate and verify atomic refusal. Retract the old witness and install its replacement in one batch, in either order. Compare incremental and independent snapshot answers.
- Before shipping secondary uniqueness, exercise duplicate slots across distinct placement IDs, equal positions across different albums, updates, removals, slot swaps, unrelated writes and chunk boundaries. Verify deterministic diagnostic keys, atomic refusal, cold reopen and authoritative replay.

Any future contested policy needs an explicit ruling on candidate priority and downstream visibility, versioned identities and evidence, independent verification, and deterministic recovery after retraction. Alpha.10 keeps the existing single-value invariant.
