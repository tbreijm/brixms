# Mapping oracle: JSON formats (Δ / Σ / Π, schema morphisms)

Crate `brix-csets-oracle`, modules `morphism`, `delta`, `sigma`, `pi`, `iso`. Independent of `brix-kb`.
Entry points: `morphism::run_request(&[u8]) -> Vec<u8>` (canonical JSON out) and the typed API
(`admit`, `delta_view`, `sigma`, `pi`, `iso::isomorphic`, `iso::canonical_iso_form`, `iso::homs`).
Input is parsed with the oracle's strict reader (no floats, no duplicate keys, unknown fields rejected).
Output is canonical (keys sorted by UTF-8 bytes, compact). All scalar values are JSON **strings**
(`"true"`, `"7"`, ...); a sort name is any string; `Bool`, `Int`, `Nat` are format-checked.

## Request

```
{"op":"check"|"delta"|"sigma"|"pi",
 "source_schema":S, "target_schema":S, "morphism":M,
 "instance":I,                       // not for "check". C-instance for sigma/pi, D-instance for delta
 "context":{"origin":str,"morphism":str},   // optional; opaque strings folded into Sigma keys
 "budget":{"max_paths":n,"max_work":n,"max_families":n,"max_rows":n}}   // optional; defaults 4096/5e6/1e5/1e5
```

Schema `S`: `{"objects":[name],"arrows":[{"name","source","target"}],"attributes":[{"name","object","sort"}],
"equations":[{"source","left":[arrow..],"right":[arrow..],"attr":name|absent}]}`. Arrow names are scoped per
source object. An equation with `attr` says `left;attr == right;attr` (scalar equation); without, `left == right`
(path equation). Schemas must be acyclic.

Morphism `M`: `{"objects":{C:D},"arrows":[{"source":C,"arrow":a,"path":[D-arrow..]}],
"attributes":[{"source":C,"attr":a,"path":[D-arrow..],"terminal_attr":attr}]}`. Maps must be total, endpoint-typed,
and sort-exact; otherwise status `Invalid`.

Instance `I`: `{"rows":[{"object","key","arrows":{name:key},"attrs":{name:value}}]}`; totality, endpoint closure,
sort validity and the schema equations are checked (status `Invalid` otherwise).

## Response (all carry `"op"`)

| status | meaning | extra fields |
|---|---|---|
| `Preserved` (check) | admitted | `path_classes`: Doc digest (`brix.world.path-class@1`, body `{"classes":[sorted {path,source,target} of class reps]}`) |
| `NotPreserved` (check) | completed negative | `equation` (index), `source`, `left`, `right` (D-path images) |
| `Computed` | result | `instance` (+ per-op fields below) |
| `Unsupported` | scalar not fixed (Sigma) / not determined (Pi) | `reason`, `object` |
| `Contradicted` | witnessed conflict | `kind` (`ScalarConflict`, `MaterializationConflict`), `detail` |
| `Unfinished` | budget exhausted: never a negative | `reason` |
| `Invalid` | malformed input | `path`, `reason` |

Result `instance` has the same shape as an input instance, over C (Δ) or D (Σ, Π).

* **delta**: `rows`: `[{relation,key,source:{relation,key},lineage:{field:[{from,arrows,visited,field?}]}}]`
  (`visited` = rows reached after each step, intermediate and final; one walk per field; attribute walks name the terminal attribute in `field`);
  `scans` (D relations scanned), `uncovered` (D relations outside the image with an arrow into it).
* **sigma**: `classes`: `[{relation,key,reserved,members:[{source:{relation,key},path,path_class}]}]`, `generators`:
  `[{source,into_relation,name}]`.
* **pi**: `families`: `[{relation,key,components:[{obj,path_class,path,member:{relation,key}}]}]` (components sorted).

## Physical-key rules implemented (C-14)

* Path class: least representative under (length, arrow-name sequence); Doc digest hex, format `brix.world.path-class@1`,
  body `{"path":[..],"source":obj,"target":obj}`. Identity paths at distinct objects are distinct classes.
* Σ class key: reserved original key iff the class's distinct origin keys (all members incl. path images) are exactly one
  and no other class of that relation has it among its origin keys; otherwise the full lowercase hex Doc digest, format
  `brix.world.sigma-class-key@1`, body `{"origin","morphism","relation","members":[{"path_class","source":{"relation","key"}}]}`
  with members sorted by (relation,key,path_class).
* Σ generator name: `brix.world.sigma-generator@1` over `{"origin","morphism","source":{relation,key},"into_relation"}`.
* Π family key: `brix.world.pi-family-key@1` over the JSON **array** of components
  `{"member":{relation,key},"obj","path_class":hex}` sorted by (obj, path_class, member.relation, member.key);
  duplicate (obj,path_class) is invalid. Empty comma gives key of `[]`.
* Doc digest: `write_tag(format)`, `write_bytes(canonical_json({"format","body"}))`, `Domain::Value`, lowercase hex.

Bodies' exact field names are the oracle's reading of the contract (see LANE-REPORT CONTRACT-QUESTIONs); the crosscheck should
compare isomorphism-invariantly first (`iso::isomorphic` / `canonical_iso_form`), then physical keys.
