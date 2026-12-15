//! Deterministic two-step migration derivation over authenticated row maps.
//!
//! This is a deliberately constrained diff: original incoming rows are
//! replaced by separately verified exact successors, then one old target is
//! retired. It does not enroll new source facts or search arbitrary edits.
use super::super::pattern::stop;
use super::MigrationGoal;
use crate::world::transition_contract::{InputError, Limit, Meter, Run};
use crate::world::transition_preview::{RowId, Rows, Rule, Schema};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationUnitKind {
    Rewire,
    Retire,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MigrationBlocker {
    ForeignReference {
        source: RowId,
        arrow: String,
        target: RowId,
    },
    FrameChanged {
        row: RowId,
    },
    SourceChanged {
        row: RowId,
    },
    MissingSuccessor {
        source: RowId,
        successor: RowId,
    },
    SuccessorOccupied {
        source: RowId,
        successor: RowId,
    },
    RetiredBeforeRewire {
        target: RowId,
    },
    TargetMissing {
        row: RowId,
    },
}
#[derive(Clone, Debug)]
pub(super) enum Derivation {
    Ready { kind: MigrationUnitKind, rule: Rule },
    Remaining(Vec<MigrationBlocker>),
    Satisfied,
}
type Demands = BTreeMap<RowId, (RowId, BTreeMap<String, String>)>;

fn unfinished<T>(limit: Limit) -> Run<T> {
    Run::Unfinished(stop(limit, vec![]))
}
fn invalid(path: &str, reason: impl Into<String>) -> InputError {
    InputError::new(path, reason.into())
}

/// Count a rule's encoded size without first allocating a JSON buffer.
fn charge_rule(rule: &Rule, meter: &mut Meter) -> Result<(), Limit> {
    struct Counter {
        left: u64,
        count: u64,
        exhausted: bool,
    }
    impl Write for Counter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let n = buf.len() as u64;
            if n > self.left {
                self.exhausted = true;
                return Err(io::Error::other("byte limit"));
            }
            self.left -= n;
            self.count += n;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter {
        left: meter.limits().bytes.saturating_sub(meter.used().bytes),
        count: 0,
        exhausted: false,
    };
    let result = serde_json::to_writer(&mut counter, rule);
    if counter.exhausted {
        return Err(Limit::Bytes);
    }
    if result.is_err() {
        return Err(Limit::Profile);
    }
    meter.charge(Limit::Bytes, counter.count)
}

/// Add all transitive arrow targets used by both rule legs. Context rows are
/// carried in L, K and R at their exact current version.
fn closure(
    schema: &Schema,
    current: &Rows,
    pending: &BTreeSet<RowId>,
    successors: &Rows,
    seeds: impl IntoIterator<Item = RowId>,
    meter: &mut Meter,
) -> Result<Result<Rows, MigrationBlocker>, Limit> {
    let mut queue: BTreeSet<RowId> = seeds.into_iter().collect();
    let mut seen = BTreeSet::new();
    let mut context = Rows::new();
    while let Some(id) = queue.pop_first() {
        meter.charge(Limit::Work, 1)?;
        if !seen.insert(id.clone()) {
            continue;
        }
        let fields = if pending.contains(&id) {
            current.get(&id)
        } else {
            successors.get(&id).or_else(|| current.get(&id))
        };
        let Some(fields) = fields else {
            return Ok(Err(MigrationBlocker::TargetMissing { row: id }));
        };
        let Some(relation) = schema.relations.get(&id.relation) else {
            return Ok(Err(MigrationBlocker::TargetMissing { row: id }));
        };
        for (arrow, target_relation) in &relation.arrows {
            meter.charge(Limit::Work, 1)?;
            let Some(key) = fields.get(arrow) else {
                return Ok(Err(MigrationBlocker::TargetMissing { row: id.clone() }));
            };
            let target = RowId {
                relation: target_relation.clone(),
                key: key.clone(),
            };
            if pending.contains(&target) && !pending.contains(&id) {
                return Ok(Err(MigrationBlocker::ForeignReference {
                    source: id.clone(),
                    arrow: arrow.clone(),
                    target,
                }));
            }
            queue.insert(target);
        }
        if !pending.contains(&id) && !successors.contains_key(&id) {
            context.insert(id, fields.clone());
        }
    }
    Ok(Ok(context))
}

pub(super) fn derive(
    schema: &Schema,
    goal: &MigrationGoal,
    origin: &Rows,
    current: &Rows,
    successors: &Demands,
    meter: &mut Meter,
) -> Result<Run<Derivation>, InputError> {
    // Reserve work for full input validation before traversing rows. This
    // includes each declared field and each equation path per input row.
    let fields = schema
        .relations
        .values()
        .map(|r| r.attributes.len().saturating_add(r.arrows.len()))
        .max()
        .unwrap_or(0);
    let paths = schema.equations.iter().fold(0usize, |n, e| {
        n.saturating_add(e.left.len())
            .saturating_add(e.right.len())
            .saturating_add(2)
    });
    let per = 1usize.saturating_add(fields).saturating_add(paths);
    let initial = origin
        .len()
        .saturating_add(current.len())
        .saturating_mul(per)
        .saturating_add(successors.len())
        .saturating_add(1);
    if let Err(l) = meter.charge(Limit::Work, initial as u64) {
        return Ok(unfinished(l));
    }
    schema
        .validate()
        .map_err(|e| invalid("$.schema", e.to_string()))?;
    schema
        .validate_rows(origin)
        .map_err(|e| invalid("$.origin", format!("{e:?}")))?;
    schema
        .validate_rows(current)
        .map_err(|e| invalid("$.current", format!("{e:?}")))?;
    let incoming = schema
        .relations
        .get(&goal.incoming_relation)
        .ok_or_else(|| invalid("$.goal.incoming_relation", "unknown relation"))?;
    if incoming.arrows.get(&goal.incoming_arrow) != Some(&goal.retire.relation)
        || goal.retire.relation != goal.replacement_target.relation
        || goal.retire == goal.replacement_target
    {
        return Err(invalid(
            "$.goal",
            "incoming arrow and distinct target must agree with the schema",
        ));
    }
    if !origin.contains_key(&goal.retire) || !origin.contains_key(&goal.replacement_target) {
        return Err(invalid(
            "$.goal",
            "both target rows must exist at the authenticated origin",
        ));
    }
    let known: BTreeSet<RowId> = origin
        .iter()
        .filter(|(id, fields)| {
            id.relation == goal.incoming_relation
                && fields.get(&goal.incoming_arrow) == Some(&goal.retire.key)
        })
        .map(|(id, _)| id.clone())
        .collect();
    if successors.keys().ne(known.iter()) {
        return Err(invalid(
            "$.successors",
            "successor obligations do not exactly cover origin uses",
        ));
    }
    let mut blockers = BTreeSet::new();
    let mut pending = BTreeSet::new();
    let mut successor_rows = Rows::new();
    let mut claimed = BTreeMap::<RowId, RowId>::new();
    for (source, (successor, fields)) in successors {
        if let Err(l) = meter.charge(Limit::Work, 1 + fields.len() as u64) {
            return Ok(unfinished(l));
        }
        if successor.relation != goal.incoming_relation
            || fields.get(&goal.incoming_arrow) != Some(&goal.replacement_target.key)
        {
            return Err(invalid(
                "$.successors",
                "successor relation or target is inconsistent",
            ));
        }
        if successor == source
            || origin.contains_key(successor)
            || claimed.insert(successor.clone(), source.clone()).is_some()
        {
            blockers.insert(MigrationBlocker::SuccessorOccupied {
                source: source.clone(),
                successor: successor.clone(),
            });
            continue;
        }
        match (current.get(source), current.get(successor)) {
            (Some(old), _) if origin.get(source) != Some(old) => {
                blockers.insert(MigrationBlocker::SourceChanged {
                    row: source.clone(),
                });
            }
            (Some(_), Some(_)) => {
                blockers.insert(MigrationBlocker::SuccessorOccupied {
                    source: source.clone(),
                    successor: successor.clone(),
                });
            }
            (Some(_), None) => {
                pending.insert(source.clone());
                successor_rows.insert(successor.clone(), fields.clone());
            }
            (None, None) => {
                blockers.insert(MigrationBlocker::MissingSuccessor {
                    source: source.clone(),
                    successor: successor.clone(),
                });
            }
            (None, Some(actual)) if actual != fields => {
                blockers.insert(MigrationBlocker::SuccessorOccupied {
                    source: source.clone(),
                    successor: successor.clone(),
                });
            }
            (None, Some(_)) => {}
        }
    }
    // Every non-victim, non-use original row belongs to the immutable frame.
    for (id, fields) in origin {
        if let Err(l) = meter.charge(Limit::Work, 1) {
            return Ok(unfinished(l));
        }
        if id != &goal.retire && !known.contains(id) && current.get(id) != Some(fields) {
            blockers.insert(MigrationBlocker::FrameChanged { row: id.clone() });
        }
    }
    if let Some(fields) = current.get(&goal.retire) {
        if origin.get(&goal.retire) != Some(fields) {
            blockers.insert(MigrationBlocker::FrameChanged {
                row: goal.retire.clone(),
            });
        }
    } else if !pending.is_empty() {
        blockers.insert(MigrationBlocker::RetiredBeforeRewire {
            target: goal.retire.clone(),
        });
    }
    // Any surviving reference to the old target outside the original use set
    // is an explicit blocker, including references in unrelated relations.
    // A surviving reference to a use being rewired also blocks its deletion.
    for (source, fields) in current {
        let relation = &schema.relations[&source.relation];
        for (arrow, target_relation) in &relation.arrows {
            if let Err(l) = meter.charge(Limit::Work, 1) {
                return Ok(unfinished(l));
            }
            let target = RowId {
                relation: target_relation.clone(),
                key: fields[arrow].clone(),
            };
            if (target == goal.retire && !known.contains(source))
                || (pending.contains(&target) && !pending.contains(source))
            {
                blockers.insert(MigrationBlocker::ForeignReference {
                    source: source.clone(),
                    arrow: arrow.clone(),
                    target,
                });
            }
        }
    }
    if !blockers.is_empty() {
        return Ok(Run::Finished(Derivation::Remaining(
            blockers.into_iter().collect(),
        )));
    }
    if pending.is_empty() && !current.contains_key(&goal.retire) {
        return Ok(Run::Finished(Derivation::Satisfied));
    }
    let kind = if pending.is_empty() {
        MigrationUnitKind::Retire
    } else {
        MigrationUnitKind::Rewire
    };
    if kind == MigrationUnitKind::Retire {
        pending.insert(goal.retire.clone());
    }
    let n = current
        .len()
        .saturating_add(successor_rows.len())
        .saturating_mul(3) as u64;
    let _lease = match meter.reserve(Limit::Rows, n) {
        Ok(v) => v,
        Err(l) => return Ok(unfinished(l)),
    };
    let seeds = pending
        .iter()
        .cloned()
        .chain(successor_rows.keys().cloned());
    let context = match closure(schema, current, &pending, &successor_rows, seeds, meter) {
        Ok(Ok(v)) => v,
        Ok(Err(b)) => return Ok(Run::Finished(Derivation::Remaining(vec![b]))),
        Err(l) => return Ok(unfinished(l)),
    };
    let mut left = context.clone();
    for id in &pending {
        left.insert(id.clone(), current[id].clone());
    }
    let mut right = context.clone();
    right.extend(successor_rows);
    let rule = Rule {
        left,
        interface: context,
        right,
    };
    if let Err(e) = schema.validate_rows(&rule.left) {
        return Err(invalid("$.rule.left", format!("{e:?}")));
    }
    if let Err(e) = schema.validate_rows(&rule.interface) {
        return Err(invalid("$.rule.interface", format!("{e:?}")));
    }
    if let Err(e) = schema.validate_rows(&rule.right) {
        return Err(invalid("$.rule.right", format!("{e:?}")));
    }
    if let Err(l) = charge_rule(&rule, meter) {
        return Ok(unfinished(l));
    }
    Ok(Run::Finished(Derivation::Ready { kind, rule }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::transition_contract::{MeterLimits, Pin};
    use brix_canon::Digest;
    use serde_json::json;
    fn row(
        relation: &str,
        key: &str,
        fields: &[(&str, &str)],
    ) -> (RowId, BTreeMap<String, String>) {
        (
            RowId {
                relation: relation.into(),
                key: key.into(),
            },
            fields
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }
    fn meter() -> Meter {
        Meter::new(MeterLimits {
            work: 100_000,
            bytes: 100_000,
            rows: 1000,
            depth: 100,
            ..Default::default()
        })
    }
    fn fixture() -> (Schema, MigrationGoal, Rows, Demands) {
        let schema=serde_json::from_value(json!({"relations":{"artist":{"key_field":"id","attributes":{"name":"str"},"arrows":{}},"album":{"key_field":"id","attributes":{},"arrows":{"artist":"artist"}},"use":{"key_field":"id","attributes":{},"arrows":{"album":"album"}}},"equations":[]})).unwrap();
        let d = Digest::from_bytes([1; 32]);
        let goal = MigrationGoal {
            origin: Pin {
                manifest_digest: d,
                revision_seq: 1,
                revision_digest: d,
            },
            incoming_relation: "use".into(),
            incoming_arrow: "album".into(),
            retire: row("album", "old", &[]).0,
            replacement_target: row("album", "new", &[]).0,
        };
        let origin = Rows::from([
            row("artist", "a", &[("name", "a")]),
            row("album", "old", &[("artist", "a")]),
            row("album", "new", &[("artist", "a")]),
            row("use", "u1", &[("album", "old")]),
            row("use", "u2", &[("album", "old")]),
        ]);
        let demands = Demands::from([
            (
                row("use", "u1", &[]).0,
                row("use", "v1", &[("album", "new")]),
            ),
            (
                row("use", "u2", &[]).0,
                row("use", "v2", &[("album", "new")]),
            ),
        ]);
        (schema, goal, origin, demands)
    }
    fn run(
        schema: &Schema,
        goal: &MigrationGoal,
        origin: &Rows,
        current: &Rows,
        demands: &Demands,
    ) -> Derivation {
        match derive(schema, goal, origin, current, demands, &mut meter()).unwrap() {
            Run::Finished(v) => v,
            Run::Unfinished(s) => panic!("unexpected stop: {s:?}"),
        }
    }
    #[test]
    fn two_steps_keep_transitive_context_and_preserve_distinct_uses() {
        let (schema, goal, origin, demands) = fixture();
        let Derivation::Ready { kind, rule } = run(&schema, &goal, &origin, &origin, &demands)
        else {
            panic!()
        };
        assert_eq!(kind, MigrationUnitKind::Rewire);
        assert_eq!(rule.left.len(), 5);
        assert_eq!(rule.interface.len(), 3);
        assert_eq!(rule.right.len(), 5);
        let mut current = origin.clone();
        for (source, (successor, fields)) in &demands {
            current.remove(source);
            current.insert(successor.clone(), fields.clone());
        }
        let Derivation::Ready { kind, rule } = run(&schema, &goal, &origin, &current, &demands)
        else {
            panic!()
        };
        assert_eq!(kind, MigrationUnitKind::Retire);
        assert!(rule.left.contains_key(&goal.retire));
        assert!(rule.interface.contains_key(&row("artist", "a", &[]).0));
        current.remove(&goal.retire);
        assert!(matches!(
            run(&schema, &goal, &origin, &current, &demands),
            Derivation::Satisfied
        ));
    }
    #[test]
    fn foreign_references_missing_successors_and_changed_frame_are_blocked() {
        let (schema, goal, origin, demands) = fixture();
        let mut foreign = origin.clone();
        foreign.insert(
            row("use", "foreign", &[("album", "old")]).0,
            row("use", "foreign", &[("album", "old")]).1,
        );
        assert!(
            matches!(run(&schema,&goal,&origin,&foreign,&demands),Derivation::Remaining(v) if v.iter().any(|b|matches!(b,MigrationBlocker::ForeignReference{source,..} if source.key=="foreign")))
        );
        let mut missing = origin.clone();
        missing.remove(&row("use", "u1", &[]).0);
        assert!(
            matches!(run(&schema,&goal,&origin,&missing,&demands),Derivation::Remaining(v) if v.iter().any(|b|matches!(b,MigrationBlocker::MissingSuccessor{source,..} if source.key=="u1")))
        );
        let mut changed = origin.clone();
        changed
            .get_mut(&row("artist", "a", &[]).0)
            .unwrap()
            .insert("name".into(), "changed".into());
        assert!(
            matches!(run(&schema,&goal,&origin,&changed,&demands),Derivation::Remaining(v) if v.iter().any(|b|matches!(b,MigrationBlocker::FrameChanged{row} if row.relation=="artist")))
        );
    }
    #[test]
    fn tiny_budget_cannot_return_satisfied() {
        let (schema, goal, origin, demands) = fixture();
        let mut meter = Meter::new(MeterLimits::default());
        assert!(matches!(
            derive(&schema, &goal, &origin, &origin, &demands, &mut meter).unwrap(),
            Run::Unfinished(_)
        ));
    }
}
