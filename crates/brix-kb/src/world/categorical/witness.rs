//! What a stopped search already knows, as contract `Obligation` and
//! `Conflict` values (C-8: a stopped search returns known active obligations,
//! and a found contradiction stays reportable).
//!
//! Every conversion here works on data already in memory and never charges the
//! meter, which may be the thing that ran out. Nothing here says that a search
//! is complete: unexamined work stays in `Stop::unsearched`.

use std::collections::{BTreeMap, BTreeSet};

use super::execute::{const_atom, ExecError};
use super::final_goal::FinalGoal;
use super::migrate_chase::{ClashCause, MEvent, MigrateLog, Origin};
use super::migrate_constraints::{PAtom, PTerm};
use super::plot::Goal;
use super::Catalogue;
use crate::world::transition_contract::{
    canonical_json, Cause, Conflict, ConflictScope, Const, Head, InputError, Obligation, RowKey,
    Run, SourceRow, Stop, TriggerId, Value,
};
use crate::world::transition_preview::{RowId, Rows};

#[derive(Clone, Debug, Default)]
pub(crate) struct Known {
    obligations: Vec<Obligation>,
    conflicts: Vec<Conflict>,
}

fn push_new<T: PartialEq>(out: &mut Vec<T>, value: T) {
    if !out.contains(&value) {
        out.push(value);
    }
}

impl Known {
    pub(crate) fn obligation(&mut self, obligation: Obligation) {
        push_new(&mut self.obligations, obligation);
    }

    pub(crate) fn conflict(&mut self, conflict: Conflict) {
        push_new(&mut self.conflicts, conflict);
    }

    pub(crate) fn report(self, stop: &mut Stop) {
        for obligation in self.obligations {
            push_new(&mut stop.outstanding, obligation);
        }
        for conflict in self.conflicts {
            push_new(&mut stop.contradicted, conflict);
        }
    }

    /// A finished run is returned untouched.
    pub(crate) fn attach<T>(self, run: Run<T>) -> Run<T> {
        match run {
            Run::Unfinished(mut stop) => {
                self.report(&mut stop);
                Run::Unfinished(stop)
            }
            finished => finished,
        }
    }
}

/// A stop while replaying another pin than the one being judged. What was owed
/// there is not owed here; the unexamined scope still is.
pub(crate) fn at_another_pin<T>(run: Run<T>) -> Run<T> {
    match run {
        Run::Unfinished(mut stop) => {
            stop.outstanding.clear();
            stop.contradicted.clear();
            Run::Unfinished(stop)
        }
        finished => finished,
    }
}

/// `support` is a wire set: keep it in the order the codec reads it back.
pub(crate) fn source_set(rows: Vec<SourceRow>) -> Result<Vec<SourceRow>, InputError> {
    let mut keyed = BTreeMap::new();
    for row in rows {
        keyed.insert(canonical_json(&row)?, row);
    }
    Ok(keyed.into_values().collect())
}

/// The successor a retained source row still has to get.
pub(crate) fn successor(
    cat: &Catalogue,
    ob: &super::plot::Obligation,
) -> Result<Obligation, ExecError> {
    Ok(Obligation::Successor {
        old: SourceRow {
            pin: ob.pin,
            id: ob.source.clone(),
        },
        required: Head {
            exists: BTreeMap::new(),
            rows: BTreeMap::from([(
                "successor".to_owned(),
                const_atom(cat, &ob.successor, &ob.successor_fields)?,
            )]),
        },
    })
}

/// A surviving reference to a row that has to go.
pub(crate) fn dangling(row: &RowId, field: &str, target: &RowId) -> Obligation {
    let key = |id: &RowId| RowKey {
        relation: id.relation.clone(),
        key: Value::Const(Const::key(&id.relation, id.key.clone())),
    };
    Obligation::Dangling {
        row: key(row),
        field: field.to_owned(),
        target: key(target),
    }
}

/// The final-goal items already judged unsatisfied on `rows`. An item with no
/// more specific obligation is a named premise of the finish.
pub(crate) fn unsatisfied_items(
    known: &mut Known,
    cat: &Catalogue,
    goal: &Goal,
    final_goal: &FinalGoal,
    rows: &Rows,
    judged: &[(String, bool)],
) -> Result<(), ExecError> {
    for (item, _) in judged.iter().filter(|(_, satisfied)| !satisfied) {
        if item == "frame" {
            for row in &final_goal.frame {
                let id = RowId {
                    relation: row.relation.clone(),
                    key: row.key.clone(),
                };
                if !matches!((rows.get(&id), &row.fields), (Some(a), Some(b)) if a == b) {
                    known.obligation(Obligation::Frame(SourceRow {
                        pin: goal.dest_origin,
                        id,
                    }));
                }
            }
        } else if let Some(gone) = final_goal.absent.iter().find(|a| a.item == *item) {
            known.obligation(Obligation::Retire(RowId {
                relation: gone.relation.clone(),
                key: gone.key.clone(),
            }));
        } else if let Some(want) = final_goal.present.iter().find(|p| p.item == *item) {
            let id = RowId {
                relation: want.relation.clone(),
                key: want.key.clone(),
            };
            // A successor already named from its source row says more.
            let atom = const_atom(cat, &id, &want.fields)?;
            let named = known.obligations.iter().any(|o| {
                matches!(o, Obligation::Successor { required, .. }
                    if required.rows.values().any(|a| *a == atom))
            });
            if !named {
                known.obligation(premise(item));
            }
        } else {
            known.obligation(premise(item));
        }
    }
    Ok(())
}

fn premise(item: &str) -> Obligation {
    Obligation::Premise {
        name: item.to_owned(),
        scope: "finish".to_owned(),
    }
}

/// A rule witness with each variable typed by its first position in the body.
fn typed_binding(
    cat: &Catalogue,
    body: &[PAtom],
    env: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Value>, InputError> {
    let bad = |why: &str| InputError::new("$.witness", why);
    env.iter()
        .map(|(name, text)| {
            let is_var = |t: &PTerm| matches!(t, PTerm::Var { name: n } if n == name);
            let sort = body
                .iter()
                .find_map(|atom| {
                    if is_var(&atom.key) {
                        return Some(cat.key_sort(&atom.relation));
                    }
                    let (field, _) = atom.fields.iter().find(|(_, t)| is_var(t))?;
                    cat.value_fields(&atom.relation)?.remove(field)
                })
                .ok_or_else(|| bad("variable outside the rule body"))?;
            let value = Const::new(sort, text.clone()).map_err(|e| bad(&e.to_string()))?;
            Ok((name.clone(), Value::Const(value)))
        })
        .collect()
}

/// What the retained events of a migration log already establish: clashes,
/// matched denials and triggers blocked on an occupied key. `now` holds the
/// rows of `log.current`.
pub(crate) fn migration_log(
    known: &mut Known,
    cat: &Catalogue,
    goal: &Goal,
    now: &Rows,
    log: &MigrateLog,
) -> Result<(), ExecError> {
    let constraints = goal.spec.constraints();
    let unknown = || InputError::new("$.log.events", "event names an unknown constraint");
    let trigger = |constraint, body: &[PAtom], env| -> Result<TriggerId, InputError> {
        Ok(TriggerId {
            constraint,
            binding: typed_binding(cat, body, env)?,
            source: Some(log.current),
        })
    };
    for (index, event) in log.events.iter().enumerate() {
        match event {
            MEvent::Denied {
                constraint,
                witness,
            } => {
                let denial = constraints
                    .denials
                    .iter()
                    .find(|d| d.id().ok() == Some(*constraint))
                    .ok_or_else(unknown)?;
                known.obligation(Obligation::Denial(trigger(
                    *constraint,
                    &denial.body,
                    witness,
                )?));
            }
            MEvent::TgdConflict {
                constraint,
                witness,
                ..
            } => {
                let tgd = constraints
                    .tgds
                    .iter()
                    .find(|t| t.id().ok() == Some(*constraint))
                    .ok_or_else(unknown)?;
                known.obligation(Obligation::Tgd(trigger(*constraint, &tgd.body, witness)?));
            }
            MEvent::Clash {
                cause,
                a,
                b,
                origins,
                under_inputs,
            } => {
                let mut fired = None;
                let (cause, sort) = match cause {
                    ClashCause::KeyFd {
                        relation, field, ..
                    } => (
                        Cause::KeyFd {
                            relation: relation.clone(),
                            field: field.clone(),
                        },
                        cat.value_fields(relation)
                            .and_then(|mut f| f.remove(field))
                            .ok_or_else(unknown)?,
                    ),
                    ClashCause::Equation { witness } => (
                        Cause::Equation {
                            schema: cat.digest(),
                            equation: witness.equation,
                        },
                        cat.key_sort(&witness.left.last().ok_or_else(unknown)?.relation),
                    ),
                    ClashCause::Egd {
                        constraint,
                        witness,
                    } => {
                        let egd = constraints
                            .egds
                            .iter()
                            .find(|e| e.id().ok() == Some(*constraint))
                            .ok_or_else(unknown)?;
                        let sort = goal
                            .spec
                            .egd_order
                            .sorts(cat.schema(), std::slice::from_ref(egd))
                            .map_err(|why| InputError::new("$.log.events", why))?
                            .pop()
                            .ok_or_else(unknown)?
                            .0;
                        let id = trigger(*constraint, &egd.body, witness)?;
                        fired = Some(id.clone());
                        (Cause::Trigger(id), sort)
                    }
                };
                let value = |text: &String| {
                    Const::new(sort.clone(), text.clone())
                        .map_err(|e| InputError::new("$.log.events", e.to_string()))
                };
                let mut causes = Vec::new();
                let mut events = BTreeSet::from([index as u64]);
                let mut support = Vec::new();
                for origin in origins {
                    let mut row_at = |pin, id: &RowId| {
                        push_new(
                            &mut causes,
                            Cause::Frame {
                                pin,
                                row: id.clone(),
                            },
                        );
                        support.push(SourceRow {
                            pin,
                            id: id.clone(),
                        });
                    };
                    match origin {
                        Origin::Source { source, .. } => row_at(goal.origin, source),
                        // A successor the frame only expects is no published row.
                        Origin::Destination { row } if now.contains_key(row) => {
                            row_at(log.current, row)
                        }
                        Origin::Destination { .. } | Origin::Binding { .. } => {}
                        Origin::Derived { event, .. } | Origin::Head { event, .. } => {
                            events.insert(*event);
                            push_new(&mut causes, Cause::Prior { event: *event });
                        }
                    }
                }
                // Only a clash that rests on nothing but the pinned goal can
                // refute it.
                let original = !under_inputs
                    && log.bindings.is_empty()
                    && log.adoptions.is_empty()
                    && goal.enrolled.is_empty();
                known.conflict(Conflict {
                    cause,
                    trigger: fired,
                    a: value(a)?,
                    b: value(b)?,
                    origins: causes,
                    events,
                    support: source_set(support)?,
                    scope: if original {
                        ConflictScope::OriginalGoal
                    } else {
                        ConflictScope::UnderInputs {
                            goal: log.goal.clone(),
                            target: log.current,
                            bindings: log.bindings.clone(),
                            adoptions: log.adoptions.clone(),
                        }
                    },
                });
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::execute::constraint_stop;
    use super::super::migrate_chase::EquationWitness;
    use super::super::migrate_constraints::{Denial, TargetEgd, TargetTgd};
    use super::super::plot::MigrationSpec;
    use super::*;
    use crate::world::transition_contract::{doc_ref, Limit, Phase, Pin, WorkScope, D};
    use crate::world::transition_preview::Schema;
    use brix_canon::Digest;

    fn pin(n: u8) -> Pin {
        let d = Digest::from_bytes([n; 32]);
        Pin {
            manifest_digest: d,
            revision_seq: u64::from(n),
            revision_digest: d,
        }
    }

    fn catalogue() -> Catalogue {
        let schema: Schema = serde_json::from_value(serde_json::json!({
            "relations": {
                "dir": {"key_field":"id","attributes":{"value":"str"},"arrows":{}},
                "succ": {"key_field":"id","attributes":{"value":"str"},"arrows":{}}
            },
            "equations": []
        }))
        .unwrap();
        Catalogue::new(schema).unwrap()
    }

    fn atom(key: &str) -> PAtom {
        PAtom {
            relation: "succ".into(),
            key: PTerm::Var { name: key.into() },
            fields: BTreeMap::from([("value".into(), PTerm::Var { name: "v".into() })]),
        }
    }

    fn denial() -> Denial {
        Denial {
            name: "d".into(),
            body: vec![atom("k")],
        }
    }

    fn tgd() -> TargetTgd {
        TargetTgd {
            name: "t".into(),
            body: vec![atom("k")],
            head: vec![atom("k")],
            exists: BTreeMap::new(),
        }
    }

    fn egd() -> TargetEgd {
        TargetEgd {
            name: "e".into(),
            body: vec![
                atom("k"),
                PAtom {
                    relation: "succ".into(),
                    key: PTerm::Var { name: "l".into() },
                    fields: BTreeMap::from([("value".into(), PTerm::Var { name: "w".into() })]),
                },
            ],
            a: PTerm::Var { name: "v".into() },
            b: PTerm::Var { name: "w".into() },
        }
    }

    fn goal() -> Goal {
        Goal {
            origin: pin(1),
            dest_origin: pin(1),
            enrolled: vec![],
            spec_ref: None,
            spec: MigrationSpec {
                refutation_profile: Default::default(),
                target_births: Default::default(),
                egd_order: Default::default(),
                rewires: vec![],
                revise: vec![],
                retire: vec![],
                target_tgds: vec![tgd()],
                egds: vec![egd()],
                denials: vec![denial()],
                st: vec![],
            },
        }
    }

    fn log(events: Vec<MEvent>) -> MigrateLog {
        MigrateLog {
            goal: goal().goal_ref().unwrap(),
            current: pin(2),
            bindings: vec![],
            adoptions: vec![],
            events,
        }
    }

    fn row(relation: &str, key: &str) -> RowId {
        RowId {
            relation: relation.into(),
            key: key.into(),
        }
    }

    fn text(value: &str) -> Value {
        Value::Const(Const::str(value))
    }

    fn succ_key(value: &str) -> Value {
        Value::Const(Const::key("succ", value))
    }

    fn known(goal: &Goal, now: &Rows, log: &MigrateLog) -> Stop {
        let mut known = Known::default();
        migration_log(&mut known, &catalogue(), goal, now, log).unwrap();
        let mut stop = empty_stop();
        known.report(&mut stop);
        stop
    }

    fn empty_stop() -> Stop {
        Stop {
            limit: Limit::Work,
            checkpoint: None,
            outstanding: vec![],
            contradicted: vec![],
            found: vec![],
            unsearched: vec![],
        }
    }

    fn clash(cause: ClashCause, origins: Vec<Origin>, under_inputs: bool) -> MEvent {
        MEvent::Clash {
            cause,
            a: "A".into(),
            b: "B".into(),
            origins,
            under_inputs,
        }
    }

    fn key_fd() -> ClashCause {
        ClashCause::KeyFd {
            relation: "succ".into(),
            key: "s".into(),
            field: "value".into(),
        }
    }

    fn source(key: &str) -> Origin {
        Origin::Source {
            rule: Digest::from_bytes([7; 32]),
            source: row("dir", key),
        }
    }

    #[test]
    fn a_clash_of_the_pinned_goal_alone_keeps_its_rows_and_original_scope() {
        let at = |key: &str| Cause::Frame {
            pin: pin(1),
            row: row("dir", key),
        };
        let source_row = |key: &str| SourceRow {
            pin: pin(1),
            id: row("dir", key),
        };
        let stop = known(
            &goal(),
            &Rows::new(),
            &log(vec![clash(
                key_fd(),
                vec![source("d1"), source("d2")],
                false,
            )]),
        );
        assert_eq!(
            stop.contradicted,
            vec![Conflict {
                cause: Cause::KeyFd {
                    relation: "succ".into(),
                    field: "value".into(),
                },
                trigger: None,
                a: Const::str("A"),
                b: Const::str("B"),
                origins: vec![at("d1"), at("d2")],
                events: BTreeSet::from([0]),
                support: source_set(vec![source_row("d1"), source_row("d2")]).unwrap(),
                scope: ConflictScope::OriginalGoal,
            }]
        );
        assert!(stop.outstanding.is_empty());
    }

    #[test]
    fn a_clash_resting_on_inputs_is_never_reported_as_original() {
        let under = |goal: &Goal, log: &MigrateLog| {
            matches!(
                known(goal, &Rows::new(), log).contradicted[0].scope,
                ConflictScope::UnderInputs { .. }
            )
        };
        assert!(under(&goal(), &log(vec![clash(key_fd(), vec![], true)])));
        let enrolled = Goal {
            enrolled: vec![pin(3)],
            ..goal()
        };
        assert!(under(&enrolled, &log(vec![clash(key_fd(), vec![], false)])));
        let mut adopted = log(vec![clash(key_fd(), vec![], false)]);
        adopted.adoptions.push(goal().goal_ref().unwrap());
        assert!(under(&goal(), &adopted));
        let ConflictScope::UnderInputs {
            goal: named,
            target,
            adoptions,
            ..
        } = known(&goal(), &Rows::new(), &adopted)
            .contradicted
            .remove(0)
            .scope
        else {
            panic!()
        };
        assert_eq!(
            (named, target, adoptions),
            (adopted.goal.clone(), pin(2), adopted.adoptions.clone())
        );
    }

    #[test]
    fn only_published_destination_rows_are_cited_as_support() {
        let event = row("succ", "there");
        let origins = vec![
            Origin::Destination { row: event.clone() },
            Origin::Destination {
                row: row("succ", "expected-only"),
            },
            Origin::Derived {
                constraint: Digest::from_bytes([7; 32]),
                event: 4,
            },
        ];
        let now = Rows::from([(event.clone(), BTreeMap::new())]);
        let conflict = known(&goal(), &now, &log(vec![clash(key_fd(), origins, true)]))
            .contradicted
            .remove(0);
        assert_eq!(
            conflict.support,
            vec![SourceRow {
                pin: pin(2),
                id: event.clone()
            }]
        );
        assert_eq!(
            conflict.origins,
            vec![
                Cause::Frame {
                    pin: pin(2),
                    row: event
                },
                Cause::Prior { event: 4 }
            ]
        );
        assert_eq!(conflict.events, BTreeSet::from([0, 4]));
    }

    #[test]
    fn equation_and_rule_clashes_name_their_own_cause_and_sort() {
        let equation: D = Digest::from_bytes([8; 32]);
        let witness = BTreeMap::from([
            ("k".to_owned(), "a".to_owned()),
            ("l".to_owned(), "b".to_owned()),
            ("v".to_owned(), "A".to_owned()),
            ("w".to_owned(), "B".to_owned()),
        ]);
        let constraint = egd().id().unwrap();
        let stop = known(
            &goal(),
            &Rows::new(),
            &log(vec![
                clash(
                    ClashCause::Equation {
                        witness: EquationWitness {
                            equation,
                            source: row("dir", "d1"),
                            left: vec![row("succ", "x")],
                            right: vec![row("succ", "y")],
                        },
                    },
                    vec![],
                    false,
                ),
                clash(
                    ClashCause::Egd {
                        constraint,
                        witness,
                    },
                    vec![],
                    false,
                ),
            ]),
        );
        let [by_equation, by_rule] = &stop.contradicted[..] else {
            panic!("{stop:?}")
        };
        assert_eq!(
            by_equation.cause,
            Cause::Equation {
                schema: catalogue().digest(),
                equation
            }
        );
        assert_eq!(by_equation.a, Const::key("succ", "A"));
        let id = TriggerId {
            constraint,
            binding: BTreeMap::from([
                ("k".into(), succ_key("a")),
                ("l".into(), succ_key("b")),
                ("v".into(), text("A")),
                ("w".into(), text("B")),
            ]),
            source: Some(pin(2)),
        };
        assert_eq!(by_rule.cause, Cause::Trigger(id.clone()));
        assert_eq!(by_rule.trigger, Some(id));
        assert_eq!(by_rule.b, Const::str("B"));
        assert_eq!(by_rule.events, BTreeSet::from([1]));
    }

    fn blocked_events() -> (Vec<MEvent>, Vec<Obligation>) {
        let witness = BTreeMap::from([
            ("k".to_owned(), "s".to_owned()),
            ("v".to_owned(), "A".to_owned()),
        ]);
        let id = |constraint| TriggerId {
            constraint,
            binding: BTreeMap::from([("k".into(), succ_key("s")), ("v".into(), text("A"))]),
            source: Some(pin(2)),
        };
        let tgd = tgd().id().unwrap();
        let denial = denial().id().unwrap();
        (
            vec![
                MEvent::TgdConflict {
                    constraint: tgd,
                    witness: witness.clone(),
                    row: row("succ", "s"),
                    existing: BTreeMap::new(),
                    required: BTreeMap::new(),
                },
                MEvent::Denied {
                    constraint: denial,
                    witness,
                },
            ],
            vec![Obligation::Tgd(id(tgd)), Obligation::Denial(id(denial))],
        )
    }

    #[test]
    fn blocked_rules_and_matched_denials_are_obligations() {
        let (events, owed) = blocked_events();
        let stop = known(&goal(), &Rows::new(), &log(events));
        assert_eq!(stop.outstanding, owed);
        assert!(stop.contradicted.is_empty());
    }

    #[test]
    fn a_stop_at_another_pin_keeps_its_scope_and_drops_its_debts() {
        let (mut events, _) = blocked_events();
        events.push(clash(key_fd(), vec![source("d1")], false));
        let mut stop = known(&goal(), &Rows::new(), &log(events));
        assert!(!stop.outstanding.is_empty() && !stop.contradicted.is_empty());
        stop.checkpoint = Some(goal().goal_ref().unwrap());
        let Run::Unfinished(kept) = at_another_pin(Run::<()>::Unfinished(stop.clone())) else {
            panic!("a stop stays a stop")
        };
        stop.outstanding.clear();
        stop.contradicted.clear();
        assert_eq!(kept, stop);
        assert!(matches!(at_another_pin(Run::Finished(7)), Run::Finished(7)));
    }

    #[test]
    fn an_event_of_an_undeclared_constraint_is_refused() {
        let event = MEvent::Denied {
            constraint: Digest::from_bytes([9; 32]),
            witness: BTreeMap::new(),
        };
        assert!(migration_log(
            &mut Known::default(),
            &catalogue(),
            &goal(),
            &Rows::new(),
            &log(vec![event])
        )
        .is_err());
    }

    #[test]
    fn an_interrupted_constraint_phase_reports_what_its_partial_log_holds() {
        let (mut events, owed) = blocked_events();
        events.push(clash(key_fd(), vec![source("d1")], false));
        let partial = log(events);
        let goal_ref = goal().goal_ref().unwrap();
        let constraint = Digest::from_bytes([5; 32]);
        let stop = constraint_stop(
            Limit::Matches,
            Phase::TargetBody,
            Some(constraint),
            &partial,
            &goal_ref,
            (&catalogue(), &goal(), &Rows::new()),
        )
        .unwrap();
        assert_eq!(stop.outstanding, owed);
        assert_eq!(stop.contradicted.len(), 1);
        assert_eq!(stop.contradicted[0].events, BTreeSet::from([2]));
        assert_eq!(stop.checkpoint, Some(doc_ref(&partial).unwrap()));
        assert!(stop.unsearched.iter().any(
            |c| matches!(&c.scope, WorkScope::Subtree { constraint: c, .. } if *c == constraint)
        ));
    }
}
