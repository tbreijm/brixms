# Declared EGD ordering in migration

New migration specifications can set `"egd_order": "birth_v2"` in the
`brix.world.migration-spec@1` body. When the spec is embedded in a goal, place
the field in `body.spec`. Omit the field for a historical goal. Omission
selects the historical order and retains the original canonical bytes. The
decoder rejects other values.

The spec digest covers the ordering field. The goal digest covers the inline
spec, and the bound intent names the resulting goal. A goal with a retained
`spec_ref` must reference the new spec digest when changing the order. The
producer, plan verifier, log verifier, and oracle all derive the order from
the expected goal. Existing plans continue to replay at their original goal.
Changing the profile requires replotting under the new goal and intent.

## Judgment

The equality-generating dependency (EGD) equates two terms of one sort. The
catalogue and the terms' body occurrences determine the sort of each equated
variable. A literal takes the sort of the variable it is equated with. A pair
of bare literals has sort `Str`. Admission requires every occurrence of an
equated variable to agree on its sort.

In `birth_v2` the logged pair is in increasing F1 value order. Constants
precede nulls, constants follow their scalar order, and nulls follow their
full birth identifiers. The first value in a merge is the representative. A
pair of distinct rigid constants instead yields a clash. The historical order
sorts the logged pair by text and gives rigid values priority when selecting
a representative.

## Preservation argument for the equality step

Fix a well-sorted chase state with an interpretation that satisfies the
retained rows and rules. Suppose a witnessed EGD body holds in that state.
Every model extending this interpretation must equate the images of both
head terms. If both terms are distinct rigid constants, the F1
interpretation of constants gives them distinct images and the EGD has no
such model. If at least one term is a null, replacing the larger
representative with the smaller one preserves the image of every affected
occurrence in those models. Taking the minimum in a total order is
associative, commutative, and idempotent. Thus every sequence of justified
unions within one class yields its least member, independently of generated
key prefixes and the order in which those unions were discovered.

For replay, assume an equal initial state, a fixed expected goal and pin, and
the same read and typing judgments. The first differing event cannot be
accepted because the verifier rederives that step and compares it with the
claim. Induction gives equality of the accepted event prefixes. The
terminal check also requires the replay to end at its own boundary.

These arguments concern the ordered equality and replay comparison. Applying
them to the whole migration implementation requires showing that row matching
preserves the typed constant and null identities, that substitution rewrites
exactly their occurrences, and that the scheduler enumerates all prior
eligible events. Migration now qualifies established nulls by both their
declared sort and their physical spelling. The row representation and
matcher's projection to abstract F1 values still require a refinement
argument, including the distinction between an occurrence of a null and a
rigid value of the same sort and spelling. A proof of the full scheduler
and provenance rules remains open.
