//! The pure row fragment of DPO: concrete [`Rule2`] application with the
//! complement, gluing, dangling and identification checks. Independence and
//! sequence composition live in `independence` and `compose`.

use std::collections::{BTreeMap, BTreeSet};

use super::super::transition_contract::{Id, InputError, Rule2};
use super::super::transition_preview::{check_scan_footprint, check_size, Rows, Schema, Violation};

pub use super::independence::{independent, independent_rows};

/// Where in the DPO construction a violation was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DpoStage {
    /// The base rows are not a valid instance.
    Base,
    /// A rule fragment (L or R) is not a valid instance.
    Fragment,
    /// Context closure while building the rule.
    Closure,
    /// The interface is not a common sub-fragment.
    Interface,
    /// The complement `G minus (L minus K)` is invalid (dangling rows).
    Complement,
    /// The glued result `complement + (R minus K)` is invalid.
    Glue,
}

/// A typed refusal of a concrete DPO step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DpoRefusal {
    /// The match result was unfinished or ambiguous.
    Interrupted,
    /// Selection incompatible with the outcome, or proposal not reproduced.
    SelectionMismatch(String),
    /// A supplied match does not verify on the rows.
    MatchInvalid(String),
    /// Alias fibers that are not the declared exact preserved quotient.
    Identification {
        reason: String,
        rows: BTreeSet<Id>,
    },
    Dangling {
        stage: DpoStage,
        source: Id,
        arrow: String,
        target: Id,
    },
    /// Any other validation failure (shape, type, equation).
    Invalid {
        stage: DpoStage,
        detail: String,
    },
    /// A left row does not match the base rows exactly.
    LeftMismatch(Id),
    /// An added key already exists (this also forbids reusing a key freed in
    /// the same rule).
    KeyOccupied(Id),
    /// Duplicate identity on one side of a rule.
    DuplicateId {
        side: &'static str,
        id: Id,
    },
    /// Interface violates key/arrow/overlap requirements.
    InvalidInterface {
        id: Id,
        reason: String,
    },
    Input(InputError),
}

impl DpoRefusal {
    pub(crate) fn from_violation(stage: DpoStage, v: Violation) -> DpoRefusal {
        match v {
            Violation::Dangling {
                source,
                arrow,
                target,
            } => DpoRefusal::Dangling {
                stage,
                source,
                arrow,
                target,
            },
            other => DpoRefusal::Invalid {
                stage,
                detail: format!("{other:?}"),
            },
        }
    }

    /// Row ids implicated, for conflict reports.
    pub(super) fn rows(&self) -> BTreeSet<Id> {
        match self {
            DpoRefusal::Dangling { source, target, .. } => {
                BTreeSet::from([source.clone(), target.clone()])
            }
            DpoRefusal::LeftMismatch(i) | DpoRefusal::KeyOccupied(i) => BTreeSet::from([i.clone()]),
            DpoRefusal::DuplicateId { id, .. } | DpoRefusal::InvalidInterface { id, .. } => {
                BTreeSet::from([id.clone()])
            }
            DpoRefusal::Identification { rows, .. } => rows.clone(),
            DpoRefusal::Invalid { detail, .. } => {
                let _ = detail;
                BTreeSet::new()
            }
            _ => BTreeSet::new(),
        }
    }
}

type RowMap = BTreeMap<Id, BTreeMap<String, String>>;

fn side(
    name: &'static str,
    rows: &[super::super::transition_contract::Row],
) -> Result<RowMap, DpoRefusal> {
    let mut out = RowMap::new();
    for r in rows {
        if out.insert(r.id.clone(), r.fields.clone()).is_some() {
            return Err(DpoRefusal::DuplicateId {
                side: name,
                id: r.id.clone(),
            });
        }
    }
    Ok(out)
}

/// Apply a concrete rule at `rows` and return the result rows.
///
/// Order of checks: base validity, duplicate ids, fragments L and R, the
/// interface (key and arrows required and identical; only attributes may be
/// omitted), exact left match, key freshness of additions, the **complement**
/// `rows - (L - K)` (dangling rows are refused *before* any gluing), then the
/// glued result (types, arrows, path equations).
pub fn apply_rule2(schema: &Schema, rows: &Rows, rule: &Rule2) -> Result<Rows, DpoRefusal> {
    schema
        .validate_rows(rows)
        .map_err(|v| DpoRefusal::from_violation(DpoStage::Base, *v))?;
    let left = side("left", &rule.left)?;
    let iface = side("interface", &rule.interface)?;
    let right = side("right", &rule.right)?;
    for frag in [&left, &right] {
        check_size(frag).map_err(|e| DpoRefusal::Invalid {
            stage: DpoStage::Fragment,
            detail: e.to_string(),
        })?;
        schema
            .validate_rows(frag)
            .map_err(|v| DpoRefusal::from_violation(DpoStage::Fragment, *v))?;
    }
    for (id, shared) in &iface {
        let bad = |reason: &str| DpoRefusal::InvalidInterface {
            id: id.clone(),
            reason: reason.into(),
        };
        let (Some(l), Some(r)) = (left.get(id), right.get(id)) else {
            return Err(bad("interface row missing from left or right"));
        };
        let relation = &schema.relations[&id.relation];
        for arrow in relation.arrows.keys() {
            if !shared.contains_key(arrow) {
                return Err(bad("interface must carry every arrow"));
            }
        }
        for (f, v) in shared {
            if l.get(f) != Some(v) || r.get(f) != Some(v) {
                return Err(bad("interface field differs between left and right"));
            }
            if !relation.attributes.contains_key(f) && !relation.arrows.contains_key(f) {
                return Err(bad("interface field is not a value field"));
            }
        }
        for (arrow, target_rel) in &relation.arrows {
            let target = Id {
                relation: target_rel.clone(),
                key: shared[arrow].clone(),
            };
            if !iface.contains_key(&target) {
                return Err(DpoRefusal::Dangling {
                    stage: DpoStage::Interface,
                    source: id.clone(),
                    arrow: arrow.clone(),
                    target,
                });
            }
        }
    }
    for (id, fields) in &left {
        if rows.get(id) != Some(fields) {
            return Err(DpoRefusal::LeftMismatch(id.clone()));
        }
    }
    for id in right.keys().filter(|i| !iface.contains_key(*i)) {
        if rows.contains_key(id) {
            return Err(DpoRefusal::KeyOccupied(id.clone()));
        }
    }
    // Complement before gluing.
    let mut result: Rows = rows
        .iter()
        .filter(|(id, _)| !left.contains_key(*id) || iface.contains_key(*id))
        .map(|(id, fields)| (id.clone(), fields.clone()))
        .collect();
    schema
        .validate_rows(&result)
        .map_err(|v| DpoRefusal::from_violation(DpoStage::Complement, *v))?;
    // Glue R along K.
    for (id, fields) in &right {
        result.insert(id.clone(), fields.clone());
    }
    check_size(&result).map_err(|e| DpoRefusal::Invalid {
        stage: DpoStage::Glue,
        detail: e.to_string(),
    })?;
    schema
        .validate_rows(&result)
        .map_err(|v| DpoRefusal::from_violation(DpoStage::Glue, *v))?;
    check_scan_footprint(&result, schema).map_err(|e| DpoRefusal::Invalid {
        stage: DpoStage::Glue,
        detail: e.to_string(),
    })?;
    Ok(result)
}

pub(super) fn deleted_ids(r: &Rule2) -> BTreeSet<Id> {
    let k: BTreeSet<&Id> = r.interface.iter().map(|x| &x.id).collect();
    r.left
        .iter()
        .map(|x| &x.id)
        .filter(|i| !k.contains(i))
        .cloned()
        .collect()
}

pub(super) fn read_ids(r: &Rule2) -> BTreeSet<Id> {
    r.left.iter().map(|x| x.id.clone()).collect()
}

pub(super) fn write_ids(r: &Rule2) -> BTreeSet<Id> {
    let k: BTreeSet<&Id> = r.interface.iter().map(|x| &x.id).collect();
    let mut w: BTreeSet<Id> = BTreeSet::new();
    for x in r.left.iter().filter(|x| !k.contains(&x.id)) {
        w.insert(x.id.clone());
    }
    for x in r.right.iter().filter(|x| !k.contains(&x.id)) {
        w.insert(x.id.clone());
    }
    for i in &r.interface {
        let l = r.left.iter().find(|x| x.id == i.id);
        let rr = r.right.iter().find(|x| x.id == i.id);
        if l.map(|x| &x.fields) != rr.map(|x| &x.fields) {
            w.insert(i.id.clone());
        }
    }
    w
}
