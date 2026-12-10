# Alpha.12 Plan workflow measurements

## Multi-view reads

A synthetic world held 2,000 input rows partitioned across 244 maintained views.
Both paths used the same debug binary and read all rows in each view at the
same revision. The comparison sorted entries before checking parity because
multi-view pages follow persisted trie order. Typed entries and exact counts
matched on every run.

| Read path | Wall time in seconds | Median |
|---|---:|---:|
| One `world query --typed` process per view | 55.083, 54.080, 54.601 | 54.601 |
| One `world query-many` session | 0.277, 0.269, 0.276 | 0.276 |

The first result in a multi-view response includes open time, whether the
program was compiled or reused from the process cache, and how many pack
indexes and node reads the open needed. Later reads validate the packs they
access.

## Batch transport

One macOS debug-build comparison used a 287,780,098-byte JSON batch containing
one million upserts for 1,000 unique keys. Each key carried a 192-byte string
and each repetition was identical. Both runs committed 1,000 changed keys.

| Batch reader | Peak RSS from `getrusage` | Wall time |
|---|---:|---:|
| Whole-file JSON tree and canonical buffer | 2,330,640,384 bytes | 11.54 s |
| Operation-at-a-time JSON decoding and incremental digest | 444,301,312 bytes | 18.17 s |

This workload isolates the cost of transporting duplicate-heavy batches.
Distinct operations still require memory through normalization and commit
staging. A hard batch budget and peak memory for two concurrent Plan replays
need separate qualification with a pinned Plan snapshot.
