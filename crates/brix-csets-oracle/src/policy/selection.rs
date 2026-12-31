//! Independent expansion of selection-guarded templates.
//! Any unsupported template is refused, never approximated.
use super::{invalid, term_sort, Admitted};
use crate::dpo::{apply, GRows};
use crate::goal::typed_instance;
use crate::json::OErr;
use crate::matcher::{all_matches_work, Work};
use crate::model::{
    doc_digest, enc_match, fresh_key, KeyExpr, Pin, Require, Row, Rule2, Selection, Sort, Term,
    Value, F_MATCH,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn valid_template(
    catalogue: &super::Catalogue,
    schema: &crate::gate::GSchema,
    t: &crate::model::Template,
) -> bool {
    if t.keep.iter().any(|label| !t.left.rows.contains_key(label))
        || t.set_attrs.keys().any(|label| !t.keep.contains(label))
    {
        return false;
    }
    let mut group_labels = BTreeSet::new();
    for group in &t.preserved_alias_groups {
        if group.len() < 2 {
            return false;
        }
        let mut relation = None;
        for label in group {
            let Some(atom) = t.left.rows.get(label) else {
                return false;
            };
            if !group_labels.insert(label)
                || !t.keep.contains(label)
                || t.set_attrs.contains_key(label)
                || relation.is_some_and(|r| r != atom.relation)
            {
                return false;
            }
            relation = Some(atom.relation.as_str());
        }
    }
    if t.left
        .rows
        .values()
        .any(|atom| !catalogue.relations.contains_key(&atom.relation))
        || t.add
            .values()
            .any(|r| !catalogue.relations.contains_key(&r.relation))
    {
        return false;
    }
    let body_sort = |term: &Term| term_sort(&t.left.vars, term).ok();
    for (label, fields) in &t.set_attrs {
        if fields.is_empty() {
            return false;
        }
        let rel = &catalogue.relations[&t.left.rows[label].relation];
        for (field, term) in fields {
            if !rel.attributes.contains_key(field) {
                return false;
            }
            if body_sort(term) != Some(schema.field_sort(&t.left.rows[label].relation, field)) {
                return false;
            }
        }
    }
    let mut slots = BTreeMap::new();
    for row in t.add.values() {
        if let KeyExpr::Fresh(slot) = &row.key {
            if slot.is_empty()
                || slot.starts_with('~')
                || t.left.vars.contains_key(slot)
                || slots
                    .insert(slot.clone(), Sort::Key(row.relation.clone()))
                    .is_some()
            {
                return false;
            }
        }
    }
    for (label, row) in &t.add {
        if label.is_empty() || label.starts_with('~') {
            return false;
        }
        let rel = &catalogue.relations[&row.relation];
        if matches!(&row.key, KeyExpr::Term(key) if body_sort(key) != Some(Sort::Key(row.relation.clone())))
            || row.fields.len() != rel.attributes.len() + rel.arrows.len()
        {
            return false;
        }
        for (field, term) in &row.fields {
            if !rel.attributes.contains_key(field) && !rel.arrows.contains_key(field) {
                return false;
            }
            let sort = match term {
                Term::Var(v) => slots.get(v).cloned().or_else(|| body_sort(term)),
                _ => body_sort(term),
            };
            if sort != Some(schema.field_sort(&row.relation, field)) {
                return false;
            }
        }
    }
    true
}

/// What is known about the revision a unit is applied to.
#[derive(Clone, Copy)]
pub(crate) enum UnitParent<'a> {
    /// The exact published revision.
    Pinned(&'a Pin),
    /// A published revision the caller did not name.
    Unnamed,
    /// The result of an earlier planned unit: its revision does not exist yet.
    Simulated,
}

impl Admitted {
    pub(crate) fn check_ordered_unit(
        &self,
        staged: (&GRows, &[GRows], &[Rule2]),
        base: UnitParent<'_>,
        issuing: bool,
        work: &mut Work,
    ) -> Result<bool, OErr> {
        let (parent, results, steps) = staged;
        if !self.check_selection(parent, results, steps, base, work)? {
            return Ok(false);
        }
        self.check_unit_impl(parent, results, issuing, work, true)
    }

    fn check_selection(
        &self,
        parent: &GRows,
        results: &[GRows],
        steps: &[Rule2],
        base: UnitParent<'_>,
        work: &mut Work,
    ) -> Result<bool, OErr> {
        let Some(last) = results.last() else {
            return Ok(false);
        };
        if results.len() != steps.len() {
            return Ok(false);
        }
        let mut touched = BTreeSet::new();
        for (before, after) in std::iter::once(parent)
            .chain(results)
            .zip(results)
            .chain(std::iter::once((parent, last)))
        {
            for id in before
                .keys()
                .chain(after.keys().filter(|id| !before.contains_key(*id)))
            {
                if !work.charge(1) {
                    return Err(invalid("work"));
                }
                let c = match (before.get(id), after.get(id)) {
                    (None, Some(_)) => super::Change::Add,
                    (Some(_), None) => super::Change::Remove,
                    (Some(a), Some(b)) if a != b => super::Change::Update,
                    _ => continue,
                };
                touched.insert((id.0.clone(), c));
            }
        }
        let guards: Vec<_> = self
            .schema
            .policy
            .actions
            .iter()
            .filter(|a| touched.contains(&(a.on.relation.clone(), a.on.change)))
            .filter_map(|a| a.selection_guard.as_ref())
            .collect();
        let Some(guard) = guards.first() else {
            return Ok(true);
        };
        if guards.iter().any(|g| *g != *guard) {
            return Ok(false);
        }
        let Some(t) = self.templates.get(&guard.template.digest) else {
            return Ok(false);
        };
        if !work.charge(
            (t.left.rows.len()
                + t.keep.len()
                + t.set_attrs.values().map(|f| f.len()).sum::<usize>()
                + t.add.values().map(|r| 1 + r.fields.len()).sum::<usize>()) as u64,
        ) {
            return Err(invalid("work"));
        }
        if !valid_template(&self.schema.catalogue, &self.catalogue, t) {
            return Ok(false);
        }
        let scan = |rows: &GRows, work: &mut Work| -> Result<Vec<crate::model::Match>, OErr> {
            if !work.charge(rows.len() as u64) {
                return Err(invalid("work"));
            }
            let inst = typed_instance(&self.catalogue, rows);
            let Some((matches, undecided)) = all_matches_work(&inst, &t.left, &guard.query, work)?
            else {
                return Err(invalid("work"));
            };
            if undecided {
                return Err(invalid("undecided selection"));
            }
            Ok(matches)
        };
        let all = scan(parent, work)?;
        let selected = match (&guard.selection, guard.query.require) {
            (Selection::Unique, Require::Unique) if all.len() == 1 => all,
            (Selection::ForEach, Require::All) => all,
            (Selection::Explicit(id), Require::All) => {
                let hits: Vec<_> = all
                    .into_iter()
                    .filter(|m| &doc_digest(F_MATCH, &enc_match(m)) == id)
                    .collect();
                if hits.len() != 1 {
                    return Ok(false);
                }
                hits
            }
            _ => return Ok(false),
        };
        if selected.len() != steps.len() {
            return Ok(false);
        }
        let mut current = parent.clone();
        for (i, m) in selected.iter().enumerate() {
            if !scan(&current, work)?.contains(m) {
                return Ok(false);
            }
            let mut left = BTreeMap::new();
            let mut interface = BTreeMap::new();
            let mut right = BTreeMap::new();
            let mut fibers: BTreeMap<(String, String), BTreeSet<&String>> = BTreeMap::new();
            for (label, row) in &m.rows {
                let Value::Const(key) = &row.key else {
                    return Ok(false);
                };
                fibers
                    .entry((row.relation.clone(), key.text.clone()))
                    .or_default()
                    .insert(label);
            }
            for labels in fibers.values().filter(|labels| labels.len() > 1) {
                if !t
                    .preserved_alias_groups
                    .iter()
                    .any(|g| g.len() == labels.len() && g.iter().all(|l| labels.contains(l)))
                {
                    return Ok(false);
                }
                for label in labels {
                    let atom = &t.left.rows[*label];
                    let Some(rel) = self.schema.catalogue.relations.get(&atom.relation) else {
                        return Ok(false);
                    };
                    if rel
                        .attributes
                        .keys()
                        .chain(rel.arrows.keys())
                        .any(|f| !atom.fields.contains_key(f))
                    {
                        return Ok(false);
                    }
                }
            }
            let mut fresh = BTreeMap::new();
            for row in t.add.values() {
                if let KeyExpr::Fresh(slot) = &row.key {
                    let base = match base {
                        UnitParent::Pinned(pin) => pin,
                        // A fresh key hashes the revision it is created at, so
                        // no ground plan can contain one for a later unit
                        // (AR-14). This schedule is out; another may do, and
                        // the unit can be planned once its parent exists.
                        UnitParent::Simulated => return Ok(false),
                        UnitParent::Unnamed => {
                            return Err(invalid("fresh key requires the exact unit parent pin"))
                        }
                    };
                    fresh.insert(
                        slot.clone(),
                        fresh_key(base, m, &row.relation, slot, &guard.template.digest),
                    );
                }
            }
            let value = |term: &Term| -> Option<String> {
                match term {
                    Term::Const(c) => Some(c.text.clone()),
                    Term::Var(v) => match m.bindings.get(v) {
                        Some(Value::Const(c)) => Some(c.text.clone()),
                        Some(Value::Null(_)) => None,
                        None => fresh.get(v).cloned(),
                    },
                }
            };
            for (label, row) in &m.rows {
                let Value::Const(key) = &row.key else {
                    return Ok(false);
                };
                let id = (row.relation.clone(), key.text.clone());
                let Some(fields) = current.get(&id) else {
                    return Ok(false);
                };
                left.insert(id.clone(), fields.clone());
                if t.keep.contains(label) {
                    let mut shared = fields.clone();
                    let mut full = fields.clone();
                    if let Some(updates) = t.set_attrs.get(label) {
                        for (f, term) in updates {
                            let Some(v) = value(term) else {
                                return Ok(false);
                            };
                            shared.remove(f);
                            full.insert(f.clone(), v);
                        }
                    }
                    interface.insert(id.clone(), shared);
                    right.insert(id, full);
                }
            }
            for row in t.add.values() {
                let key = match &row.key {
                    KeyExpr::Term(term) => match value(term) {
                        Some(key) => key,
                        None => return Ok(false),
                    },
                    KeyExpr::Fresh(slot) => fresh[slot].clone(),
                };
                let id = (row.relation.clone(), key);
                if current.contains_key(&id) || right.contains_key(&id) {
                    return Ok(false);
                }
                let mut fields = BTreeMap::new();
                for (f, term) in &row.fields {
                    let Some(v) = value(term) else {
                        return Ok(false);
                    };
                    fields.insert(f.clone(), v);
                }
                right.insert(id, fields);
            }
            // Close each rule fragment under outgoing references. Context rows
            // survive on both sides; a surviving reference to a victim is not
            // a valid DPO complement.
            let deleted: BTreeSet<_> = left
                .keys()
                .filter(|id| !interface.contains_key(*id))
                .cloned()
                .collect();
            let added: BTreeSet<_> = right
                .keys()
                .filter(|id| !interface.contains_key(*id))
                .cloned()
                .collect();
            let mut queue: Vec<_> = left
                .iter()
                .map(|(id, f)| (id.clone(), f.clone(), interface.contains_key(id)))
                .collect();
            queue.extend(added.iter().map(|id| (id.clone(), right[id].clone(), true)));
            let mut context = BTreeMap::new();
            while let Some((id, fields, survives)) = queue.pop() {
                if !work.charge(1) {
                    return Err(invalid("work"));
                }
                let Some(rel) = self.schema.catalogue.relations.get(&id.0) else {
                    return Ok(false);
                };
                for (arrow, target_rel) in &rel.arrows {
                    let Some(key) = fields.get(arrow) else {
                        continue;
                    };
                    let target = (target_rel.clone(), key.clone());
                    if deleted.contains(&target) {
                        if survives {
                            return Ok(false);
                        }
                        continue;
                    }
                    if left.contains_key(&target)
                        || added.contains(&target)
                        || context.contains_key(&target)
                    {
                        continue;
                    }
                    if let Some(f) = current.get(&target) {
                        context.insert(target.clone(), f.clone());
                        queue.push((target, f.clone(), true));
                    }
                }
            }
            for (id, fields) in context {
                left.insert(id.clone(), fields.clone());
                interface.insert(id.clone(), fields.clone());
                right.insert(id, fields);
            }
            let rows_of = |map: BTreeMap<(String, String), BTreeMap<String, String>>| {
                map.into_iter()
                    .map(|((relation, key), fields)| Row {
                        relation,
                        key,
                        fields,
                    })
                    .collect()
            };
            let expected = Rule2 {
                left: rows_of(left),
                interface: rows_of(interface),
                right: rows_of(right),
            };
            if expected != steps[i] {
                return Ok(false);
            }
            let Ok(after) = apply(&self.dpo, &current, &expected) else {
                return Ok(false);
            };
            if after != results[i] {
                return Ok(false);
            }
            current = after;
        }
        Ok(true)
    }
}
