//! Template admission (F1 `check_template`) and instantiation into concrete
//! [`Rule2`] values (F1 `instantiate`).

use std::collections::{BTreeMap, BTreeSet};

use super::super::transition_contract::{
    doc_digest, template_fresh_key, Engine, FreshKeyPreimage, Id, InputError, KeyExpr, Limit,
    Match, MatchResult, Matches, Meter, Query, Refusal, Require, Row, Rule2, Run, Scoped,
    Selection, Sort, Template, Term, Value, D,
};
use super::super::transition_preview::{RowId, Rows};
use super::dpo::{apply_rule2, DpoRefusal, DpoStage};
use super::match_search::{find, ground_id, verify_match, Instance};
use super::pattern::{
    normalize_pattern, pattern_profile, pattern_size, stop, Catalogue, CheckedPattern,
};

/// A checked template bound to one catalogue.
#[derive(Clone, Debug)]
pub struct CheckedTemplate {
    catalogue: Catalogue,
    template: Template,
    left: CheckedPattern,
    digest: D,
}

impl CheckedTemplate {
    pub fn template(&self) -> &Template {
        &self.template
    }
    pub fn left(&self) -> &CheckedPattern {
        &self.left
    }
    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }
    /// `Doc` digest of the normalized template (the fresh-key `template`).
    pub fn digest(&self) -> D {
        self.digest
    }
}

/// Canonical bytes of one alias group: a JSON array of its labels sorted by
/// each label's canonical JSON bytes.
fn group_bytes(g: &BTreeSet<String>) -> Vec<u8> {
    let mut items: Vec<Vec<u8>> = g
        .iter()
        .map(|s| serde_json::to_vec(s).unwrap_or_default())
        .collect();
    items.sort();
    let mut out = vec![b'['];
    for (i, it) in items.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(it);
    }
    out.push(b']');
    out
}

/// F1 `check_template`.
pub fn check_template(
    s: &Catalogue,
    t: Template,
    m: &mut Meter,
) -> Result<Run<CheckedTemplate>, InputError> {
    pattern_profile(&t.left, "$.left")?;
    let size = pattern_size(&t.left)
        + t.keep.len()
        + t.set_attrs.values().map(BTreeMap::len).sum::<usize>()
        + t.add.values().map(|a| 1 + a.fields.len()).sum::<usize>()
        + t.preserved_alias_groups
            .iter()
            .map(BTreeSet::len)
            .sum::<usize>();
    if let Err(limit) = m.charge(Limit::Work, size as u64) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    let left = normalize_pattern(s, &t.left, "$.left")?;
    let labels: BTreeSet<&String> = left.rows.keys().collect();
    let rel_of = |l: &str| left.rows[l].relation.clone();

    for l in &t.keep {
        if !labels.contains(l) {
            return Err(InputError::new(
                "$.keep",
                format!("`{l}` is not a row label of the left pattern"),
            ));
        }
    }

    // Updates: only attributes of kept rows.
    for (label, fields) in &t.set_attrs {
        let p = format!("$.set_attrs.{label}");
        if !t.keep.contains(label) {
            return Err(InputError::new(
                p,
                "only a kept row can be updated (unknown label or deleted row)",
            ));
        }
        if fields.is_empty() {
            return Err(InputError::new(p, "empty update"));
        }
        let rel = rel_of(label);
        let sig = s.value_fields(&rel).unwrap_or_default();
        for (f, term) in fields {
            let fp = format!("{p}.{f}");
            let want = sig
                .get(f)
                .ok_or_else(|| InputError::new(&fp, "not a value field of the relation"))?;
            if s.is_arrow(&rel, f) {
                return Err(InputError::new(
                    fp,
                    "arrows are part of the interface and cannot be rewritten by set_attrs",
                ));
            }
            let got = body_term_sort(s, &left.vars, &BTreeMap::new(), &fp, term)?;
            if &got != want {
                return Err(InputError::new(fp, "term sort differs from the attribute"));
            }
        }
    }

    // Adds and fresh slots.
    let mut slots: BTreeMap<String, String> = BTreeMap::new();
    for (label, row) in &t.add {
        let p = format!("$.add.{label}");
        if label.is_empty() || label.starts_with(super::pattern::RESERVED_PREFIX) {
            return Err(InputError::new(p, "invalid added-row name"));
        }
        if !s.has_relation(&row.relation) {
            return Err(InputError::new(
                format!("{p}.relation"),
                format!("unknown relation `{}`", row.relation),
            ));
        }
        if let KeyExpr::Fresh { slot } = &row.key {
            let sp = format!("{p}.key.slot");
            if slot.is_empty() || slot.starts_with(super::pattern::RESERVED_PREFIX) {
                return Err(InputError::new(sp, "invalid fresh slot name"));
            }
            if left.vars.contains_key(slot) {
                return Err(InputError::new(
                    sp,
                    "fresh slot collides with a body variable",
                ));
            }
            if slots.insert(slot.clone(), row.relation.clone()).is_some() {
                return Err(InputError::new(sp, "fresh slot declared more than once"));
            }
        }
    }
    for (label, row) in &t.add {
        let p = format!("$.add.{label}");
        if let KeyExpr::Term(k) = &row.key {
            let kp = format!("{p}.key");
            if let Term::Var(v) = k {
                if slots.contains_key(v) {
                    return Err(InputError::new(
                        kp,
                        "a fresh slot may only be used in field expressions",
                    ));
                }
            }
            let ks = body_term_sort(s, &left.vars, &BTreeMap::new(), &kp, k)?;
            if ks != s.key_sort(&row.relation) {
                return Err(InputError::new(
                    kp,
                    "key term sort differs from the relation key",
                ));
            }
        }
        let sig = s.value_fields(&row.relation).unwrap_or_default();
        if let Some(extra) = row.fields.keys().find(|f| !sig.contains_key(*f)) {
            return Err(InputError::new(
                format!("{p}.fields.{extra}"),
                "not a value field of the relation",
            ));
        }
        for f in sig.keys() {
            if !row.fields.contains_key(f) {
                return Err(InputError::new(
                    format!("{p}.fields.{f}"),
                    "missing head field: supply a term or an existential slot",
                ));
            }
        }
        for (f, term) in &row.fields {
            let fp = format!("{p}.fields.{f}");
            let got = body_term_sort(s, &left.vars, &slots_sorts(&slots), &fp, term)?;
            if got != sig[f] {
                return Err(InputError::new(fp, "term sort differs from the field"));
            }
        }
    }

    // Alias groups.
    let mut seen_labels: BTreeSet<&String> = BTreeSet::new();
    let mut seen_groups: BTreeSet<Vec<u8>> = BTreeSet::new();
    for (i, g) in t.preserved_alias_groups.iter().enumerate() {
        let p = format!("$.preserved_alias_groups[{i}]");
        if g.len() < 2 {
            return Err(InputError::new(
                p,
                "an alias group needs at least two labels",
            ));
        }
        if !seen_groups.insert(group_bytes(g)) {
            return Err(InputError::new(p, "duplicate alias group"));
        }
        let mut rel: Option<String> = None;
        for l in g {
            if !labels.contains(l) {
                return Err(InputError::new(p, format!("`{l}` is not a left row label")));
            }
            if !seen_labels.insert(l) {
                return Err(InputError::new(p, format!("`{l}` is in two alias groups")));
            }
            if !t.keep.contains(l) || t.set_attrs.contains_key(l) {
                return Err(InputError::new(
                    p,
                    format!("`{l}` must be preserved and unmodified"),
                ));
            }
            let r = rel_of(l);
            if rel.get_or_insert_with(|| r.clone()) != &r {
                return Err(InputError::new(p, "alias group spans two relations"));
            }
        }
    }
    let mut groups = t.preserved_alias_groups.clone();
    groups.sort_by_key(group_bytes);

    let template = Template {
        left: left.clone(),
        keep: t.keep,
        set_attrs: t.set_attrs,
        add: t.add,
        preserved_alias_groups: groups,
    };
    let digest = doc_digest(&template)?;
    let left_checked = match super::pattern::check_pattern(s, left, &mut Meter::new(unbounded()))? {
        Run::Finished(c) => c,
        Run::Unfinished(st) => return Ok(Run::Unfinished(st)),
    };
    Ok(Run::Finished(CheckedTemplate {
        catalogue: s.clone(),
        template,
        left: left_checked,
        digest,
    }))
}

fn unbounded() -> super::super::transition_contract::MeterLimits {
    super::super::transition_contract::MeterLimits {
        work: u64::MAX,
        bytes: u64::MAX,
        firings: u64::MAX,
        unions: u64::MAX,
        rows: u64::MAX,
        nulls: u64::MAX,
        depth: u32::MAX,
        matches: u64::MAX,
        attempts: u64::MAX,
    }
}

fn slots_sorts(slots: &BTreeMap<String, String>) -> BTreeMap<String, Sort> {
    slots
        .iter()
        .map(|(s, r)| {
            (
                s.clone(),
                Sort::Key {
                    relation: r.clone(),
                },
            )
        })
        .collect()
}

fn body_term_sort(
    cat: &Catalogue,
    vars: &BTreeMap<String, Sort>,
    slots: &BTreeMap<String, Sort>,
    path: &str,
    t: &Term,
) -> Result<Sort, InputError> {
    match t {
        Term::Var(v) => vars
            .get(v)
            .or_else(|| slots.get(v))
            .cloned()
            .ok_or_else(|| InputError::new(path, format!("undeclared variable `{v}`"))),
        Term::Const(c) => {
            super::super::transition_contract::Const::new(c.sort.clone(), c.text.clone())
                .map_err(|e| InputError::new(path, format!("invalid constant: {e}")))?;
            if !cat.sort_exists(&c.sort) {
                return Err(InputError::new(
                    path,
                    "constant sort names an unknown relation",
                ));
            }
            Ok(c.sort.clone())
        }
    }
}

// ---------------------------------------------------------------------------
// Instantiate
// ---------------------------------------------------------------------------

/// `brix.world.match@1` identity of a match (the `Selection::Explicit` ID).
pub fn match_id(m: &Match) -> Result<D, InputError> {
    doc_digest(m)
}

fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::Const(c) => Some(c.text.clone()),
        Value::Null(_) => None,
    }
}

struct Ctx<'a> {
    ct: &'a CheckedTemplate,
    rows: &'a Rows,
    base: super::super::transition_contract::Pin,
}

fn dangling(source: &Id, arrow: &str, target: &Id) -> DpoRefusal {
    DpoRefusal::Dangling {
        stage: DpoStage::Closure,
        source: source.clone(),
        arrow: arrow.to_string(),
        target: target.clone(),
    }
}

fn row_id_of(rk: &super::super::transition_contract::RowKey) -> Result<Id, DpoRefusal> {
    ground_id(rk).ok_or_else(|| DpoRefusal::MatchInvalid("a matched row has a null key".into()))
}

/// Build the concrete rule for one match; see module docs for the DPO
/// construction. Returns the rule and the resulting rows after applying it.
fn build_rule(ctx: &Ctx<'_>, mt: &Match) -> Result<(Rule2, Rows), DpoRefusal> {
    let t = ctx.ct.template();
    let cat = ctx.ct.catalogue();
    let schema = cat.schema();
    let left_atoms = &t.left.rows;

    // Fibers of the matched labels.
    let mut label_id: BTreeMap<&String, Id> = BTreeMap::new();
    let mut fibers: BTreeMap<Id, BTreeSet<String>> = BTreeMap::new();
    for label in left_atoms.keys() {
        let rk = mt
            .rows
            .get(label)
            .ok_or_else(|| DpoRefusal::MatchInvalid(format!("match lacks label `{label}`")))?;
        let id = row_id_of(rk)?;
        fibers.entry(id.clone()).or_default().insert(label.clone());
        label_id.insert(label, id);
    }
    let mut deleted: BTreeSet<Id> = BTreeSet::new();
    let mut kept: BTreeSet<Id> = BTreeSet::new();
    for (label, id) in &label_id {
        if t.keep.contains(*label) {
            kept.insert(id.clone());
        } else {
            deleted.insert(id.clone());
        }
    }
    for (id, labels) in &fibers {
        if labels.len() < 2 {
            continue;
        }
        let declared = t.preserved_alias_groups.iter().any(|g| g == labels);
        let reason = if deleted.contains(id) && kept.contains(id) {
            Some("a deleted alias cannot collapse into the interface")
        } else if !declared {
            Some("alias fiber is not a declared preserved group")
        } else if labels.iter().any(|l| {
            let atom = &left_atoms[l];
            cat.value_fields(&atom.relation)
                .is_none_or(|sig| sig.keys().any(|f| !atom.fields.contains_key(f)))
        }) {
            Some("aliased labels are not fully specified")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(DpoRefusal::Identification {
                reason: reason.into(),
                rows: BTreeSet::from([id.clone()]),
            });
        }
    }

    // L: the matched rows.
    let mut left: BTreeMap<Id, BTreeMap<String, String>> = BTreeMap::new();
    for id in fibers.keys() {
        let fields = ctx
            .rows
            .get(id)
            .ok_or_else(|| DpoRefusal::LeftMismatch(id.clone()))?;
        left.insert(id.clone(), fields.clone());
    }
    // K and R for kept rows (with attribute updates).
    let mut iface: BTreeMap<Id, BTreeMap<String, String>> = BTreeMap::new();
    let mut right: BTreeMap<Id, BTreeMap<String, String>> = BTreeMap::new();
    for (label, id) in &label_id {
        if !t.keep.contains(*label) {
            continue;
        }
        let mut full = left[id].clone();
        let mut shared = full.clone();
        if let Some(upd) = t.set_attrs.get(*label) {
            for (f, term) in upd {
                let v = eval_term(term, &mt.bindings, &BTreeMap::new())?;
                full.insert(f.clone(), v);
                shared.remove(f);
            }
        }
        iface.insert(id.clone(), shared);
        right.insert(id.clone(), full);
    }

    // Added rows; fresh keys derive from (base, match, relation, slot, template).
    let mut fresh: BTreeMap<String, String> = BTreeMap::new();
    for row in t.add.values() {
        if let KeyExpr::Fresh { slot } = &row.key {
            let key = template_fresh_key(&FreshKeyPreimage {
                base: ctx.base,
                binding: mt.clone(),
                relation: row.relation.clone(),
                slot: slot.clone(),
                template: ctx.ct.digest(),
            })
            .map_err(DpoRefusal::Input)?;
            fresh.insert(slot.clone(), key);
        }
    }
    let mut added: BTreeMap<Id, BTreeMap<String, String>> = BTreeMap::new();
    for row in t.add.values() {
        let key = match &row.key {
            KeyExpr::Fresh { slot } => fresh[slot].clone(),
            KeyExpr::Term(k) => eval_term(k, &mt.bindings, &fresh)?,
        };
        let id = RowId {
            relation: row.relation.clone(),
            key,
        };
        let mut fields = BTreeMap::new();
        for (f, term) in &row.fields {
            fields.insert(f.clone(), eval_term(term, &mt.bindings, &fresh)?);
        }
        if ctx.rows.contains_key(&id) {
            return Err(DpoRefusal::KeyOccupied(id));
        }
        if left.contains_key(&id) || added.insert(id.clone(), fields).is_some() {
            return Err(DpoRefusal::DuplicateId { side: "right", id });
        }
    }
    for (id, f) in &added {
        right.insert(id.clone(), f.clone());
    }

    // Context closure: preserved on both sides, never resurrecting a victim.
    let mut context: BTreeMap<Id, BTreeMap<String, String>> = BTreeMap::new();
    let mut work: Vec<(Id, BTreeMap<String, String>, bool)> = Vec::new();
    // (row, fields, source-survives)
    for (id, f) in &left {
        work.push((id.clone(), f.clone(), kept.contains(id)));
    }
    for (id, f) in &added {
        work.push((id.clone(), f.clone(), true));
    }
    while let Some((src, fields, survives)) = work.pop() {
        let Some(rel) = schema.relations.get(&src.relation) else {
            return Err(DpoRefusal::MatchInvalid("unknown relation".into()));
        };
        for (arrow, target_rel) in &rel.arrows {
            let Some(key) = fields.get(arrow) else {
                continue;
            };
            let target = RowId {
                relation: target_rel.clone(),
                key: key.clone(),
            };
            if deleted.contains(&target) {
                if survives {
                    return Err(dangling(&src, arrow, &target));
                }
                continue;
            }
            if left.contains_key(&target) || added.contains_key(&target) {
                continue;
            }
            if context.contains_key(&target) {
                continue;
            }
            if let Some(tf) = ctx.rows.get(&target) {
                context.insert(target.clone(), tf.clone());
                work.push((target, tf.clone(), true));
            }
            // A target missing everywhere is reported by fragment validation.
        }
    }
    // A closure row that points at a deleted row is a dangling refusal even
    // when reached from a deleted source: it stays on both sides.
    for (id, f) in &context {
        let rel = &schema.relations[&id.relation];
        for (arrow, target_rel) in &rel.arrows {
            if let Some(key) = f.get(arrow) {
                let target = RowId {
                    relation: target_rel.clone(),
                    key: key.clone(),
                };
                if deleted.contains(&target) {
                    return Err(dangling(id, arrow, &target));
                }
            }
        }
    }
    for (id, f) in &context {
        left.insert(id.clone(), f.clone());
        iface.insert(id.clone(), f.clone());
        right.insert(id.clone(), f.clone());
    }

    let rows_of = |m: &BTreeMap<Id, BTreeMap<String, String>>| -> Vec<Row> {
        m.iter()
            .map(|(id, f)| Row {
                id: id.clone(),
                fields: f.clone(),
            })
            .collect()
    };
    let rule = Rule2 {
        left: rows_of(&left),
        interface: rows_of(&iface),
        right: rows_of(&right),
    };
    // Full concrete DPO check (fragments, interface, complement, gluing,
    // equations) at the base rows.
    let next = apply_rule2(schema, ctx.rows, &rule)?;
    Ok((rule, next))
}

fn eval_term(
    t: &Term,
    bindings: &BTreeMap<String, Value>,
    fresh: &BTreeMap<String, String>,
) -> Result<String, DpoRefusal> {
    match t {
        Term::Const(c) => Ok(c.text.clone()),
        Term::Var(v) => {
            if let Some(b) = bindings.get(v) {
                return value_text(b).ok_or_else(|| {
                    DpoRefusal::MatchInvalid(format!("variable `{v}` is bound to a null"))
                });
            }
            fresh
                .get(v)
                .cloned()
                .ok_or_else(|| DpoRefusal::MatchInvalid(format!("unbound variable `{v}`")))
        }
    }
}

/// F1 `instantiate` (with the AR-3 `q` argument). The refusal reason is
/// carried by [`instantiate_detailed`]; this form maps it to the F2
/// `Refusal` with the implicated rows.
pub fn instantiate(
    at: &Scoped,
    rows: &Rows,
    t: &CheckedTemplate,
    q: &Query,
    sel: &Selection,
    found: &MatchResult,
    m: &mut Meter,
) -> Result<Run<Vec<Rule2>>, Box<Refusal>> {
    use super::super::transition_contract::FailureKind;
    instantiate_detailed(at, rows, t, q, sel, found, m).map_err(|error| {
        let kind = match error {
            DpoRefusal::Interrupted => FailureKind::Inconclusive,
            DpoRefusal::KeyOccupied(_) => FailureKind::KeyConflict,
            DpoRefusal::Input(_)
            | DpoRefusal::SelectionMismatch(_)
            | DpoRefusal::MatchInvalid(_) => FailureKind::Invalid,
            _ => FailureKind::Structural,
        };
        let mut refusal = Refusal::before_apply(kind, format!("{error:?}"));
        refusal.rows = error.rows();
        refusal
    })
}

/// `instantiate` with a typed refusal. It re-enumerates the match set on
/// `rows` and requires `found` to equal it, so a forged or stale proposal
/// can never authorize an expansion. NoMatch under `ForEach` gives an empty
/// expansion; under `Unique`/`Explicit` it is a refusal.
pub fn instantiate_detailed(
    at: &Scoped,
    rows: &Rows,
    t: &CheckedTemplate,
    q: &Query,
    sel: &Selection,
    found: &MatchResult,
    m: &mut Meter,
) -> Result<Run<Vec<Rule2>>, DpoRefusal> {
    let cat = t.catalogue();
    if cat.digest() != at.ids.schema {
        return Err(DpoRefusal::Input(InputError::new(
            "$.template",
            "template was checked against a different catalogue than the scope",
        )));
    }
    let outcome = match &found.result {
        Run::Finished(o) => o,
        Run::Unfinished(st) => return Ok(Run::Unfinished(st.clone())),
    };
    // Selection/outcome compatibility (AR-3).
    let selected: Vec<Match> = match (sel, outcome) {
        (_, Matches::Ambiguous { .. }) => return Err(DpoRefusal::Interrupted),
        (Selection::Unique, Matches::Exhaustive(v))
            if q.require == Require::Unique && v.len() == 1 =>
        {
            v.clone()
        }
        (Selection::ForEach, Matches::Exhaustive(v)) if q.require == Require::All => {
            if v.windows(2).any(|w| w[0] >= w[1]) {
                return Err(DpoRefusal::SelectionMismatch(
                    "for_each list is not strictly ascending in F1 order".into(),
                ));
            }
            v.clone()
        }
        (Selection::ForEach, Matches::NoMatch) if q.require == Require::All => Vec::new(),
        (Selection::Explicit(d), Matches::Exhaustive(v)) if q.require == Require::All => {
            let mut hit = Vec::new();
            for x in v {
                if match_id(x).map_err(DpoRefusal::Input)? == *d {
                    hit.push(x.clone());
                }
            }
            if hit.len() != 1 {
                return Err(DpoRefusal::SelectionMismatch(
                    "explicit selector names no unique member of the match set".into(),
                ));
            }
            hit
        }
        _ => {
            return Err(DpoRefusal::SelectionMismatch(
                "selection is incompatible with the query requirement or outcome".into(),
            ))
        }
    };
    if let Err(limit) = m.charge(Limit::Work, 1 + rows.len() as u64) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    let inst = Instance::from_rows(cat, rows).map_err(DpoRefusal::Input)?;
    for mt in &selected {
        verify_match(&inst, t.left(), q, mt).map_err(DpoRefusal::MatchInvalid)?;
    }
    // Independent re-enumeration on the exact rows.
    let again = find(&inst, t.left(), q, Engine::Indexed, m).map_err(DpoRefusal::Input)?;
    match again.result {
        Run::Unfinished(st) => return Ok(Run::Unfinished(st)),
        Run::Finished(o) => {
            if &o != outcome {
                return Err(DpoRefusal::SelectionMismatch(
                    "proposal differs from re-enumeration on the pinned rows".into(),
                ));
            }
        }
    }
    cat.schema()
        .validate_rows(rows)
        .map_err(|v| DpoRefusal::from_violation(DpoStage::Base, *v))?;
    let mut cursor = rows.clone();
    let mut out = Vec::new();
    for mt in &selected {
        if let Err(limit) = m.charge(Limit::Work, 1 + cursor.len() as u64) {
            return Ok(Run::Unfinished(stop(limit, Vec::new())));
        }
        if let Err(limit) = m.charge(Limit::Firings, 1) {
            return Ok(Run::Unfinished(stop(limit, Vec::new())));
        }
        let current = Instance::from_rows(cat, &cursor).map_err(DpoRefusal::Input)?;
        verify_match(&current, t.left(), q, mt).map_err(DpoRefusal::MatchInvalid)?;
        let ctx = Ctx {
            ct: t,
            rows: &cursor,
            base: at.at.pin,
        };
        let (rule, next) = build_rule(&ctx, mt)?;
        cursor = next;
        out.push(rule);
    }
    Ok(Run::Finished(out))
}
