//! Production Δ / Σ / Π (lane F) versus the independent oracle (lane FO).
//!
//! Contract F7 / C-14 / AR-13: "Compare both the independent categorical
//! result up to isomorphism and the exact physical Beta 1 bytes/keys."
//!
//! Every case is described once as plain specs (`Sp`, `Mp`, `In`); the specs
//! are turned into production types and into the oracle's JSON request, and
//! both implementations run. Per case the test asserts:
//!   1. the same morphism verdict (Preserved / NotPreserved / Invalid), the
//!      same NotPreserved witness paths and the same `path_classes` digest;
//!   2. the same instance validity verdict and the same outcome class for
//!      Δ/Σ/Π (Computed / Unsupported / Contradicted), never a budget-made
//!      negative (tight budgets are Unfinished or the full answer);
//!   3. isomorphic results (the oracle's `isomorphic`);
//!   4. exact physical keys: whole result instances byte-equal, Σ classes
//!      (reserved flags, members, path-class digests), Σ generator names, Π
//!      families (components, family keys), Δ lineage.
//!
//! The oracle stays `brix-canon` only; this file is the only place that
//! knows both sides.

use std::collections::{BTreeMap, BTreeSet};

use brix_canon::Digest;
use brix_csets_oracle as o;
use brix_csets_oracle::json::{parse, Limits, J};
use brix_kb::world::categorical::delta::delta_view;
use brix_kb::world::categorical::morphism::{
    check_morphism, ArrowMap, AttrMap, CheckedMorphism, MapCheck, MapResult, Morphism,
};
use brix_kb::world::categorical::pi::{pi, pi_ordered};
use brix_kb::world::categorical::sigma::{sigma, sigma_ordered, sigma_with_collage};
use brix_kb::world::categorical::{scan_at, Catalogue, PinnedStore, VerifiedInstance};
use brix_kb::world::transition_contract::*;
use brix_kb::world::transition_preview::{AttrType, PathEquation, Relation, RowId, Rows, Schema};
use serde::Serialize;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Specs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Sp {
    objs: Vec<String>,
    arrows: Vec<(String, String, String)>,
    attrs: Vec<(String, String, String)>,
    eqs: Vec<(String, Vec<String>, Vec<String>)>,
}

#[derive(Clone, Debug, Default)]
struct Mp {
    objects: Vec<(String, String)>,
    arrows: Vec<(String, String, Vec<String>)>,
    attrs: Vec<(String, String, Vec<String>, String)>,
}

type In = Vec<(String, String, BTreeMap<String, String>)>;

fn sv(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|x| x.to_string()).collect()
}

fn sp(
    objs: &[&str],
    arrows: &[(&str, &str, &str)],
    attrs: &[(&str, &str, &str)],
    eqs: &[(&str, &[&str], &[&str])],
) -> Sp {
    Sp {
        objs: sv(objs),
        arrows: arrows
            .iter()
            .map(|(s, n, t)| (s.to_string(), n.to_string(), t.to_string()))
            .collect(),
        attrs: attrs
            .iter()
            .map(|(s, n, t)| (s.to_string(), n.to_string(), t.to_string()))
            .collect(),
        eqs: eqs
            .iter()
            .map(|(s, l, r)| (s.to_string(), sv(l), sv(r)))
            .collect(),
    }
}

type MpArrow<'a> = (&'a str, &'a str, &'a [&'a str]);
type MpAttr<'a> = (&'a str, &'a str, &'a [&'a str], &'a str);

fn mp(objects: &[(&str, &str)], arrows: &[MpArrow], attrs: &[MpAttr]) -> Mp {
    Mp {
        objects: objects
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect(),
        arrows: arrows
            .iter()
            .map(|(s, a, p)| (s.to_string(), a.to_string(), sv(p)))
            .collect(),
        attrs: attrs
            .iter()
            .map(|(s, a, p, t)| (s.to_string(), a.to_string(), sv(p), t.to_string()))
            .collect(),
    }
}

type RowSpec<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

fn ins(rows: &[RowSpec<'_>]) -> In {
    rows.iter()
        .map(|(o, k, fs)| {
            (
                o.to_string(),
                k.to_string(),
                fs.iter()
                    .map(|(a, b)| (a.to_string(), b.to_string()))
                    .collect(),
            )
        })
        .collect()
}

fn attr_type(sort: &str) -> AttrType {
    match sort {
        "Int" => AttrType::Int,
        "Str" => AttrType::Str,
        "Bool" => AttrType::Bool,
        other => panic!("sort {other}"),
    }
}

// ---------------------------------------------------------------------------
// Specs -> production
// ---------------------------------------------------------------------------

fn prod_cat(s: &Sp) -> Catalogue {
    let relations = s
        .objs
        .iter()
        .map(|ob| {
            (
                ob.clone(),
                Relation {
                    key_field: "id".into(),
                    attributes: s
                        .attrs
                        .iter()
                        .filter(|a| &a.0 == ob)
                        .map(|a| (a.1.clone(), attr_type(&a.2)))
                        .collect(),
                    arrows: s
                        .arrows
                        .iter()
                        .filter(|a| &a.0 == ob)
                        .map(|a| (a.1.clone(), a.2.clone()))
                        .collect(),
                },
            )
        })
        .collect();
    let equations = s
        .eqs
        .iter()
        .map(|(src, l, r)| PathEquation {
            source: src.clone(),
            left: l.clone(),
            right: r.clone(),
        })
        .collect();
    Catalogue::new(Schema {
        relations,
        equations,
        gates: BTreeMap::new(),
    })
    .expect("generated schema is valid")
}

fn prod_morphism(c: &Catalogue, d: &Catalogue, f: &Mp) -> Morphism {
    Morphism {
        source_schema: c.digest(),
        target_schema: d.digest(),
        objects: f.objects.iter().cloned().collect(),
        arrows: f
            .arrows
            .iter()
            .map(|(s, a, p)| ArrowMap {
                source: s.clone(),
                arrow: a.clone(),
                path: p.clone(),
            })
            .collect(),
        attributes: f
            .attrs
            .iter()
            .map(|(s, a, p, t)| AttrMap {
                source: s.clone(),
                attr: a.clone(),
                path: p.clone(),
                terminal_attr: t.clone(),
            })
            .collect(),
    }
}

fn prod_rows(i: &In) -> Rows {
    i.iter()
        .map(|(o, k, fs)| {
            (
                RowId {
                    relation: o.clone(),
                    key: k.clone(),
                },
                fs.clone(),
            )
        })
        .collect()
}

fn big() -> MeterLimits {
    MeterLimits {
        work: 1 << 40,
        bytes: 1 << 40,
        firings: 1 << 40,
        unions: 1 << 40,
        rows: 1 << 40,
        nulls: 1 << 40,
        depth: 1 << 10,
        matches: 1 << 40,
        attempts: 1 << 40,
    }
}

fn pin(n: u64) -> Pin {
    Pin {
        manifest_digest: Digest::from_bytes([1; 32]),
        revision_seq: n,
        revision_digest: Digest::from_bytes([n as u8 + 2; 32]),
    }
}

fn ids(c: &Catalogue) -> WorldIds {
    WorldIds {
        schema: c.digest(),
        policy: Digest::from_bytes([0; 32]),
        program: Digest::from_bytes([0; 32]),
        profile: Digest::from_bytes([0; 32]),
    }
}

/// `None` when production refuses the instance (shape, sort, closure or equations).
fn prod_instance(c: &Catalogue, i: &In) -> Option<VerifiedInstance> {
    let st = PinnedStore::in_memory(c.clone(), vec![(pin(1), prod_rows(i))]);
    match scan_at(&st, pin(1), &ids(c), &mut Meter::new(big())) {
        Ok(Run::Finished(v)) => Some(v),
        Ok(Run::Unfinished(_)) => panic!("unfinished scan"),
        Err(_) => None,
    }
}

// ---------------------------------------------------------------------------
// Specs -> oracle JSON
// ---------------------------------------------------------------------------

fn o_schema(s: &Sp) -> Value {
    json!({
        "objects": s.objs,
        "arrows": s.arrows.iter().map(|(a, n, t)| json!({"name": n, "source": a, "target": t})).collect::<Vec<_>>(),
        "attributes": s.attrs.iter().map(|(a, n, t)| json!({"name": n, "object": a, "sort": t})).collect::<Vec<_>>(),
        "equations": s.eqs.iter().map(|(a, l, r)| json!({"source": a, "left": l, "right": r})).collect::<Vec<_>>(),
    })
}

fn o_morphism(f: &Mp) -> Value {
    let objects: serde_json::Map<String, Value> = f
        .objects
        .iter()
        .map(|(a, b)| (a.clone(), json!(b)))
        .collect();
    json!({
        "objects": objects,
        "arrows": f.arrows.iter().map(|(s, a, p)| json!({"source": s, "arrow": a, "path": p})).collect::<Vec<_>>(),
        "attributes": f.attrs.iter().map(|(s, a, p, t)| json!({"source": s, "attr": a, "path": p, "terminal_attr": t})).collect::<Vec<_>>(),
    })
}

/// Rows `(object, key, merged fields)` in the oracle's instance format; the
/// schema says which fields are arrows.
fn o_instance(s: &Sp, rows: &In) -> Value {
    let rows: Vec<Value> = rows
        .iter()
        .map(|(ob, k, fs)| {
            let mut arrows = serde_json::Map::new();
            let mut attrs = serde_json::Map::new();
            for (f, v) in fs {
                if s.arrows.iter().any(|a| &a.0 == ob && &a.1 == f) {
                    arrows.insert(f.clone(), json!(v));
                } else {
                    attrs.insert(f.clone(), json!(v));
                }
            }
            json!({"object": ob, "key": k, "arrows": arrows, "attrs": attrs})
        })
        .collect();
    json!({ "rows": rows })
}

#[derive(Serialize)]
struct OriginW {
    #[serde(with = "pin_strict")]
    origin: Pin,
}

fn run_oracle(req: &Value) -> Value {
    let out = o::morphism::run_request(&serde_json::to_vec(req).unwrap());
    serde_json::from_slice(&out).unwrap()
}

fn oracle_req(
    op: &str,
    c: &Sp,
    d: &Sp,
    f: &Mp,
    inst: Option<Value>,
    ctx: Option<(Value, Value)>,
    work: Option<u64>,
) -> Value {
    let mut r = json!({"op": op, "source_schema": o_schema(c), "target_schema": o_schema(d), "morphism": o_morphism(f)});
    if let Some(i) = inst {
        r["instance"] = i;
    }
    if let Some((origin, morphism)) = ctx {
        r["context"] = json!({"origin": origin, "morphism": morphism});
    }
    if let Some(w) = work {
        r["budget"] = json!({"max_work": w});
    }
    r
}

fn oj(v: &Value) -> J {
    parse(&serde_json::to_vec(v).unwrap(), &Limits::BETA1).expect("oracle JSON")
}

fn o_inst_of(v: &Value) -> o::morphism::Instance {
    o::morphism::dec_instance(&oj(v), "$").expect("oracle instance")
}

fn o_schema_of(s: &Sp) -> o::morphism::Schema {
    o::morphism::dec_schema(&oj(&o_schema(s)), "$").expect("oracle schema")
}

// ---------------------------------------------------------------------------
// Normalized comparable shapes
// ---------------------------------------------------------------------------

type NInst = BTreeMap<(String, String), BTreeMap<String, String>>;

/// Instance in the oracle's format -> merged-field map.
fn ninst(v: &Value) -> NInst {
    let mut out = NInst::new();
    for r in v["rows"].as_array().expect("rows") {
        let mut fs = BTreeMap::new();
        for part in ["arrows", "attrs"] {
            for (k, x) in r[part].as_object().expect("fields") {
                fs.insert(k.clone(), x.as_str().unwrap().to_string());
            }
        }
        out.insert(
            (
                r["object"].as_str().unwrap().into(),
                r["key"].as_str().unwrap().into(),
            ),
            fs,
        );
    }
    out
}

/// Production result rows -> oracle instance format.
fn rows_to_o(s: &Sp, rows: &[Row]) -> Value {
    let list: In = rows
        .iter()
        .map(|r| {
            (
                r.id.relation.clone(),
                r.id.key.clone(),
                r.fields
                    .iter()
                    .map(|(a, b)| (a.clone(), b.clone()))
                    .collect(),
            )
        })
        .collect();
    o_instance(s, &list)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cls {
    Computed,
    Unsupported(String),
    Contradicted(String),
    Unfinished,
    Invalid,
}

fn prod_cls<T>(r: &Result<Run<MapResult<T>>, InputError>) -> Cls {
    match r {
        Err(_) => Cls::Invalid,
        Ok(Run::Unfinished(_)) => Cls::Unfinished,
        Ok(Run::Finished(MapResult::Computed(_))) => Cls::Computed,
        Ok(Run::Finished(MapResult::Unsupported { object, .. })) => {
            Cls::Unsupported(object.clone())
        }
        Ok(Run::Finished(MapResult::Contradicted(c))) => Cls::Contradicted(
            match c.kind.as_str() {
                "scalar_discrepancy" => "ScalarConflict",
                "key_collision" => "MaterializationConflict",
                other => other,
            }
            .to_string(),
        ),
    }
}

fn o_cls(v: &Value) -> Cls {
    match v["status"].as_str().unwrap() {
        "Computed" => Cls::Computed,
        "Unsupported" => Cls::Unsupported(v["object"].as_str().unwrap().into()),
        "Contradicted" => Cls::Contradicted(v["kind"].as_str().unwrap().into()),
        "Unfinished" => Cls::Unfinished,
        "Invalid" => Cls::Invalid,
        s => panic!("status {s}: {v}"),
    }
}

// ---------------------------------------------------------------------------
// Counters: the corpus must not be vacuous
// ---------------------------------------------------------------------------

#[derive(Default, Debug)]
struct Stats {
    cases: usize,
    preserved: usize,
    not_preserved: usize,
    invalid: usize,
    instances_valid: usize,
    instances_invalid: usize,
    delta: usize,
    sigma_computed: usize,
    sigma_unsupported: usize,
    sigma_contradicted: usize,
    sigma_reserved: usize,
    sigma_digest_keys: usize,
    pi_computed: usize,
    pi_unsupported: usize,
    pi_families: usize,
    pi_empty_family: usize,
    nonempty_results: usize,
    oracle_declined: usize,
    budget_runs: usize,
    budget_unfinished: usize,
}

// ---------------------------------------------------------------------------
// The cross-check of one case
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Preserved(String),
    NotPreserved(Vec<String>, Vec<String>),
    Invalid,
    Unfinished,
}

fn prod_verdict(
    c: &Catalogue,
    d: &Catalogue,
    f: &Morphism,
    limits: MeterLimits,
) -> (Verdict, Option<CheckedMorphism>) {
    match check_morphism(c, d, f, &mut Meter::new(limits)) {
        Err(_) => (Verdict::Invalid, None),
        Ok(Run::Unfinished(_)) => (Verdict::Unfinished, None),
        Ok(Run::Finished(MapCheck::Preserved(k))) => {
            (Verdict::Preserved(k.path_classes().to_hex()), Some(k))
        }
        Ok(Run::Finished(MapCheck::NotPreserved { left, right, .. })) => {
            (Verdict::NotPreserved(left, right), None)
        }
    }
}

fn o_verdict(v: &Value) -> Verdict {
    match v["status"].as_str().unwrap() {
        "Preserved" => Verdict::Preserved(v["path_classes"].as_str().unwrap().into()),
        "NotPreserved" => {
            let l = |k: &str| {
                v[k].as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_str().unwrap().to_string())
                    .collect()
            };
            Verdict::NotPreserved(l("left"), l("right"))
        }
        "Invalid" => Verdict::Invalid,
        "Unfinished" => Verdict::Unfinished,
        s => panic!("check status {s}"),
    }
}

fn id_pair(v: &Value) -> (String, String) {
    (
        v["relation"].as_str().unwrap().into(),
        v["key"].as_str().unwrap().into(),
    )
}

fn ids_of(v: &Value) -> Vec<(String, String)> {
    v.as_array().unwrap().iter().map(id_pair).collect()
}

fn ctx_values(origin: Pin, k: &CheckedMorphism) -> (Value, Value) {
    let w = serde_json::to_value(OriginW { origin }).unwrap();
    (
        w["origin"].clone(),
        serde_json::to_value(k.reference()).unwrap(),
    )
}

/// Same instance, as production and oracle each see it: both must accept or
/// both must refuse. `op` is the oracle op whose instance check fires first.
fn instance_verdicts_agree(
    name: &str,
    stats: &mut Stats,
    sp_inst: &Sp,
    cat: &Catalogue,
    i: &In,
    oracle_resp: &Value,
) -> Option<VerifiedInstance> {
    let prod = prod_instance(cat, i);
    let o_invalid = oracle_resp["status"] == "Invalid"
        && oracle_resp["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("$.instance"));
    assert_eq!(
        prod.is_none(),
        o_invalid,
        "{name}: instance validity disagrees (prod valid={}, oracle {oracle_resp}) over {sp_inst:?} / {i:?}",
        prod.is_some()
    );
    if prod.is_some() {
        stats.instances_valid += 1;
    } else {
        stats.instances_invalid += 1;
    }
    prod
}

fn assert_iso(name: &str, what: &str, d: &Sp, a: &Value, b: &Value) {
    let (ia, ib) = (o_inst_of(a), o_inst_of(b));
    let s = o_schema_of(d);
    assert_eq!(
        o::iso::isomorphic(&s, &ia, &ib),
        Some(true),
        "{name}: {what} results are not isomorphic:\n oracle {a}\n prod   {b}"
    );
    // The canonical forms must agree as well (independent iso decision).
    assert_eq!(
        o::iso::canonical_iso_form(&s, &ia),
        o::iso::canonical_iso_form(&s, &ib),
        "{name}: {what} canonical iso forms differ"
    );
}

/// The contract names no `object` for a Π `Unsupported`: production names the first entity whose
/// family reads the undetermined scalar, the oracle the entity owning it. Both must name a real
/// target entity; the class is what is compared (not vacuous: Σ compares the object exactly).
fn pi_class(d: &Sp, c: Cls) -> Cls {
    match c {
        Cls::Unsupported(o) => {
            assert!(
                d.objs.contains(&o),
                "Π Unsupported names unknown object {o}"
            );
            Cls::Unsupported(String::new())
        }
        other => other,
    }
}

fn check_not_negative(name: &str, what: &str, full: &Cls, budgeted: &Cls) {
    assert!(
        budgeted == &Cls::Unfinished || budgeted == full,
        "{name}: {what}: a budget changed {full:?} into {budgeted:?} (must be Unfinished or the full answer)"
    );
}

#[allow(clippy::too_many_lines)]
fn crosscheck(name: &str, c: &Sp, d: &Sp, f: &Mp, cis: &[In], dis: &[In], st: &mut Stats) {
    st.cases += 1;
    let (cc, dc) = (prod_cat(c), prod_cat(d));
    let pf = prod_morphism(&cc, &dc, f);

    // (1) admission verdict --------------------------------------------------
    let (pv, k) = prod_verdict(&cc, &dc, &pf, big());
    let ov_resp = run_oracle(&oracle_req("check", c, d, f, None, None, None));
    let ov = o_verdict(&ov_resp);
    assert_eq!(
        pv, ov,
        "{name}: morphism verdict disagrees\n oracle {ov_resp}"
    );
    // Budget never turns a verdict into a negative.
    for w in [0u64, 1, 3, 8, 20, 60] {
        let lim = MeterLimits { work: w, ..big() };
        let (bv, _) = prod_verdict(&cc, &dc, &pf, lim);
        assert!(
            bv == Verdict::Unfinished || bv == pv,
            "{name}: production check at work={w}: {bv:?} vs full {pv:?}"
        );
        let br = run_oracle(&oracle_req("check", c, d, f, None, None, Some(w)));
        let bo = o_verdict(&br);
        assert!(
            bo == Verdict::Unfinished || bo == ov,
            "{name}: oracle check at work={w}: {bo:?} vs full {ov:?}"
        );
        st.budget_runs += 2;
        st.budget_unfinished +=
            usize::from(bv == Verdict::Unfinished) + usize::from(bo == Verdict::Unfinished);
    }
    match &pv {
        Verdict::Preserved(_) => st.preserved += 1,
        Verdict::NotPreserved(..) => st.not_preserved += 1,
        Verdict::Invalid => st.invalid += 1,
        Verdict::Unfinished => panic!("{name}: unfinished admission under the big budget"),
    }
    let Some(k) = k else { return };

    // (2)-(4) Σ and Π over C-instances ------------------------------------------
    for (n, ci) in cis.iter().enumerate() {
        let name = &format!("{name}/C{n}");
        let probe = run_oracle(&oracle_req(
            "sigma",
            c,
            d,
            f,
            Some(o_instance(c, ci)),
            None,
            None,
        ));
        let Some(vi) = instance_verdicts_agree(name, st, c, &cc, ci, &probe) else {
            continue;
        };
        let origin = vi.pin();
        let ctx = ctx_values(origin, &k);

        // Σ
        let ps = sigma_with_collage(&k, &vi, &mut Meter::new(big()));
        let ps_plain = sigma(&k, &vi, &mut Meter::new(big()));
        let os = run_oracle(&oracle_req(
            "sigma",
            c,
            d,
            f,
            Some(o_instance(c, ci)),
            Some(ctx.clone()),
            None,
        ));
        let pcls = prod_cls(&ps_plain);
        assert_eq!(
            pcls,
            o_cls(&os),
            "{name}: Σ outcome class disagrees\n oracle {os}\n prod {ps:?}"
        );
        match &pcls {
            Cls::Computed => st.sigma_computed += 1,
            Cls::Unsupported(_) => st.sigma_unsupported += 1,
            Cls::Contradicted(_) => st.sigma_contradicted += 1,
            _ => panic!("{name}: unexpected Σ class {pcls:?}"),
        }
        if let Ok(Run::Finished(MapResult::Computed((s, collage)))) = &ps {
            let prod_inst = rows_to_o(d, &s.chase.rows);
            assert_iso(name, "Σ", d, &os["instance"], &prod_inst);
            // Exact physical rows (keys, field values).
            assert_eq!(
                ninst(&os["instance"]),
                ninst(&prod_inst),
                "{name}: Σ physical rows differ"
            );
            if !s.chase.rows.is_empty() {
                st.nonempty_results += 1;
            }
            // Classes: relation, key, reserved flag, members with path-class digests.
            let pc: Vec<_> = s
                .chase
                .classes
                .iter()
                .map(|c| {
                    (
                        c.relation.clone(),
                        c.key.clone(),
                        c.reserved,
                        c.members
                            .iter()
                            .map(|m| {
                                (
                                    m.source.relation.clone(),
                                    m.source.key.clone(),
                                    m.path_class.to_hex(),
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            let oc: Vec<_> = os["classes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| {
                    (
                        c["relation"].as_str().unwrap().to_string(),
                        c["key"].as_str().unwrap().to_string(),
                        c["reserved"].as_bool().unwrap(),
                        c["members"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|m| {
                                let (r, k) = id_pair(&m["source"]);
                                (r, k, m["path_class"].as_str().unwrap().to_string())
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            let (mut pc, mut oc) = (pc, oc);
            pc.sort();
            oc.sort();
            assert_eq!(
                pc, oc,
                "{name}: Σ classes (keys, reserved, members, path-class digests) differ"
            );
            for cl in &s.chase.classes {
                if cl.reserved {
                    st.sigma_reserved += 1;
                } else {
                    st.sigma_digest_keys += 1;
                }
            }
            // Generator names (the null births of the collage).
            let pg: BTreeMap<(String, String), (String, String)> = collage
                .images
                .iter()
                .map(|g| {
                    (
                        (g.source.relation.clone(), g.source.key.clone()),
                        (g.into_relation.clone(), g.generator.birth.to_hex()),
                    )
                })
                .collect();
            let og: BTreeMap<(String, String), (String, String)> = os["generators"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| {
                    (
                        id_pair(&g["source"]),
                        (
                            g["into_relation"].as_str().unwrap().to_string(),
                            g["name"].as_str().unwrap().to_string(),
                        ),
                    )
                })
                .collect();
            assert_eq!(pg, og, "{name}: Σ generator names differ");
            // Internal processing order never changes the bytes.
            let rev = sigma_ordered(&k, &vi, &mut Meter::new(big()), true);
            if let Ok(Run::Finished(MapResult::Computed((s2, _)))) = rev {
                assert_eq!(s.chase, s2.chase, "{name}: reversed Σ differs");
            } else {
                panic!("{name}: reversed Σ not computed");
            }
        }
        // Σ under tight budgets: Unfinished or the full class, both sides.
        for w in [0u64, 2, 6, 15, 50] {
            let lim = MeterLimits { work: w, ..big() };
            let bp = prod_cls(&sigma(&k, &vi, &mut Meter::new(lim)));
            check_not_negative(name, "production Σ", &pcls, &bp);
            let bo = o_cls(&run_oracle(&oracle_req(
                "sigma",
                c,
                d,
                f,
                Some(o_instance(c, ci)),
                Some(ctx.clone()),
                Some(w),
            )));
            check_not_negative(name, "oracle Σ", &pcls, &bo);
            st.budget_runs += 2;
            st.budget_unfinished +=
                usize::from(bp == Cls::Unfinished) + usize::from(bo == Cls::Unfinished);
        }

        // Π
        let pp = pi(&k, &vi, &mut Meter::new(big()));
        let op = run_oracle(&oracle_req(
            "pi",
            c,
            d,
            f,
            Some(o_instance(c, ci)),
            None,
            None,
        ));
        // The oracle enumerates the full product by brute force and may run out of its (honest)
        // budget on a larger case: it then says Unfinished, never a wrong answer. Skip, count.
        if o_cls(&op) == Cls::Unfinished && prod_cls(&pp) == Cls::Computed {
            st.oracle_declined += 1;
            continue;
        }
        let qcls = pi_class(d, prod_cls(&pp));
        assert_eq!(
            qcls,
            pi_class(d, o_cls(&op)),
            "{name}: Π outcome class disagrees\n oracle {op}\n prod {pp:?}"
        );
        match &qcls {
            Cls::Computed => st.pi_computed += 1,
            Cls::Unsupported(_) => st.pi_unsupported += 1,
            other => panic!("{name}: unexpected Π class {other:?}"),
        }
        if let Ok(Run::Finished(MapResult::Computed(p))) = &pp {
            let rows: Vec<Row> = p.families.iter().map(|f| f.row.clone()).collect();
            let prod_inst = rows_to_o(d, &rows);
            assert_iso(name, "Π", d, &op["instance"], &prod_inst);
            assert_eq!(
                ninst(&op["instance"]),
                ninst(&prod_inst),
                "{name}: Π physical rows differ"
            );
            type Family = (String, String, Vec<(String, String, String, String)>);
            let mut pf_: Vec<Family> = p
                .families
                .iter()
                .map(|f| {
                    (
                        f.row.id.relation.clone(),
                        f.row.id.key.clone(),
                        f.components
                            .iter()
                            .map(|c| {
                                (
                                    c.obj.clone(),
                                    c.path_class.to_hex(),
                                    c.member.relation.clone(),
                                    c.member.key.clone(),
                                )
                            })
                            .collect(),
                    )
                })
                .collect();
            let mut of_: Vec<Family> = op["families"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    (
                        f["relation"].as_str().unwrap().to_string(),
                        f["key"].as_str().unwrap().to_string(),
                        f["components"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|c| {
                                let (r, k) = id_pair(&c["member"]);
                                (
                                    c["obj"].as_str().unwrap().to_string(),
                                    c["path_class"].as_str().unwrap().to_string(),
                                    r,
                                    k,
                                )
                            })
                            .collect(),
                    )
                })
                .collect();
            pf_.sort();
            of_.sort();
            assert_eq!(pf_, of_, "{name}: Π families (keys, components) differ");
            st.pi_families += pf_.len();
            st.pi_empty_family += pf_.iter().filter(|f| f.2.is_empty()).count();
            if !pf_.is_empty() {
                st.nonempty_results += 1;
            }
            let rev = pi_ordered(&k, &vi, &mut Meter::new(big()), true);
            if let Ok(Run::Finished(MapResult::Computed(p2))) = rev {
                assert_eq!(p.families, p2.families, "{name}: reversed Π differs");
            } else {
                panic!("{name}: reversed Π not computed");
            }
        }
        for w in [0u64, 2, 6, 15, 50] {
            let lim = MeterLimits { work: w, ..big() };
            let bp = pi_class(d, prod_cls(&pi(&k, &vi, &mut Meter::new(lim))));
            check_not_negative(name, "production Π", &qcls, &bp);
            let bo = pi_class(
                d,
                o_cls(&run_oracle(&oracle_req(
                    "pi",
                    c,
                    d,
                    f,
                    Some(o_instance(c, ci)),
                    None,
                    Some(w),
                ))),
            );
            check_not_negative(name, "oracle Π", &qcls, &bo);
            st.budget_runs += 2;
            st.budget_unfinished +=
                usize::from(bp == Cls::Unfinished) + usize::from(bo == Cls::Unfinished);
        }
    }

    // Δ over D-instances ------------------------------------------------------
    for (n, di) in dis.iter().enumerate() {
        let name = &format!("{name}/D{n}");
        let od = run_oracle(&oracle_req(
            "delta",
            c,
            d,
            f,
            Some(o_instance(d, di)),
            None,
            None,
        ));
        let Some(vj) = instance_verdicts_agree(name, st, d, &dc, di, &od) else {
            continue;
        };
        let pd = delta_view(&k, &vj, &mut Meter::new(big()));
        let dcls = prod_cls(&pd);
        assert_eq!(
            dcls,
            o_cls(&od),
            "{name}: Δ outcome class disagrees\n oracle {od}\n prod {pd:?}"
        );
        st.delta += 1;
        if let Ok(Run::Finished(MapResult::Computed(view))) = &pd {
            let rows: Vec<Row> = view.rows.iter().map(|r| r.row.clone()).collect();
            let prod_inst = rows_to_o(c, &rows);
            assert_iso(name, "Δ", c, &od["instance"], &prod_inst);
            assert_eq!(
                ninst(&od["instance"]),
                ninst(&prod_inst),
                "{name}: Δ rows differ"
            );
            if !rows.is_empty() {
                st.nonempty_results += 1;
            }
            // Lineage: ordered walks per field, including intermediate rows.
            type W = (
                Vec<(String, String)>,
                Vec<String>,
                Vec<(String, String)>,
                Option<String>,
            );
            let pl: BTreeMap<(String, String, String), Vec<W>> = view
                .rows
                .iter()
                .flat_map(|r| {
                    r.lineage.iter().map(|(fld, ws)| {
                        (
                            (r.row.id.relation.clone(), r.row.id.key.clone(), fld.clone()),
                            ws.iter()
                                .map(|w| {
                                    (
                                        vec![(w.from.relation.clone(), w.from.key.clone())],
                                        w.arrows.clone(),
                                        w.visited
                                            .iter()
                                            .map(|v| (v.relation.clone(), v.key.clone()))
                                            .collect(),
                                        w.field.clone(),
                                    )
                                })
                                .collect(),
                        )
                    })
                })
                .collect();
            let ol: BTreeMap<(String, String, String), Vec<W>> = od["rows"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|r| {
                    let (rel, key) = (
                        r["relation"].as_str().unwrap().to_string(),
                        r["key"].as_str().unwrap().to_string(),
                    );
                    r["lineage"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(fld, ws)| {
                            (
                                (rel.clone(), key.clone(), fld.clone()),
                                ws.as_array()
                                    .unwrap()
                                    .iter()
                                    .map(|w| {
                                        (
                                            vec![id_pair(&w["from"])],
                                            w["arrows"]
                                                .as_array()
                                                .unwrap()
                                                .iter()
                                                .map(|x| x.as_str().unwrap().to_string())
                                                .collect(),
                                            ids_of(&w["visited"]),
                                            w["field"].as_str().map(str::to_string),
                                        )
                                    })
                                    .collect(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            assert_eq!(pl, ol, "{name}: Δ lineage differs");
            // Source row of every view row.
            let ps_: BTreeMap<(String, String), (String, String)> = view
                .rows
                .iter()
                .map(|r| {
                    (
                        (r.row.id.relation.clone(), r.row.id.key.clone()),
                        (r.source.relation.clone(), r.source.key.clone()),
                    )
                })
                .collect();
            let os_: BTreeMap<(String, String), (String, String)> = od["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        (
                            r["relation"].as_str().unwrap().to_string(),
                            r["key"].as_str().unwrap().to_string(),
                        ),
                        id_pair(&r["source"]),
                    )
                })
                .collect();
            assert_eq!(ps_, os_, "{name}: Δ source rows differ");
            // Coverage: uncovered relations and scanned relations.
            let ou: BTreeSet<String> = od["uncovered"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                view.uncovered.iter().cloned().collect::<BTreeSet<_>>(),
                ou,
                "{name}: Δ uncovered differs"
            );
            let pscans: BTreeSet<String> = view
                .deps
                .scans
                .iter()
                .map(|s| match &s.extent {
                    Extent::All { relation } => relation.clone(),
                    other => panic!("extent {other:?}"),
                })
                .collect();
            let oscans: BTreeSet<String> = od["scans"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            assert_eq!(pscans, oscans, "{name}: Δ scanned relations differ");
        }
        for w in [0u64, 2, 6, 20] {
            let lim = MeterLimits { work: w, ..big() };
            let bp = prod_cls(&delta_view(&k, &vj, &mut Meter::new(lim)));
            check_not_negative(name, "production Δ", &dcls, &bp);
            let bo = o_cls(&run_oracle(&oracle_req(
                "delta",
                c,
                d,
                f,
                Some(o_instance(d, di)),
                None,
                Some(w),
            )));
            check_not_negative(name, "oracle Δ", &dcls, &bo);
            st.budget_runs += 2;
            st.budget_unfinished +=
                usize::from(bp == Cls::Unfinished) + usize::from(bo == Cls::Unfinished);
        }
    }
}

// ---------------------------------------------------------------------------
// Hand fixtures: every F acceptance case
// ---------------------------------------------------------------------------

struct Fx {
    name: &'static str,
    c: Sp,
    d: Sp,
    f: Mp,
    cis: Vec<In>,
    dis: Vec<In>,
}

fn parallel_spec() -> (Sp, Sp, Mp) {
    (
        sp(&["S", "T"], &[("S", "a", "T"), ("S", "b", "T")], &[], &[]),
        sp(&["S2", "T2"], &[("S2", "u", "T2")], &[], &[]),
        mp(
            &[("S", "S2"), ("T", "T2")],
            &[("S", "a", &["u"]), ("S", "b", &["u"])],
            &[],
        ),
    )
}

fn fixtures() -> Vec<Fx> {
    let mut v = Vec::new();

    // sigma_parallel_arrow_images_merge_source_keys + the two-component key fixture.
    let (c, d, f) = parallel_spec();
    v.push(Fx {
        name: "parallel",
        cis: vec![
            ins(&[
                ("T", "t1", &[]),
                ("T", "t2", &[]),
                ("S", "s1", &[("a", "t1"), ("b", "t2")]),
            ]),
            ins(&[
                ("T", "t1", &[]),
                ("T", "t2", &[]),
                ("S", "s1", &[("a", "t1"), ("b", "t1")]),
            ]),
            ins(&[
                ("T", "t1", &[]),
                ("T", "t2", &[]),
                ("S", "s1", &[("a", "t1"), ("b", "t1")]),
                ("S", "s2", &[("a", "t2"), ("b", "t2")]),
                ("S", "s3", &[("a", "t1"), ("b", "t2")]),
            ]),
            ins(&[]),
            ins(&[("T", "t1", &[]), ("S", "t1", &[("a", "t1"), ("b", "t1")])]),
            ins(&[
                ("T", "t1", &[]),
                ("T", "t2", &[]),
                ("S", "s1", &[("a", "t1"), ("b", "nope")]),
            ]),
        ],
        dis: vec![
            ins(&[("T2", "x", &[]), ("S2", "y", &[("u", "x")])]),
            ins(&[]),
        ],
        c,
        d,
        f,
    });

    // equation_needs_prefix_and_suffix_closure (preserved, not preserved).
    let c = sp(
        &["P", "Q", "R", "S"],
        &[
            ("P", "f", "Q"),
            ("Q", "g", "R"),
            ("Q", "g2", "R"),
            ("R", "h", "S"),
        ],
        &[],
        &[("P", &["f", "g", "h"], &["f", "g2", "h"])],
    );
    let d_with = |eqs: &[(&str, &[&str], &[&str])]| {
        sp(
            &["A", "B", "C", "E"],
            &[
                ("A", "a", "B"),
                ("B", "b", "C"),
                ("B", "b2", "C"),
                ("C", "c", "E"),
            ],
            &[],
            eqs,
        )
    };
    let fm = mp(
        &[("P", "A"), ("Q", "B"), ("R", "C"), ("S", "E")],
        &[
            ("P", "f", &["a"]),
            ("Q", "g", &["b"]),
            ("Q", "g2", &["b2"]),
            ("R", "h", &["c"]),
        ],
        &[],
    );
    let ci = ins(&[
        ("S", "s", &[]),
        ("R", "r", &[("h", "s")]),
        ("Q", "q", &[("g", "r"), ("g2", "r")]),
        ("P", "p", &[("f", "q")]),
    ]);
    v.push(Fx {
        name: "prefix-suffix-preserved",
        c: c.clone(),
        d: d_with(&[("B", &["b"], &["b2"])]),
        f: fm.clone(),
        cis: vec![ci.clone(), ins(&[])],
        dis: vec![ins(&[
            ("E", "e", &[]),
            ("C", "c1", &[("c", "e")]),
            ("B", "b1", &[("b", "c1"), ("b2", "c1")]),
            ("A", "a1", &[("a", "b1")]),
        ])],
    });
    v.push(Fx {
        name: "prefix-suffix-not-preserved",
        c: c.clone(),
        d: d_with(&[]),
        f: fm.clone(),
        cis: vec![ci],
        dis: vec![],
    });
    // Prefix-only and suffix-only equation placements.
    v.push(Fx {
        name: "equation-at-prefix-only",
        c: sp(
            &["P", "Q", "R"],
            &[("P", "f", "Q"), ("P", "f2", "Q"), ("Q", "g", "R")],
            &[],
            &[("P", &["f", "g"], &["f2", "g"])],
        ),
        d: sp(
            &["A", "B", "C"],
            &[("A", "a", "B"), ("A", "a2", "B"), ("B", "b", "C")],
            &[],
            &[("A", &["a"], &["a2"])],
        ),
        f: mp(
            &[("P", "A"), ("Q", "B"), ("R", "C")],
            &[("P", "f", &["a"]), ("P", "f2", &["a2"]), ("Q", "g", &["b"])],
            &[],
        ),
        cis: vec![ins(&[
            ("R", "r", &[]),
            ("Q", "q", &[("g", "r")]),
            ("P", "p", &[("f", "q"), ("f2", "q")]),
        ])],
        dis: vec![],
    });

    // malformed morphisms (admission rejects).
    let (c, d, f) = parallel_spec();
    let mut drop_arrow = f.clone();
    drop_arrow.arrows.remove(0);
    let mut wrong_end = f.clone();
    wrong_end.arrows[0].2 = vec![];
    let mut unknown_obj = f.clone();
    unknown_obj.objects[0].1 = "ZZ".into();
    let mut missing_obj = f.clone();
    missing_obj.objects.remove(1);
    let mut bad_arrow_name = f.clone();
    bad_arrow_name.arrows[0].2 = sv(&["nope"]);
    for (nm, bad) in [
        ("malformed-drop-arrow", drop_arrow),
        ("malformed-wrong-end", wrong_end),
        ("malformed-unknown-target-object", unknown_obj),
        ("malformed-missing-object", missing_obj),
        ("malformed-unknown-arrow", bad_arrow_name),
    ] {
        v.push(Fx {
            name: nm,
            c: c.clone(),
            d: d.clone(),
            f: bad,
            cis: vec![],
            dis: vec![],
        });
    }
    // Scalar sort mismatch and the exact-sort control.
    let c2 = sp(&["A"], &[], &[("A", "n", "Int")], &[]);
    let d2 = sp(&["B"], &[], &[("B", "s", "Str"), ("B", "i", "Int")], &[]);
    v.push(Fx {
        name: "malformed-scalar-sort",
        c: c2.clone(),
        d: d2.clone(),
        f: mp(&[("A", "B")], &[], &[("A", "n", &[], "s")]),
        cis: vec![],
        dis: vec![],
    });

    // Σ forgotten Bool: free scalar (Unsupported), empty (Computed), source-determined (Computed).
    let cb = sp(&["X"], &[], &[], &[]);
    let db = sp(&["Y"], &[], &[("Y", "flag", "Bool")], &[]);
    v.push(Fx {
        name: "forgotten-bool",
        c: cb,
        d: db.clone(),
        f: mp(&[("X", "Y")], &[], &[]),
        cis: vec![
            ins(&[("X", "x", &[])]),
            ins(&[]),
            ins(&[("X", "x", &[]), ("X", "z", &[])]),
        ],
        dis: vec![ins(&[("Y", "y", &[("flag", "true")])]), ins(&[])],
    });
    v.push(Fx {
        name: "source-determined-bool",
        c: sp(&["X"], &[], &[("X", "b", "Bool")], &[]),
        d: db.clone(),
        f: mp(&[("X", "Y")], &[], &[("X", "b", &[], "flag")]),
        cis: vec![
            ins(&[("X", "x", &[("b", "true")])]),
            ins(&[("X", "x", &[("b", "true")]), ("X", "z", &[("b", "false")])]),
        ],
        dis: vec![ins(&[("Y", "y", &[("flag", "false")])])],
    });
    // sigma_scalar_discrepancy.
    let cd = sp(
        &["X1", "Link"],
        &[("Link", "x", "X1"), ("Link", "y", "X1")],
        &[("X1", "b", "Bool")],
        &[],
    );
    let fd = mp(
        &[("X1", "Y"), ("Link", "Y")],
        &[("Link", "x", &[]), ("Link", "y", &[])],
        &[("X1", "b", &[], "flag")],
    );
    v.push(Fx {
        name: "scalar-discrepancy",
        c: cd,
        d: db,
        f: fd,
        cis: vec![
            ins(&[
                ("X1", "u1", &[("b", "true")]),
                ("X1", "u2", &[("b", "false")]),
                ("Link", "l", &[("x", "u1"), ("y", "u2")]),
            ]),
            ins(&[
                ("X1", "u1", &[("b", "true")]),
                ("X1", "u2", &[("b", "true")]),
                ("Link", "l", &[("x", "u1"), ("y", "u2")]),
            ]),
        ],
        dis: vec![],
    });

    // pi_attribute_projection_is_well_typed (+ the undetermined-scalar control).
    let ca = sp(&["A"], &[], &[("A", "n", "Int")], &[]);
    let dp = sp(
        &["Dn", "Dp"],
        &[("Dp", "e", "Dn")],
        &[("Dn", "v", "Int")],
        &[],
    );
    v.push(Fx {
        name: "pi-attribute-projection",
        c: ca.clone(),
        d: dp,
        f: mp(&[("A", "Dn")], &[], &[("A", "n", &[], "v")]),
        cis: vec![
            ins(&[("A", "a1", &[("n", "5")]), ("A", "a2", &[("n", "-3")])]),
            ins(&[("A", "a1", &[("n", "5")]), ("A", "a2", &[("n", "5")])]),
            ins(&[]),
            ins(&[("A", "a1", &[("n", "05")])]),
        ],
        dis: vec![ins(&[
            ("Dn", "n1", &[("v", "7")]),
            ("Dp", "p1", &[("e", "n1")]),
        ])],
    });
    v.push(Fx {
        name: "pi-undetermined-scalar",
        c: ca,
        d: sp(
            &["Dn"],
            &[],
            &[("Dn", "v", "Int"), ("Dn", "w", "Bool")],
            &[],
        ),
        f: mp(&[("A", "Dn")], &[], &[("A", "n", &[], "v")]),
        cis: vec![ins(&[("A", "a1", &[("n", "5")])]), ins(&[])],
        dis: vec![],
    });
    // pi_empty_comma_has_one_empty_family.
    v.push(Fx {
        name: "pi-empty-comma",
        c: sp(&["A"], &[], &[], &[]),
        d: sp(&["Z", "Dn", "Up"], &[("Up", "t", "Dn")], &[], &[]),
        f: mp(&[("A", "Dn")], &[], &[]),
        cis: vec![ins(&[]), ins(&[("A", "a1", &[]), ("A", "a2", &[])])],
        dis: vec![ins(&[("Dn", "d1", &[]), ("Up", "u1", &[("t", "d1")])])],
    });

    // Key reservation: identity functor with arrows keeps keys; claims by another source relation;
    // same key reaching one class by identity and by a path image.
    let ci = sp(&["X", "Y"], &[("Y", "r", "X")], &[("X", "n", "Int")], &[]);
    v.push(Fx {
        name: "identity-functor-keeps-keys",
        c: ci.clone(),
        d: ci.clone(),
        f: mp(
            &[("X", "X"), ("Y", "Y")],
            &[("Y", "r", &["r"])],
            &[("X", "n", &[], "n")],
        ),
        cis: vec![
            ins(&[("X", "k", &[("n", "1")]), ("Y", "k", &[("r", "k")])]),
            ins(&[
                ("X", "k", &[("n", "1")]),
                ("X", "m", &[("n", "2")]),
                ("Y", "y", &[("r", "m")]),
            ]),
        ],
        dis: vec![ins(&[("X", "k", &[("n", "9")]), ("Y", "k", &[("r", "k")])])],
    });
    let cs = sp(&["X", "Y"], &[], &[], &[]);
    let ds = sp(&["Z"], &[], &[], &[]);
    v.push(Fx {
        name: "claimed-key-two-source-relations",
        c: cs,
        d: ds,
        f: mp(&[("X", "Z"), ("Y", "Z")], &[], &[]),
        cis: vec![
            ins(&[("X", "k", &[]), ("Y", "m", &[])]),
            ins(&[("X", "k", &[]), ("Y", "k", &[])]),
            ins(&[("X", "k", &[]), ("X", "m", &[]), ("Y", "k", &[])]),
        ],
        dis: vec![ins(&[("Z", "q", &[])])],
    });
    // generated path image (no identity member).
    v.push(Fx {
        name: "generated-path-image",
        c: sp(&["A"], &[], &[], &[]),
        d: sp(&["A2", "B2"], &[("A2", "p", "B2")], &[], &[]),
        f: mp(&[("A", "A2")], &[], &[]),
        cis: vec![
            ins(&[("A", "a", &[])]),
            ins(&[("A", "a", &[]), ("A", "b", &[])]),
            ins(&[]),
        ],
        dis: vec![ins(&[("B2", "b", &[]), ("A2", "a", &[("p", "b")])])],
    });
    // target path equations merge generated images.
    v.push(Fx {
        name: "target-equation-merges-images",
        c: sp(&["A", "B"], &[("A", "u", "B")], &[], &[]),
        d: sp(
            &["A", "B"],
            &[("A", "h1", "B"), ("A", "h2", "B")],
            &[],
            &[("A", &["h1"], &["h2"])],
        ),
        f: mp(&[("A", "A"), ("B", "B")], &[("A", "u", &["h1"])], &[]),
        cis: vec![
            ins(&[("A", "a", &[("u", "b")]), ("B", "b", &[])]),
            ins(&[("B", "b", &[])]),
        ],
        dis: vec![ins(&[
            ("B", "b", &[]),
            ("A", "a", &[("h1", "b"), ("h2", "b")]),
        ])],
    });
    // Δ with multi-step paths, attribute walks through intermediates, and an uncovered relation.
    v.push(Fx {
        name: "delta-lineage",
        c: sp(
            &["Item", "Own"],
            &[("Item", "owner", "Own")],
            &[("Item", "label", "Str"), ("Item", "deep", "Str")],
            &[],
        ),
        d: sp(
            &["Row", "Mid", "Leaf", "Orphan"],
            &[("Row", "a", "Mid"), ("Mid", "b", "Leaf")],
            &[("Row", "name", "Str"), ("Leaf", "tag", "Str")],
            &[],
        ),
        f: mp(
            &[("Item", "Row"), ("Own", "Leaf")],
            &[("Item", "owner", &["a", "b"])],
            &[
                ("Item", "label", &[], "name"),
                ("Item", "deep", &["a", "b"], "tag"),
            ],
        ),
        cis: vec![],
        dis: vec![
            ins(&[
                ("Leaf", "l1", &[("tag", "T1")]),
                ("Mid", "m1", &[("b", "l1")]),
                ("Row", "r1", &[("name", "N1"), ("a", "m1")]),
                ("Row", "r2", &[("name", "N2"), ("a", "m1")]),
                ("Orphan", "o", &[]),
            ]),
            ins(&[]),
        ],
    });
    // Σ and Π over a chain with a nonidentity composite image.
    v.push(Fx {
        name: "composite-arrow-image",
        c: sp(&["A", "B"], &[("A", "u", "B")], &[("B", "n", "Int")], &[]),
        d: sp(
            &["A", "M", "B"],
            &[("A", "x", "M"), ("M", "y", "B")],
            &[("B", "n", "Int")],
            &[],
        ),
        f: mp(
            &[("A", "A"), ("B", "B")],
            &[("A", "u", &["x", "y"])],
            &[("B", "n", &[], "n")],
        ),
        cis: vec![
            ins(&[
                ("B", "b1", &[("n", "1")]),
                ("B", "b2", &[("n", "2")]),
                ("A", "a1", &[("u", "b1")]),
                ("A", "a2", &[("u", "b1")]),
            ]),
            ins(&[("B", "b1", &[("n", "1")])]),
        ],
        dis: vec![ins(&[
            ("B", "b", &[("n", "3")]),
            ("M", "m", &[("y", "b")]),
            ("A", "a", &[("x", "m")]),
        ])],
    });
    v
}

// ---------------------------------------------------------------------------
// Seeded random corpus of tiny schemas / morphisms / instances
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pct(&mut self, p: u64) -> bool {
        self.next() % 100 < p
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const SORTS: [&str; 3] = ["Int", "Str", "Bool"];

fn sort_values(sort: &str) -> &'static [&'static str] {
    match sort {
        "Int" => &["0", "1", "2"],
        "Str" => &["x", "y"],
        _ => &["true", "false"],
    }
}

/// Every path of length 0..=max from `from`: (arrows, end).
fn paths_from(s: &Sp, from: &str, max: usize) -> Vec<(Vec<String>, String)> {
    let mut out = vec![(vec![], from.to_string())];
    let mut frontier = out.clone();
    for _ in 0..max {
        let mut next = Vec::new();
        for (p, end) in &frontier {
            for (src, name, tgt) in &s.arrows {
                if src == end {
                    let mut q = p.clone();
                    q.push(name.clone());
                    next.push((q, tgt.clone()));
                }
            }
        }
        out.extend(next.iter().cloned());
        frontier = next;
    }
    out
}

fn add_random_equation(rng: &mut Rng, s: &mut Sp) {
    for _ in 0..6 {
        let from = rng.pick(&s.objs).clone();
        let ps: Vec<_> = paths_from(s, &from, 3)
            .into_iter()
            .filter(|(p, _)| !p.is_empty())
            .collect();
        let mut pairs = Vec::new();
        for (i, (p, e)) in ps.iter().enumerate() {
            for (q, f) in &ps[i + 1..] {
                if e == f && p != q {
                    pairs.push((p.clone(), q.clone()));
                }
            }
        }
        if !pairs.is_empty() {
            let (l, r) = rng.pick(&pairs).clone();
            s.eqs.push((from, l, r));
            return;
        }
    }
}

/// Source schema: objects `O0..`, arrows only forward, 0..2 attrs per object.
fn gen_source(rng: &mut Rng) -> Sp {
    let n = 2 + rng.below(3);
    let objs: Vec<String> = (0..n).map(|i| format!("O{i}")).collect();
    let mut s = Sp {
        objs: objs.clone(),
        ..Sp::default()
    };
    for i in 0..n {
        for j in i + 1..n {
            for k in 0..(if rng.pct(45) { 1 + rng.below(2) } else { 0 }) {
                s.arrows
                    .push((objs[i].clone(), format!("a{j}_{k}"), objs[j].clone()));
            }
        }
        for k in 0..rng.below(2) {
            s.attrs.push((
                objs[i].clone(),
                format!("n{k}"),
                rng.pick(&SORTS).to_string(),
            ));
        }
    }
    if rng.pct(40) {
        add_random_equation(rng, &mut s);
    }
    s
}

/// Target schema derived from the source: `P{i}` copies, plus extras.
fn gen_target(rng: &mut Rng, c: &Sp) -> (Sp, Mp) {
    let n = c.objs.len();
    let extra = rng.below(3);
    let mut d = Sp::default();
    for i in 0..n {
        d.objs.push(format!("P{i}"));
    }
    for k in 0..extra {
        d.objs.push(format!("Q{k}"));
    }
    let p = |o: &str| format!("P{}", &o[1..]);
    for (s, nm, t) in &c.arrows {
        d.arrows.push((p(s), nm.clone(), p(t)));
    }
    for (o, nm, st) in &c.attrs {
        d.attrs.push((p(o), nm.clone(), st.clone()));
    }
    // Extra arrows: P_i -> P_j (i<j), P -> Q, Q_k -> Q_l (k<l).
    for i in 0..d.objs.len() {
        for j in i + 1..d.objs.len() {
            if rng.pct(30) {
                d.arrows
                    .push((d.objs[i].clone(), format!("x{j}"), d.objs[j].clone()));
            }
        }
    }
    // Extra attributes (sometimes a sort the source cannot fix: free scalars).
    for ob in d.objs.clone() {
        if rng.pct(18) {
            d.attrs
                .push((ob, "extra".into(), rng.pick(&SORTS).to_string()));
        }
    }
    if rng.pct(55) {
        for (s, l, r) in &c.eqs {
            d.eqs.push((p(s), l.clone(), r.clone()));
        }
    }
    if rng.pct(30) {
        add_random_equation(rng, &mut d);
    }
    // The morphism: objects P_i, arrows to the same-named arrow or another path.
    let mut f = Mp::default();
    for o in &c.objs {
        f.objects.push((o.clone(), p(o)));
    }
    for (s, nm, t) in &c.arrows {
        let path = if rng.pct(70) {
            vec![nm.clone()]
        } else {
            let alts: Vec<_> = paths_from(&d, &p(s), 3)
                .into_iter()
                .filter(|(_, e)| *e == p(t))
                .collect();
            rng.pick(&alts).0.clone()
        };
        f.arrows.push((s.clone(), nm.clone(), path));
    }
    for (o, nm, st) in &c.attrs {
        let alts: Vec<(Vec<String>, String)> = paths_from(&d, &p(o), 2)
            .into_iter()
            .flat_map(|(path, end)| {
                d.attrs
                    .iter()
                    .filter(|(ob, _, sort)| *ob == end && sort == st)
                    .map(|(_, an, _)| (path.clone(), an.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
        let own = (vec![], nm.clone());
        let (path, term) = if rng.pct(75) || alts.is_empty() {
            own
        } else {
            rng.pick(&alts).clone()
        };
        f.attrs.push((o.clone(), nm.clone(), path, term));
    }
    (d, f)
}

/// Break a valid morphism in one way that admission must refuse.
fn break_morphism(rng: &mut Rng, c: &Sp, d: &Sp, f: &Mp) -> Option<Mp> {
    let mut g = f.clone();
    match rng.below(5) {
        0 if !g.arrows.is_empty() => {
            let i = rng.below(g.arrows.len());
            g.arrows.remove(i);
        }
        1 if !g.attrs.is_empty() => {
            let i = rng.below(g.attrs.len());
            g.attrs.remove(i);
        }
        2 if !g.arrows.is_empty() => {
            // Path that cannot compose: an arrow name absent from the target.
            let i = rng.below(g.arrows.len());
            g.arrows[i].2.push("zz".into());
        }
        3 if !g.attrs.is_empty() => {
            // Terminal attribute that does not exist.
            let i = rng.below(g.attrs.len());
            g.attrs[i].3 = "nope".into();
        }
        4 => {
            let _ = (c, d);
            g.objects.pop();
        }
        _ => return None,
    }
    Some(g)
}

fn gen_instance(rng: &mut Rng, s: &Sp, with_check: &dyn Fn(&In) -> bool) -> In {
    for _ in 0..40 {
        let mut rows: In = Vec::new();
        let mut keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for ob in s.objs.iter().rev() {
            let pool = ["k0", "k1", "k2", "k3"];
            let n = rng.below(3);
            let mut mine = BTreeSet::new();
            for _ in 0..n {
                mine.insert(rng.pick(&pool).to_string());
            }
            for k in mine {
                let mut fs = BTreeMap::new();
                let mut ok = true;
                for (src, nm, tgt) in &s.arrows {
                    if src == ob {
                        match keys.get(tgt).filter(|v| !v.is_empty()) {
                            Some(v) => {
                                fs.insert(nm.clone(), rng.pick(v).clone());
                            }
                            None => ok = false,
                        }
                    }
                }
                for (src, nm, sort) in &s.attrs {
                    if src == ob {
                        fs.insert(nm.clone(), rng.pick(sort_values(sort)).to_string());
                    }
                }
                if ok {
                    keys.entry(ob.clone()).or_default().push(k.clone());
                    rows.push((ob.clone(), k, fs));
                }
            }
        }
        if with_check(&rows) {
            return rows;
        }
    }
    Vec::new()
}

fn random_corpus(seed: u64, count: usize) -> Vec<Fx> {
    let mut rng = Rng(seed);
    let mut out = Vec::new();
    for _ in 0..count {
        let c = gen_source(&mut rng);
        let (d, f) = gen_target(&mut rng, &c);
        let (cc, dc) = (prod_cat(&c), prod_cat(&d));
        let valid_c = |i: &In| prod_instance(&cc, i).is_some();
        let valid_d = |i: &In| prod_instance(&dc, i).is_some();
        let cis: Vec<In> = (0..3)
            .map(|_| gen_instance(&mut rng, &c, &valid_c))
            .collect();
        let dis: Vec<In> = (0..2)
            .map(|_| gen_instance(&mut rng, &d, &valid_d))
            .collect();
        // Some raw (possibly invalid) instances exercise the instance verdicts too.
        let mut cis = cis;
        let mut raw = gen_instance(&mut rng, &c, &|_| true);
        if let Some(r) = raw.first_mut() {
            if let Some((_, v)) = r.2.iter_mut().next() {
                if rng.pct(50) {
                    *v = "not-a-valid-value-or-key".into();
                }
            }
        }
        cis.push(raw);
        out.push(Fx {
            name: "random",
            c: c.clone(),
            d: d.clone(),
            f: f.clone(),
            cis: cis.clone(),
            dis: dis.clone(),
        });
        if let Some(bad) = break_morphism(&mut rng, &c, &d, &f) {
            out.push(Fx {
                name: "random-malformed",
                c,
                d,
                f: bad,
                cis: vec![],
                dis: vec![],
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn hand_fixtures_agree_with_the_oracle() {
    let mut st = Stats::default();
    for fx in fixtures() {
        crosscheck(fx.name, &fx.c, &fx.d, &fx.f, &fx.cis, &fx.dis, &mut st);
    }
    eprintln!("hand fixtures: {st:?}");
    assert!(
        st.preserved >= 15 && st.not_preserved >= 1 && st.invalid >= 6,
        "{st:?}"
    );
    assert!(
        st.sigma_computed >= 15 && st.sigma_unsupported >= 2 && st.sigma_contradicted >= 1,
        "{st:?}"
    );
    assert!(
        st.pi_computed >= 10 && st.pi_unsupported >= 1 && st.pi_empty_family >= 2,
        "{st:?}"
    );
    assert!(
        st.sigma_reserved >= 5 && st.sigma_digest_keys >= 5,
        "{st:?}"
    );
    assert!(
        st.delta >= 6 && st.instances_invalid >= 1 && st.budget_unfinished > 0,
        "{st:?}"
    );
}

#[test]
fn random_corpus_agrees_with_the_oracle() {
    let mut st = Stats::default();
    for (i, fx) in random_corpus(0xB1_C0DE_2026, 150).into_iter().enumerate() {
        crosscheck(
            &format!("random#{i}"),
            &fx.c,
            &fx.d,
            &fx.f,
            &fx.cis,
            &fx.dis,
            &mut st,
        );
    }
    eprintln!("random corpus: {st:?}");
    assert!(st.cases >= 150, "{st:?}");
    // The corpus must exercise every outcome class, or it proves nothing.
    assert!(
        st.preserved >= 30 && st.not_preserved >= 5 && st.invalid >= 10,
        "{st:?}"
    );
    assert!(
        st.sigma_computed >= 50 && st.sigma_unsupported >= 5,
        "{st:?}"
    );
    assert!(st.pi_computed >= 50 && st.pi_families >= 50, "{st:?}");
    assert!(
        st.sigma_reserved >= 20 && st.sigma_digest_keys >= 20,
        "{st:?}"
    );
    assert!(st.delta >= 50 && st.nonempty_results >= 100, "{st:?}");
    assert!(
        st.instances_valid >= 100 && st.instances_invalid >= 5,
        "{st:?}"
    );
    assert!(
        st.oracle_declined * 20 <= st.pi_computed,
        "oracle declined too often: {st:?}"
    );
}

#[test]
fn random_corpus_second_seed_agrees_with_the_oracle() {
    let mut st = Stats::default();
    for (i, fx) in random_corpus(0x05EE_D0FF_7C14, 150).into_iter().enumerate() {
        crosscheck(
            &format!("random2#{i}"),
            &fx.c,
            &fx.d,
            &fx.f,
            &fx.cis,
            &fx.dis,
            &mut st,
        );
    }
    eprintln!("random corpus 2: {st:?}");
    assert!(st.cases >= 150, "{st:?}");
    assert!(
        st.oracle_declined * 20 <= st.pi_computed,
        "oracle declined too often: {st:?}"
    );
}

// ---------------------------------------------------------------------------
// The contract's "(with O)" halves
// ---------------------------------------------------------------------------

#[test]
fn sigma_forgotten_bool_has_no_fixed_scalar_left_adjoint_with_oracle() {
    let c = sp(&["X"], &[], &[], &[]);
    let d = sp(&["Y"], &[], &[("Y", "flag", "Bool")], &[]);
    let f = mp(&[("X", "Y")], &[], &[]);
    let (cc, dc) = (prod_cat(&c), prod_cat(&d));
    let k = match check_morphism(
        &cc,
        &dc,
        &prod_morphism(&cc, &dc, &f),
        &mut Meter::new(big()),
    )
    .unwrap()
    {
        Run::Finished(MapCheck::Preserved(k)) => k,
        other => panic!("{other:?}"),
    };
    let one = ins(&[("X", "x", &[])]);
    let none: In = vec![];
    // Both implementations: Σ of a singleton leaves `flag` free -> Unsupported(Y); never true/false.
    let vi = prod_instance(&cc, &one).unwrap();
    assert_eq!(
        prod_cls(&sigma(&k, &vi, &mut Meter::new(big()))),
        Cls::Unsupported("Y".into())
    );
    let os = run_oracle(&oracle_req(
        "sigma",
        &c,
        &d,
        &f,
        Some(o_instance(&c, &one)),
        None,
        None,
    ));
    assert_eq!(o_cls(&os), Cls::Unsupported("Y".into()), "{os}");
    // The empty instance needs no scalar: Computed and empty on both.
    let ve = prod_instance(&cc, &none).unwrap();
    let ps = sigma(&k, &ve, &mut Meter::new(big()));
    assert_eq!(prod_cls(&ps), Cls::Computed);
    let oe = run_oracle(&oracle_req(
        "sigma",
        &c,
        &d,
        &f,
        Some(o_instance(&c, &none)),
        None,
        None,
    ));
    assert_eq!(o_cls(&oe), Cls::Computed);
    assert!(ninst(&oe["instance"]).is_empty());

    // Why no choice can be a left adjoint, decided by the ORACLE's brute-force homs and Δ:
    // Hom_D(L, t) must be naturally Hom_C(x, Δ t) for t in {flag=true, flag=false, empty}.
    let (sc, sd) = (o_schema_of(&c), o_schema_of(&d));
    let targets: Vec<In> = vec![
        ins(&[("Y", "y", &[("flag", "true")])]),
        ins(&[("Y", "y", &[("flag", "false")])]),
        vec![],
    ];
    let x = o_inst_of(&o_instance(&c, &one));
    let mut want = Vec::new();
    for t in &targets {
        let dv = run_oracle(&oracle_req(
            "delta",
            &c,
            &d,
            &f,
            Some(o_instance(&d, t)),
            None,
            None,
        ));
        assert_eq!(o_cls(&dv), Cls::Computed);
        let dt = o_inst_of(&dv["instance"]);
        want.push(o::iso::homs(&sc, &x, &dt, 100).expect("bounded").len());
    }
    assert_eq!(
        want,
        vec![1, 1, 0],
        "x maps into Δ(true), Δ(false) but not Δ(empty)"
    );
    let mut candidates: Vec<In> = vec![vec![]];
    for n in 1..=3usize {
        for mask in 0..(1u32 << n) {
            candidates.push(
                (0..n)
                    .map(|j| {
                        (
                            "Y".to_string(),
                            format!("y{j}"),
                            BTreeMap::from([(
                                "flag".to_string(),
                                if mask >> j & 1 == 1 { "true" } else { "false" }.to_string(),
                            )]),
                        )
                    })
                    .collect(),
            );
        }
    }
    let mut survivors = 0;
    for l in &candidates {
        let li = o_inst_of(&o_instance(&d, l));
        let got: Vec<usize> = targets
            .iter()
            .map(|t| {
                o::iso::homs(&sd, &li, &o_inst_of(&o_instance(&d, t)), 100)
                    .expect("bounded")
                    .len()
            })
            .collect();
        if got == want {
            survivors += 1;
        }
    }
    assert_eq!(survivors, 0, "no instance over D represents the free Bool");

    // Positive control: a source-determined Bool is Computed with exactly the source key and value.
    let c2 = sp(&["X"], &[], &[("X", "b", "Bool")], &[]);
    let f2 = mp(&[("X", "Y")], &[], &[("X", "b", &[], "flag")]);
    let c2c = prod_cat(&c2);
    let k2 = match check_morphism(
        &c2c,
        &dc,
        &prod_morphism(&c2c, &dc, &f2),
        &mut Meter::new(big()),
    )
    .unwrap()
    {
        Run::Finished(MapCheck::Preserved(k)) => k,
        other => panic!("{other:?}"),
    };
    let i2 = ins(&[("X", "x", &[("b", "true")])]);
    let v2 = prod_instance(&c2c, &i2).unwrap();
    let ctx = ctx_values(v2.pin(), &k2);
    let o2 = run_oracle(&oracle_req(
        "sigma",
        &c2,
        &d,
        &f2,
        Some(o_instance(&c2, &i2)),
        Some(ctx),
        None,
    ));
    assert_eq!(o_cls(&o2), Cls::Computed);
    let p2 = match sigma(&k2, &v2, &mut Meter::new(big())).unwrap() {
        Run::Finished(MapResult::Computed(s)) => s,
        other => panic!("{other:?}"),
    };
    let po = rows_to_o(&d, &p2.chase.rows);
    assert_eq!(ninst(&o2["instance"]), ninst(&po));
    assert_eq!(
        ninst(&po),
        BTreeMap::from([(
            ("Y".to_string(), "x".to_string()),
            BTreeMap::from([("flag".to_string(), "true".to_string())])
        )])
    );
}

#[test]
fn quotient_and_two_component_family_have_exact_physical_keys_with_oracle() {
    let (c, d, f) = parallel_spec();
    let i = ins(&[
        ("T", "t1", &[]),
        ("T", "t2", &[]),
        ("S", "s1", &[("a", "t1"), ("b", "t1")]),
        ("S", "s2", &[("a", "t2"), ("b", "t2")]),
        ("S", "s3", &[("a", "t1"), ("b", "t2")]),
    ]);
    let (cc, dc) = (prod_cat(&c), prod_cat(&d));
    let (_, k) = prod_verdict(&cc, &dc, &prod_morphism(&cc, &dc, &f), big());
    let k = k.unwrap();
    let vi = prod_instance(&cc, &i).unwrap();
    let ctx = ctx_values(vi.pin(), &k);
    let os = run_oracle(&oracle_req(
        "sigma",
        &c,
        &d,
        &f,
        Some(o_instance(&c, &i)),
        Some(ctx.clone()),
        None,
    ));
    let op = run_oracle(&oracle_req(
        "pi",
        &c,
        &d,
        &f,
        Some(o_instance(&c, &i)),
        None,
        None,
    ));
    let s = match sigma(&k, &vi, &mut Meter::new(big())).unwrap() {
        Run::Finished(MapResult::Computed(s)) => s,
        other => panic!("{other:?}"),
    };
    let p = match pi(&k, &vi, &mut Meter::new(big())).unwrap() {
        Run::Finished(MapResult::Computed(p)) => p,
        other => panic!("{other:?}"),
    };

    // Independent key formula from the contract text, built with the ORACLE's Doc digest.
    let pcd = |from: &str, to: &str, arrows: &[&str]| {
        o::morphism::doc_hex(
            o::morphism::F_PATH_CLASS,
            &J::obj(vec![
                ("from", J::s(from)),
                ("to", J::s(to)),
                ("arrows", J::Arr(arrows.iter().map(|x| J::s(x)).collect())),
            ]),
        )
    };
    let idj = |r: &str, k: &str| J::obj(vec![("relation", J::s(r)), ("key", J::s(k))]);

    // Π: S2 families need a(x) = b(x): s1, s2 only (s3 has none). Two components each:
    // (S,[] ) and (T,[u]); key = Doc digest of the sorted component array.
    let s2_fams: Vec<_> = p
        .families
        .iter()
        .filter(|f| f.row.id.relation == "S2")
        .collect();
    assert_eq!(s2_fams.len(), 2);
    let comp = |obj: &str, pc: String, mr: &str, mk: &str| {
        J::obj(vec![
            ("member", idj(mr, mk)),
            ("obj", J::s(obj)),
            ("path_class", J::s(&pc)),
        ])
    };
    for (s_key, t_key) in [("s1", "t1"), ("s2", "t2")] {
        let mut comps = vec![
            comp("S", pcd("S2", "S2", &[]), "S", s_key),
            comp("T", pcd("S2", "T2", &["u"]), "T", t_key),
        ];
        // sort by (obj, path_class digest, member.relation, member.key)
        comps.sort_by_key(|c| {
            let g = |k: &str| match c.get(k) {
                Some(J::Str(x)) => x.clone(),
                Some(other) => match other.get("relation") {
                    Some(J::Str(x)) => x.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            (g("obj"), g("path_class"), g("member"))
        });
        let want = o::morphism::doc_hex(o::morphism::F_PI_FAMILY_KEY, &J::Arr(comps));
        assert!(
            s2_fams.iter().any(|f| f.row.id.key == want),
            "no production S2 family has the independently derived key {want} ({s_key},{t_key})"
        );
        assert!(
            op["families"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["key"] == want),
            "the oracle runner disagrees with the hand-built key"
        );
    }
    // Π whole-result agreement with the oracle runner (iso + exact).
    let rows: Vec<Row> = p.families.iter().map(|f| f.row.clone()).collect();
    assert_iso("keys", "Π", &d, &op["instance"], &rows_to_o(&d, &rows));
    assert_eq!(ninst(&op["instance"]), ninst(&rows_to_o(&d, &rows)));

    // Σ: t1 ~ t2 (s3 identifies them): one T2 class with digest key over both origins and the
    // path image of s1/s2/s3; S2 keeps s1, s2, s3 (single identity candidate, unclaimed).
    let t2 = s.chase.classes.iter().find(|c| c.relation == "T2").unwrap();
    assert!(!t2.reserved);
    let mem = |r: &str, k: &str, pc: String| {
        J::obj(vec![("path_class", J::s(&pc)), ("source", idj(r, k))])
    };
    let members = J::Arr(vec![
        mem("S", "s1", pcd("S2", "T2", &["u"])),
        mem("S", "s2", pcd("S2", "T2", &["u"])),
        mem("S", "s3", pcd("S2", "T2", &["u"])),
        mem("T", "t1", pcd("T2", "T2", &[])),
        mem("T", "t2", pcd("T2", "T2", &[])),
    ]);
    let body = J::obj(vec![
        ("origin", oj(&ctx.0)),
        ("morphism", oj(&ctx.1)),
        ("relation", J::s("T2")),
        ("members", members),
    ]);
    assert_eq!(
        t2.key,
        o::morphism::doc_hex(o::morphism::F_SIGMA_CLASS_KEY, &body),
        "T2 class key"
    );
    let s2_class_keys: BTreeSet<_> = s
        .chase
        .classes
        .iter()
        .filter(|c| c.relation == "S2")
        .map(|c| (c.key.clone(), c.reserved))
        .collect();
    assert_eq!(
        s2_class_keys,
        ["s1", "s2", "s3"]
            .iter()
            .map(|k| (k.to_string(), true))
            .collect()
    );
    // Whole-result agreement with the oracle runner.
    let po = rows_to_o(&d, &s.chase.rows);
    assert_iso("keys", "Σ", &d, &os["instance"], &po);
    assert_eq!(ninst(&os["instance"]), ninst(&po));
    // Generator names match the oracle's, and are bound to origin and morphism.
    let (_, coll) = match sigma_with_collage(&k, &vi, &mut Meter::new(big())).unwrap() {
        Run::Finished(MapResult::Computed(x)) => x,
        other => panic!("{other:?}"),
    };
    let g1 = coll.images.iter().find(|g| g.source.key == "s1").unwrap();
    let want_g = o::morphism::doc_hex(
        o::morphism::F_SIGMA_GENERATOR,
        &J::obj(vec![
            ("origin", oj(&ctx.0)),
            ("morphism", oj(&ctx.1)),
            ("source", idj("S", "s1")),
            ("into_relation", J::s("S2")),
        ]),
    );
    assert_eq!(g1.generator.birth.to_hex(), want_g);
    // Reversed internal order yields byte-identical results (exact, not up to iso).
    let rev = match sigma_ordered(&k, &vi, &mut Meter::new(big()), true).unwrap() {
        Run::Finished(MapResult::Computed((s, _))) => s,
        other => panic!("{other:?}"),
    };
    assert_eq!(rev.chase, s.chase);
    let prev = match pi_ordered(&k, &vi, &mut Meter::new(big()), true).unwrap() {
        Run::Finished(MapResult::Computed(p)) => p,
        other => panic!("{other:?}"),
    };
    assert_eq!(prev.families, p.families);
}
