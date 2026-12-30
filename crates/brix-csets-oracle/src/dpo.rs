//! Concrete DPO on keyed instances, from the categorical definition.
//!
//! A keyed instance is a finite two-sorted structure: *nodes* (row ids, each
//! in one relation) and *cells* `(node, field) -> value` where a value is a
//! data constant or a reference to a node (an arrow). A morphism is a map of
//! nodes preserving relations such that every cell of the source has an image
//! cell with the same field and the image value (constants fixed, references
//! mapped). In the admitted monic fragment all maps are inclusions by row id.
//!
//! * Pushout complement of `K -> L -> G`: `D = G - (L - K)` (nodes and cells
//!   of `L` not in `K` removed, together with every cell of a removed node);
//!   it exists iff `D` is closed (no surviving cell owned by or referring to
//!   a removed node: the dangling condition; a cell of a removed node that `L`
//!   does not contain also survives, and dangles). It is unique because the match
//!   is injective (the identification condition is vacuous).
//! * Gluing: `H = D +_K R`, the union of nodes and cells, defined iff no
//!   `(node, field)` carries two different values; `H` must then be a valid
//!   instance of the schema.
//!
//! Attributes omitted from an interface row are cells of `L - K` and of
//! `R - K`: removed by the complement, supplied again by the gluing. That is
//! the whole "only omitted attributes can change" rule.

use std::collections::{BTreeMap, BTreeSet};

use crate::json::{parse, Limits, OErr, J};
use crate::model::{canonical_i64, valid_date, Attr, Row, Rule2};

pub type NodeId = (String, String);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CellVal {
    Attr(String),
    Ref(NodeId),
}

/// Ground rows as the oracle sees them: id -> field -> text.
pub type GRows = BTreeMap<NodeId, BTreeMap<String, String>>;

/// A relation: its attributes and its arrows (field to target relation).
pub type RelDef = (BTreeMap<String, Attr>, BTreeMap<String, String>);

#[derive(Clone, Debug, Default)]
pub struct OSchema {
    /// relation -> (attributes, arrows)
    pub rels: BTreeMap<String, RelDef>,
    /// (source relation, left path, right path)
    pub eqs: Vec<CatalogueEquation>,
}

impl OSchema {
    /// Read the production-shaped schema JSON
    /// `{"relations":{R:{"key_field":..,"attributes":{a:"int"},"arrows":{x:"T"}}},
    ///   "equations":[{"source":..,"left":[..],"right":[..]}],...}`.
    pub fn from_json(bytes: &[u8]) -> Result<OSchema, OErr> {
        Self::decode(&parse(bytes, &Limits::BETA1)?)
    }

    pub(crate) fn decode(j: &J) -> Result<Self, OErr> {
        let mut out = OSchema::default();
        let Some(J::Obj(rels)) = j.get("relations") else {
            return Err(OErr::new("$.relations", "expected an object"));
        };
        for (name, r) in rels {
            let mut attrs = BTreeMap::new();
            let mut arrows = BTreeMap::new();
            if let Some(J::Obj(a)) = r.get("attributes") {
                for (f, t) in a {
                    let J::Str(t) = t else {
                        return Err(OErr::new("$.relations", "attribute type must be a string"));
                    };
                    let ty = match t.as_str() {
                        "str" => Attr::Str,
                        "int" => Attr::Int,
                        "bool" => Attr::Bool,
                        "date" => Attr::Date,
                        _ => return Err(OErr::new("$.relations", "unknown attribute type")),
                    };
                    attrs.insert(f.clone(), ty);
                }
            }
            if let Some(J::Obj(a)) = r.get("arrows") {
                for (f, t) in a {
                    let J::Str(t) = t else {
                        return Err(OErr::new("$.relations", "arrow target must be a string"));
                    };
                    arrows.insert(f.clone(), t.clone());
                }
            }
            out.rels.insert(name.clone(), (attrs, arrows));
        }
        out.eqs = decode_equations(j)?;
        Ok(out)
    }
}

pub(crate) type CatalogueEquation = (String, Vec<String>, Vec<String>);

pub(crate) fn decode_equations(j: &J) -> Result<Vec<CatalogueEquation>, OErr> {
    let mut out = Vec::new();
    if let Some(J::Arr(eqs)) = j.get("equations") {
        for e in eqs {
            let strs = |k: &str| -> Result<Vec<String>, OErr> {
                let Some(J::Arr(items)) = e.get(k) else {
                    return Err(OErr::new("$.equations", format!("{k} must be an array")));
                };
                items
                    .iter()
                    .map(|item| match item {
                        J::Str(value) => Ok(value.clone()),
                        _ => Err(OErr::new(
                            "$.equations",
                            format!("{k} path element must be a string"),
                        )),
                    })
                    .collect()
            };
            let src = match e.get("source") {
                Some(J::Str(s)) => s.clone(),
                _ => return Err(OErr::new("$.equations", "equation needs a source")),
            };
            out.push((src, strs("left")?, strs("right")?));
        }
    }
    Ok(out)
}

fn attr_ok(t: Attr, v: &str) -> bool {
    match t {
        Attr::Str => true,
        Attr::Int => canonical_i64(v).is_ok(),
        Attr::Bool => v == "true" || v == "false",
        Attr::Date => valid_date(v),
    }
}

// ---------------------------------------------------------------------------
// The structure category
// ---------------------------------------------------------------------------

/// A finite keyed structure.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Structure {
    pub nodes: BTreeSet<NodeId>,
    pub cells: BTreeMap<(NodeId, String), CellVal>,
}

impl Structure {
    /// Read ground rows through the schema (attribute fields become data
    /// cells, arrow fields become references). Unknown relation or field:
    /// `None`.
    pub fn from_rows(schema: &OSchema, rows: &GRows) -> Option<Structure> {
        let mut s = Structure::default();
        for (id, fields) in rows {
            let (_, arrows) = schema.rels.get(&id.0)?;
            s.nodes.insert(id.clone());
            for (f, v) in fields {
                let val = match arrows.get(f) {
                    Some(target) => CellVal::Ref((target.clone(), v.clone())),
                    None => CellVal::Attr(v.clone()),
                };
                s.cells.insert((id.clone(), f.clone()), val);
            }
        }
        Some(s)
    }

    /// Ground rows of the structure (each node's cells).
    pub fn to_rows(&self) -> GRows {
        let mut out: GRows = self
            .nodes
            .iter()
            .map(|n| (n.clone(), BTreeMap::new()))
            .collect();
        for ((n, f), v) in &self.cells {
            let text = match v {
                CellVal::Attr(t) => t.clone(),
                CellVal::Ref((_, k)) => k.clone(),
            };
            if let Some(m) = out.get_mut(n) {
                m.insert(f.clone(), text);
            }
        }
        out
    }

    /// Closed: every cell's owner is a node and every reference resolves.
    /// Returns the first violating `(owner, field, target)` if any.
    pub fn dangling(&self) -> Option<(NodeId, String, Option<NodeId>)> {
        for ((n, f), v) in &self.cells {
            if !self.nodes.contains(n) {
                return Some((n.clone(), f.clone(), None));
            }
            if let CellVal::Ref(t) = v {
                if !self.nodes.contains(t) {
                    return Some((n.clone(), f.clone(), Some(t.clone())));
                }
            }
        }
        None
    }

    /// Is `self` a substructure (inclusion) of `big`?
    pub fn included_in(&self, big: &Structure) -> bool {
        self.nodes.is_subset(&big.nodes)
            && self.cells.iter().all(|(k, v)| big.cells.get(k) == Some(v))
    }
}

/// Is a node map `f` (given on all nodes of `a`) a morphism `a -> b`?
pub fn is_morphism(a: &Structure, b: &Structure, f: &BTreeMap<NodeId, NodeId>) -> bool {
    for n in &a.nodes {
        match f.get(n) {
            Some(m) if b.nodes.contains(m) && m.0 == n.0 => {}
            _ => return false,
        }
    }
    for ((n, fld), v) in &a.cells {
        let Some(m) = f.get(n) else { return false };
        let want = match v {
            CellVal::Attr(t) => CellVal::Attr(t.clone()),
            CellVal::Ref(t) => match f.get(t) {
                Some(x) => CellVal::Ref(x.clone()),
                None => return false,
            },
        };
        if b.cells.get(&(m.clone(), fld.clone())) != Some(&want) {
            return false;
        }
    }
    true
}

/// Pushout complement of an inclusion `K <= L` inside `G` (with `L <= G`):
/// `Err` carries the dangling witness when none exists.
#[allow(clippy::type_complexity)]
pub fn complement(
    g: &Structure,
    l: &Structure,
    k: &Structure,
) -> Result<Structure, (NodeId, String, Option<NodeId>)> {
    let mut d = g.clone();
    for ((n, f), v) in &l.cells {
        if k.cells.get(&(n.clone(), f.clone())) != Some(v) {
            d.cells.remove(&(n.clone(), f.clone()));
        }
    }
    let gone: Vec<NodeId> = l.nodes.difference(&k.nodes).cloned().collect();
    // Only the nodes and cells of L - K go. A cell of a removed node that L
    // does not contain stays behind with no owner: that is a dangling cell.
    for n in &gone {
        d.nodes.remove(n);
    }
    match d.dangling() {
        Some(w) => Err(w),
        None => Ok(d),
    }
}

/// Gluing `D +_K R`. `Err(node, field)` when a slot receives two values.
pub fn glue(d: &Structure, r: &Structure) -> Result<Structure, (NodeId, String)> {
    let mut h = d.clone();
    h.nodes.extend(r.nodes.iter().cloned());
    for (key, v) in &r.cells {
        match h.cells.get(key) {
            Some(old) if old != v => return Err(key.clone()),
            _ => {
                h.cells.insert(key.clone(), v.clone());
            }
        }
    }
    Ok(h)
}

// ---------------------------------------------------------------------------
// Validity of a full instance (shape, types, closure, path equations)
// ---------------------------------------------------------------------------

/// Why an instance is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalid {
    Shape(NodeId),
    Type(NodeId, String),
    Dangling(NodeId, String),
    Equation(NodeId, usize),
}

pub fn validate(schema: &OSchema, rows: &GRows) -> Result<(), Invalid> {
    for (id, fields) in rows {
        let Some((attrs, arrows)) = schema.rels.get(&id.0) else {
            return Err(Invalid::Shape(id.clone()));
        };
        let want: BTreeSet<&String> = attrs.keys().chain(arrows.keys()).collect();
        let have: BTreeSet<&String> = fields.keys().collect();
        if want != have {
            return Err(Invalid::Shape(id.clone()));
        }
        for (f, t) in attrs {
            if !attr_ok(*t, &fields[f]) {
                return Err(Invalid::Type(id.clone(), f.clone()));
            }
        }
        for (f, target) in arrows {
            if !rows.contains_key(&(target.clone(), fields[f].clone())) {
                return Err(Invalid::Dangling(id.clone(), f.clone()));
            }
        }
    }
    for id in rows.keys() {
        for (i, (src, l, r)) in schema.eqs.iter().enumerate() {
            if *src == id.0 && follow(schema, rows, id, l) != follow(schema, rows, id, r) {
                return Err(Invalid::Equation(id.clone(), i));
            }
        }
    }
    Ok(())
}

fn follow(schema: &OSchema, rows: &GRows, start: &NodeId, path: &[String]) -> Option<NodeId> {
    let mut cur = start.clone();
    for a in path {
        let target = schema.rels.get(&cur.0)?.1.get(a)?;
        let key = rows.get(&cur)?.get(a)?;
        cur = (target.clone(), key.clone());
    }
    Some(cur)
}

// ---------------------------------------------------------------------------
// Concrete rule application
// ---------------------------------------------------------------------------

/// Refusal class of the oracle's DPO. The check order is the oracle's own
/// (the contract fixes no order): base, duplicate ids, fragments, interface,
/// left match, freshness, complement, gluing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    BaseInvalid,
    DuplicateId,
    FragmentInvalid,
    InterfaceInvalid,
    LeftMismatch(NodeId),
    KeyOccupied(NodeId),
    ComplementDangling,
    GlueInvalid,
}

fn side(rows: &[Row]) -> Result<GRows, Refusal> {
    let mut out = GRows::new();
    for r in rows {
        if out
            .insert((r.relation.clone(), r.key.clone()), r.fields.clone())
            .is_some()
        {
            return Err(Refusal::DuplicateId);
        }
    }
    Ok(out)
}

/// Apply `rule` to `g` and return the result rows, or the refusal class.
pub fn apply(schema: &OSchema, g: &GRows, rule: &Rule2) -> Result<GRows, Refusal> {
    validate(schema, g).map_err(|_| Refusal::BaseInvalid)?;
    let (l, k, r) = (
        side(&rule.left)?,
        side(&rule.interface)?,
        side(&rule.right)?,
    );
    for frag in [&l, &r] {
        validate(schema, frag).map_err(|_| Refusal::FragmentInvalid)?;
    }
    // Interface: every K row lies in L and R, carries every arrow, and agrees
    // with both on the fields it carries (which must be value fields).
    for (id, kf) in &k {
        let (Some(lf), Some(rf)) = (l.get(id), r.get(id)) else {
            return Err(Refusal::InterfaceInvalid);
        };
        let (attrs, arrows) = &schema.rels[&id.0];
        if arrows.keys().any(|a| !kf.contains_key(a)) {
            return Err(Refusal::InterfaceInvalid);
        }
        for (f, v) in kf {
            if lf.get(f) != Some(v) || rf.get(f) != Some(v) {
                return Err(Refusal::InterfaceInvalid);
            }
            if !attrs.contains_key(f) && !arrows.contains_key(f) {
                return Err(Refusal::InterfaceInvalid);
            }
        }
    }
    // The match L -> G is the inclusion by row id: every L row occurs in G
    // with exactly its fields.
    for (id, f) in &l {
        if g.get(id) != Some(f) {
            return Err(Refusal::LeftMismatch(id.clone()));
        }
    }
    // Freshness of R - K.
    for id in r.keys().filter(|i| !k.contains_key(*i)) {
        if g.contains_key(id) {
            return Err(Refusal::KeyOccupied(id.clone()));
        }
    }
    // Structures.
    let gs = Structure::from_rows(schema, g).ok_or(Refusal::BaseInvalid)?;
    let ls = Structure::from_rows(schema, &l).ok_or(Refusal::FragmentInvalid)?;
    let rs = Structure::from_rows(schema, &r).ok_or(Refusal::FragmentInvalid)?;
    // K as a structure: its nodes and only the cells it carries.
    let mut ks = Structure::default();
    for (id, kf) in &k {
        ks.nodes.insert(id.clone());
        let (_, arrows) = &schema.rels[&id.0];
        for (f, v) in kf {
            let val = match arrows.get(f) {
                Some(t) => CellVal::Ref((t.clone(), v.clone())),
                None => CellVal::Attr(v.clone()),
            };
            ks.cells.insert((id.clone(), f.clone()), val);
        }
    }
    let d = complement(&gs, &ls, &ks).map_err(|_| Refusal::ComplementDangling)?;
    let h = glue(&d, &rs).map_err(|_| Refusal::GlueInvalid)?;
    let rows = h.to_rows();
    validate(schema, &rows).map_err(|_| Refusal::GlueInvalid)?;
    Ok(rows)
}
