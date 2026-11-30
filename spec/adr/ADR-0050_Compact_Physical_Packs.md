# ADR-0050 — Opt-in compact physical packs

Status: Implemented for the local alpha.10 candidate with explicit opt-in.
Correctness qualification is recorded in the alpha.10 release notes. The
requested five-run Studio reproduction meets its 15-second/300-MB budget for
the pinned full workload. Default writes remain V1.

## Problem and identity boundary

The full Studio model retains both logical state and historical evidence. Its
physical V1 packs duplicate an 80-byte index record in the pack and its derived
sidecar. After eliminating redundant pair witnesses, the diagnostic workload
still writes approximately 425 MB. Dropping retained history or changing the
canonical network-state layout would change the contract being measured.

Compress opaque node payloads and reduce the derived lookup index instead.
Canonical serialization, node digests, trie structure, program identities,
revision preimages and evidence are unchanged. This framing is below semantic
serialization; it does not add a second semantic encoder. No dependencies,
unsafe code, canonical version changes or frozen-vector changes are required.

## Opt-in and compatibility

`WorldSession::enable_compact_storage()` is explicit and restricted to revision
zero. It checks writable access and the current disk HEAD under the writer
lock. The store persists an operational `objects/PACK_FORMAT` marker; subsequent
opens and garbage collection preserve that writer mode. Existing genesis V1
packs may coexist with V2 packs. Ordinary worlds continue to write V1.

A reader implementing this ADR can open V1, V2 and mixed stores. Old readers
cannot read V2 packs. This is an explicit storage compatibility choice, not an
in-place migration of an existing fact history. Removing the marker does not
convert already written packs. No automatic retention reduction or hidden
garbage collection is part of the performance path.

## V2 framing

A pack begins with `BRIXPK02` and ends in the existing 56-byte footer shape,
using `BRIXEND2` and a separate V2 index-chain domain. Its payload region holds
independently checksummed blocks. A block header contains big-endian raw and
stored lengths (u32 each), a codec byte, three zero reserved bytes and a
32-byte checksum over the stored payload. The codec is raw or bounded raw LZ4.
The writer uses 64 KiB blocks without splitting a node; a larger node occupies
one block, capped at 64 MiB. Compression that saves no space falls back to raw.

The inline pack index retains each node's 32-byte digest and 32-byte checksum
of its uncompressed bytes. Its 76-byte record contains those plus a u64 logical
address and u32 raw length. The address's high 32 bits identify a block and its
low 32 bits identify the node's offset within the decoded block. Readers reject
invalid blocks, addresses, lengths, checksums and index chains.

The derived `BRIXIDX2` sidecar retains the 1,072-byte bound header and cumulative
fanout structure. Each sorted record is a 32-byte digest plus a u32 inline-index
slot. Lookup checks the slot and verifies that its inline digest agrees with
the requested digest. A missing or invalid sidecar can be rebuilt from its
validated pack. Full audits independently validate the indexes and payloads.

Cold open scans block headers to construct a bounded block directory, without
decoding the bodies. Reads use a bounded decoded-block cache, with a 16 MiB
budget, in addition to the existing bounded node cache. GC epoch reload clears
both. Decompression checks declared output length and a hard 64 MiB maximum.
All loops and allocations are bounded by validated physical lengths.

## Durability and acceptance

Keep the existing pending-pack, index fsync, pack rename and directory fsync
publication order. Unpublished temporary files never become authoritative.
GC must copy either input format through the active writer format before
retiring old packs, preserving every retained revision and crash boundary.

Qualification requires plain/compact canonical revision parity, cold opens,
mixed packs, sidecar loss and corruption, malformed compressed data, larger
nodes, history-preserving GC, and crash publication tests. Codec round trips
alone do not qualify the store. Performance is measured on the same full
300-song workload and twenty edits, with all maintained outputs and history
enabled. A size estimate or a single instrumented run cannot establish the
15-second/300-MB target.
