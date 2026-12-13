//! The pure row fragment of DPO: concrete [`Rule2`] application with the
//! complement, gluing, dangling and identification checks, and sequential
//! independence.

use std::collections::{BTreeMap, BTreeSet};

use super::super::transition_contract::{
    Id, Indep, InputError, Limit, Meter, OrderMode, Pin, Refusal, Rule2, Run,
};
use super::super::transition_preview::{
    check_gates, check_scan_footprint, check_size, PreviewError, Rows, Schema, Violation,
};
use super::match_search::PinnedStore;
use super::pattern::stop;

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
    fn rows(&self) -> BTreeSet<Id> {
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

fn deleted_ids(r: &Rule2) -> BTreeSet<Id> {
    let k: BTreeSet<&Id> = r.interface.iter().map(|x| &x.id).collect();
    r.left
        .iter()
        .map(|x| &x.id)
        .filter(|i| !k.contains(i))
        .cloned()
        .collect()
}

fn read_ids(r: &Rule2) -> BTreeSet<Id> {
    r.left.iter().map(|x| x.id.clone()).collect()
}

fn write_ids(r: &Rule2) -> BTreeSet<Id> {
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

fn conflict(reason: &str, rows: BTreeSet<Id>) -> Indep {
    Indep::Conflict {
        reason: reason.into(),
        rows,
    }
}

fn swap_reason(
    err: &DpoRefusal,
    freed_by_other: &BTreeSet<Id>,
    default: &'static str,
) -> &'static str {
    match err {
        DpoRefusal::KeyOccupied(id) if freed_by_other.contains(id) => "freed_key_reuse",
        _ => default,
    }
}

fn gate_conflict_rows(err: &PreviewError, rule: &Rule2) -> BTreeSet<Id> {
    if let PreviewError::Blocked(v) = err {
        if let Violation::GateDenied { row: Some(id), .. } = v.as_ref() {
            return BTreeSet::from([id.clone()]);
        }
    }
    write_ids(rule)
}

/// Pure independence check on ground rows.
///
/// `Sequential`: `a` then `b` must apply, the swapped order `b` then `a` must
/// also apply, and both orders must reach identical rows. A key freed by one
/// rule and reused by the other fails the swap and is reported as
/// `freed_key_reuse` (A-1). `Parallel` additionally requires both rules to
/// apply at the base and their write footprints to be disjoint from the
/// other's reads and writes.
// CONTRACT-QUESTION: F1 gives `OrderMode` without defining Parallel versus
// Sequential beyond C-3's "both concrete orders, equal final rows". Chosen:
// Sequential = both orders valid + equal; Parallel = Sequential + both
// applicable at the base + disjoint write footprints.
pub fn independent_rows(
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
) -> Indep {
    independent_rows_metered(schema, rows, a, b, mode, None)
        .expect("unmetered independence cannot exhaust a limit")
}

fn independent_rows_metered(
    schema: &Schema,
    rows: &Rows,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    mut meter: Option<&mut Meter>,
) -> Result<Indep, Limit> {
    let mut leases = Vec::new();
    macro_rules! apply {
        ($base:expr, $rule:expr) => {{
            if let Some(m) = meter.as_deref_mut() {
                let deleted = deleted_ids($rule);
                let added: BTreeSet<_> = $rule.right.iter().map(|r| r.id.clone()).collect();
                let remaining = $base.keys().filter(|id| !deleted.contains(*id)).count();
                let new = added
                    .iter()
                    .filter(|id| !$base.contains_key(*id) || deleted.contains(*id))
                    .count();
                leases.push(m.reserve(Limit::Rows, remaining.saturating_add(new) as u64)?);
            }
            apply_rule2(schema, $base, $rule)
        }};
    }
    let freed_a = deleted_ids(a);
    let freed_b = deleted_ids(b);
    let r1 = match apply!(rows, a) {
        Ok(r) => r,
        Err(e) => return Ok(conflict("first_not_applicable", e.rows())),
    };
    if let Err(e) = check_gates(schema, rows, &r1) {
        return Ok(conflict("first_gate_failed", gate_conflict_rows(&e, a)));
    }
    let ab = match apply!(&r1, b) {
        Ok(r) => r,
        Err(e) => {
            let reason = swap_reason(&e, &freed_a, "second_not_applicable_after_first");
            return Ok(conflict(reason, e.rows()));
        }
    };
    if let Err(e) = check_gates(schema, &r1, &ab) {
        return Ok(conflict(
            "second_gate_failed_after_first",
            gate_conflict_rows(&e, b),
        ));
    }
    let s1 = match apply!(rows, b) {
        Ok(r) => r,
        Err(e) => {
            // `b` alone cannot run at the base: its swap needs `a` first.
            let mut ids = e.rows();
            ids.extend(freed_a.iter().cloned());
            let reason = swap_reason(&e, &freed_a, "swap_not_applicable");
            return Ok(conflict(reason, ids));
        }
    };
    if let Err(e) = check_gates(schema, rows, &s1) {
        return Ok(conflict(
            "swap_first_gate_failed",
            gate_conflict_rows(&e, b),
        ));
    }
    let ba = match apply!(&s1, a) {
        Ok(r) => r,
        Err(e) => {
            let reason = swap_reason(&e, &freed_b, "swap_not_applicable");
            return Ok(conflict(reason, e.rows()));
        }
    };
    if let Err(e) = check_gates(schema, &s1, &ba) {
        return Ok(conflict(
            "swap_second_gate_failed",
            gate_conflict_rows(&e, a),
        ));
    }
    if ab != ba {
        let ids: BTreeSet<Id> = ab
            .keys()
            .chain(ba.keys())
            .filter(|i| ab.get(*i) != ba.get(*i))
            .cloned()
            .collect();
        return Ok(conflict("order_dependent", ids));
    }
    if mode == OrderMode::Parallel {
        let (wa, wb) = (write_ids(a), write_ids(b));
        let (ra, rb) = (read_ids(a), read_ids(b));
        let mut overlap: BTreeSet<Id> = BTreeSet::new();
        overlap.extend(wa.intersection(&wb).cloned());
        overlap.extend(wa.intersection(&rb).cloned());
        overlap.extend(wb.intersection(&ra).cloned());
        if !overlap.is_empty() {
            return Ok(conflict("write_overlap", overlap));
        }
    }
    Ok(Indep::Confirmed)
}

/// F1 `independent`: resolve the rows at `base` through the pinned store
/// (charging `Rows`/`Work` before the scan) and classify.
pub fn independent(
    p: &PinnedStore,
    base: Pin,
    a: &Rule2,
    b: &Rule2,
    mode: OrderMode,
    m: &mut Meter,
) -> Result<Run<Indep>, Refusal> {
    let (rows, _lease) = match p.rows_at(&base, m) {
        Err(_) => return Err(Refusal::default()),
        Ok(Err(limit)) => return Ok(Run::Unfinished(stop(limit, Vec::new()))),
        Ok(Ok(r)) => r,
    };
    // Four applications, each linear in the rows and rule sizes.
    let cost = 4
        * (1 + rows.len() as u64
            + (a.left.len() + a.right.len() + b.left.len() + b.right.len()) as u64);
    if let Err(limit) = m.charge(Limit::Work, cost) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    match independent_rows_metered(p.catalogue().schema(), &rows, a, b, mode, Some(m)) {
        Ok(result) => Ok(Run::Finished(result)),
        Err(limit) => Ok(Run::Unfinished(stop(limit, Vec::new()))),
    }
}
