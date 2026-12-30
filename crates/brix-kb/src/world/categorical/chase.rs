//! Bounded, read-only constraint checking for a single pinned world.
//!
//! This deliberately narrow profile is not the F3 migration engine: it admits
//! positive target TGDs, EGDs and denials only. It never writes a world,
//! issues publication authority, or claims F3 migration completeness.
use super::pattern::stop;
use super::witness::{source_set, Known};
use super::{check_pattern, find, scan_at, Catalogue, CheckedPattern, PinnedStore};
use crate::world::transition_contract::{self as tc, *};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};

mod references;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyEgd {
    pub body: Pattern,
    pub a: Term,
    pub b: Term,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyTgd {
    pub body: Pattern,
    pub head: Pattern,
    pub exists: BTreeMap<String, Sort>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlySpec {
    pub target: Vec<ReadOnlyTgd>,
    pub denials: Vec<Pattern>,
    pub equalities: Vec<ReadOnlyEgd>,
}
impl WireDoc for ReadOnlySpec {
    const FORMAT: &'static str = "brix.world.read-only-constraints@2";
}

#[derive(Clone, Debug)]
pub struct CheckedReadOnlySpec {
    spec: ReadOnlySpec,
    digest: D,
    denials: Vec<CheckedPattern>,
    equalities: Vec<CheckedPattern>,
    equations: Vec<references::CheckedEquation>,
    rules: Vec<CheckedRule>,
    catalogue: D,
}
#[derive(Clone, Debug)]
struct CheckedRule {
    body: CheckedPattern,
    head: CheckedPattern,
    id: D,
    exists: BTreeMap<String, Sort>,
}
#[derive(Serialize, Deserialize)]
struct ConstraintDoc {
    kind: String,
    body: ReadOnlyTgd,
}
impl WireDoc for ConstraintDoc {
    const FORMAT: &'static str = "brix.world.constraint@1";
}
impl CheckedReadOnlySpec {
    pub fn digest(&self) -> D {
        self.digest
    }
}

/// The specification accepts only positive patterns and same-sort equality.
/// No unsupported constraint is silently dropped.
fn admit_inner(
    cat: &Catalogue,
    mut spec: ReadOnlySpec,
    m: &mut Meter,
) -> Result<Run<CheckedReadOnlySpec>, InputError> {
    let equations = match references::admit(cat, m)? {
        Run::Finished(equations) => equations,
        Run::Unfinished(stop) => return Ok(Run::Unfinished(stop)),
    };
    let mut denials = Vec::new();
    let mut equalities = Vec::new();
    let mut rules = Vec::new();
    for (i, rule) in spec.target.iter_mut().enumerate() {
        if !rule.body.tests.is_empty() || !rule.head.tests.is_empty() {
            return Err(InputError::new(
                format!("$.target[{i}]"),
                "TGD patterns must be positive atoms",
            ));
        }
        let body = match check_pattern(cat, rule.body.clone(), m)? {
            Run::Finished(x) => x,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        let head = match check_pattern(cat, rule.head.clone(), m)? {
            Run::Finished(x) => x,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        if rule.head.rows.is_empty() {
            return Err(InputError::new(
                format!("$.target[{i}].head"),
                "head must have at least one row",
            ));
        }
        for (label, atom) in &rule.head.rows {
            if atom
                .fields
                .keys()
                .ne(cat.value_fields(&atom.relation).unwrap().keys())
            {
                return Err(InputError::new(
                    format!("$.target[{i}].head.rows.{label}"),
                    "head must give every field",
                ));
            }
        }
        for (var, sort) in &rule.head.vars {
            if rule.exists.get(var).or_else(|| rule.body.vars.get(var)) != Some(sort) {
                return Err(InputError::new(
                    format!("$.target[{i}].head.vars.{var}"),
                    "head variable is neither matching frontier nor existential",
                ));
            }
            if rule.exists.contains_key(var) && rule.body.vars.contains_key(var) {
                return Err(InputError::new(
                    format!("$.target[{i}].exists.{var}"),
                    "existential is also a body variable",
                ));
            }
        }
        if rule.exists.keys().any(|v| !rule.head.vars.contains_key(v)) {
            return Err(InputError::new(
                format!("$.target[{i}].exists"),
                "existential must occur in the head",
            ));
        }
        rule.body = body.pattern().clone();
        rule.head = head.pattern().clone();
        let id = doc_digest(&ConstraintDoc {
            kind: "tgd".into(),
            body: rule.clone(),
        })?;
        rules.push(CheckedRule {
            body,
            head,
            id,
            exists: rule.exists.clone(),
        });
    }
    rules.sort_by_key(|r| (!r.exists.is_empty(), r.id));
    for (i, p) in spec.denials.iter_mut().enumerate() {
        if p.tests.iter().any(|t| !matches!(t, Test::Eq { .. })) {
            return Err(InputError::new(
                format!("$.denials[{i}]"),
                "only positive equality tests are admitted",
            ));
        }
        let checked = match check_pattern(cat, p.clone(), m)? {
            Run::Finished(x) => x,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        *p = checked.pattern().clone();
        denials.push(checked);
    }
    for (i, e) in spec.equalities.iter_mut().enumerate() {
        if e.body.tests.iter().any(|t| !matches!(t, Test::Eq { .. })) {
            return Err(InputError::new(
                format!("$.equalities[{i}].body"),
                "only positive equality tests are admitted",
            ));
        }
        // Admission of a synthetic equality independently validates both term
        // sorts and bound variable use; it does not become a body condition.
        let mut typecheck = e.body.clone();
        typecheck.tests.insert(Test::Eq {
            a: e.a.clone(),
            b: e.b.clone(),
        });
        match check_pattern(cat, typecheck, m)? {
            Run::Finished(_) => (),
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        }
        let checked = match check_pattern(cat, e.body.clone(), m)? {
            Run::Finished(x) => x,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        e.body = checked.pattern().clone();
        equalities.push(checked);
    }
    let declarations = spec.target.len() + spec.denials.len() + spec.equalities.len();
    if let Err(l) = m.charge(Limit::Work, declarations as u64) {
        return Ok(Run::Unfinished(stop(l, vec![])));
    }
    spec.target
        .sort_by_cached_key(|r| canonical_json(r).expect("validated TGD serializes"));
    // Keep each checked body with its declaration while sorting, especially
    // EGDs whose canonical index also depends on the conclusion.
    let mut admitted_denials: Vec<_> = spec.denials.into_iter().zip(denials).collect();
    admitted_denials
        .sort_by_cached_key(|(p, _)| canonical_json(p).expect("validated pattern serializes"));
    (spec.denials, denials) = admitted_denials.into_iter().unzip();
    let mut admitted_equalities: Vec<_> = spec.equalities.into_iter().zip(equalities).collect();
    admitted_equalities
        .sort_by_cached_key(|(e, _)| canonical_json(e).expect("validated EGD serializes"));
    (spec.equalities, equalities) = admitted_equalities.into_iter().unzip();
    let bytes = encode_doc(&spec)?;
    if let Err(l) = m.charge(Limit::Bytes, bytes.len() as u64) {
        return Ok(Run::Unfinished(stop(l, vec![])));
    }
    let digest = doc_digest_of_bytes(ReadOnlySpec::FORMAT, &bytes);
    Ok(Run::Finished(CheckedReadOnlySpec {
        spec,
        digest,
        denials,
        equalities,
        equations,
        rules,
        catalogue: cat.digest(),
    }))
}

fn scope_stop<T>(run: Run<T>, input: Ref, phase: Phase) -> Run<T> {
    match run {
        Run::Unfinished(mut stop) => {
            if stop.unsearched.is_empty() {
                stop.unsearched.push(Cursor {
                    phase,
                    scope: WorkScope::Whole { input },
                });
            }
            Run::Unfinished(stop)
        }
        other => other,
    }
}
/// Admit the supported positive fragment and retain its authenticated identity.
pub fn admit_read_only_spec(
    cat: &Catalogue,
    spec: ReadOnlySpec,
    m: &mut Meter,
) -> Result<Run<CheckedReadOnlySpec>, InputError> {
    // Validate the caller's raw document before assigning its identity.
    // Its wire limits are input validation, unlike a generated log's budget.
    let input = Ref {
        format: ReadOnlySpec::FORMAT.into(),
        digest: doc_digest(&spec)?,
    };
    Ok(scope_stop(
        admit_inner(cat, spec, m)?,
        input,
        Phase::Admission,
    ))
}

/// A read-only profile goal binds one exact retained pin, specification and world.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyGoal {
    pub pin: Pin,
    pub ids: WorldIds,
    pub spec: Ref,
}
impl WireDoc for ReadOnlyGoal {
    const FORMAT: &'static str = "brix.world.read-only-goal@2";
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyBirth {
    pub null: Null,
    #[serde(with = "tc::digest_hex")]
    pub rule: D,
    pub slot: String,
    pub frontier: BTreeMap<String, Value>,
}
/// Immutable source of a staged head occurrence (or pinned frame row).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyOrigin {
    pub event: u64,
    pub label: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadOnlyEqualityCause {
    KeyFd {
        relation: String,
        key: Value,
        field: String,
        support: Vec<ReadOnlyOrigin>,
    },
    PathEquation {
        #[serde(with = "tc::digest_hex")]
        equation: D,
        source: RowKey,
        left: Vec<RowKey>,
        right: Vec<RowKey>,
        support: Vec<ReadOnlyOrigin>,
    },
    Egd {
        #[serde(with = "tc::digest_hex")]
        constraint: D,
        witness: Match,
        support: Vec<ReadOnlyOrigin>,
    },
}
/// A clash is scoped to the exact authenticated read-only goal and target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyConflictScope {
    pub goal: Ref,
    pub target: Pin,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadOnlyEvent {
    Merge {
        cause: ReadOnlyEqualityCause,
        a: Value,
        b: Value,
        representative: Value,
    },
    Conflict {
        scope: ReadOnlyConflictScope,
        cause: ReadOnlyEqualityCause,
        a: Const,
        b: Const,
    },
    Keep {
        pin: Pin,
        row: Id,
    },
    Fire {
        #[serde(with = "tc::digest_hex")]
        rule: D,
        witness: Match,
        produced: Vec<SymRow>,
        births: Vec<ReadOnlyBirth>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadOnlyLog {
    pub goal: Ref,
    pub events: Vec<ReadOnlyEvent>,
}
impl WireDoc for ReadOnlyLog {
    const FORMAT: &'static str = "brix.world.read-only-log@2";
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOnlyIssue {
    DanglingArrow {
        source: RowKey,
        arrow: String,
        target: RowKey,
    },
    Tgd {
        rule: D,
        witness: Match,
    },
    Denial {
        index: usize,
        witness: Match,
    },
    Equality {
        index: usize,
        witness: Match,
        a: Value,
        b: Value,
    },
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadOnlyFinish {
    Satisfied,
    Contradicted {
        scope: Box<ReadOnlyConflictScope>,
        cause: Box<ReadOnlyEqualityCause>,
        a: Const,
        b: Const,
    },
    Remaining(Vec<ReadOnlyIssue>),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOnlyResult {
    pub log: ReadOnlyLog,
    pub target: Vec<SymRow>,
    pub finish: ReadOnlyFinish,
}

fn matches_all(
    instance: &super::Instance,
    p: &CheckedPattern,
    m: &mut Meter,
) -> Result<Run<Vec<Match>>, InputError> {
    let q = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed: BTreeMap::new(),
    };
    Ok(match find(instance, p, &q, Engine::Indexed, m)?.result {
        Run::Unfinished(s) => Run::Unfinished(s),
        Run::Finished(Matches::NoMatch) => Run::Finished(vec![]),
        Run::Finished(Matches::Exhaustive(v)) => Run::Finished(v),
        _ => {
            return Err(InputError::new(
                "$",
                "unexpected exhaustive matcher outcome",
            ))
        }
    })
}
fn term(t: &Term, bindings: &BTreeMap<String, Value>) -> Option<Value> {
    match t {
        Term::Const(c) => Some(Value::Const(c.clone())),
        Term::Var(v) => bindings.get(v).cloned(),
    }
}
fn check_inputs(goal: &ReadOnlyGoal, spec: &CheckedReadOnlySpec) -> Result<Ref, InputError> {
    if goal.spec.format != ReadOnlySpec::FORMAT
        || goal.spec.digest != spec.digest
        || goal.ids.schema != spec.catalogue
    {
        return Err(InputError::new(
            "$.goal",
            "goal specification or schema mismatch",
        ));
    }
    Ok(Ref {
        format: ReadOnlyGoal::FORMAT.into(),
        digest: doc_digest(goal)?,
    })
}
#[derive(Serialize, Deserialize)]
pub(in crate::world) struct NullDoc {
    pub(in crate::world) frontier: BTreeMap<String, Value>,
    #[serde(with = "tc::digest_hex")]
    pub(in crate::world) rule: D,
    pub(in crate::world) slot: String,
}
impl WireDoc for NullDoc {
    const FORMAT: &'static str = "brix.world.chase-null@1";
}

fn find_with_seed(
    instance: &super::Instance,
    p: &CheckedPattern,
    seed: BTreeMap<String, Value>,
    engine: Engine,
    m: &mut Meter,
) -> Result<Run<Vec<Match>>, InputError> {
    let q = Query {
        mode: Mode::Arbitrary,
        require: Require::All,
        seed,
    };
    Ok(match find(instance, p, &q, engine, m)?.result {
        Run::Unfinished(s) => Run::Unfinished(s),
        Run::Finished(Matches::NoMatch) => Run::Finished(vec![]),
        Run::Finished(Matches::Exhaustive(v)) => Run::Finished(v),
        _ => {
            return Err(InputError::new(
                "$",
                "unexpected exhaustive matcher outcome",
            ))
        }
    })
}
fn ground_rows(
    cat: &Catalogue,
    rows: &crate::world::transition_preview::Rows,
) -> Result<Vec<SymRow>, InputError> {
    rows.iter()
        .map(|(id, fields)| {
            let signature = cat
                .value_fields(&id.relation)
                .ok_or_else(|| InputError::new("$.rows", "unknown relation"))?;
            let fields = fields
                .iter()
                .map(|(name, text)| {
                    Ok((
                        name.clone(),
                        Value::Const(
                            Const::new(signature[name].clone(), text.clone())
                                .map_err(|e| InputError::new("$.rows", format!("{e}")))?,
                        ),
                    ))
                })
                .collect::<Result<_, InputError>>()?;
            Ok(SymRow {
                id: RowKey {
                    relation: id.relation.clone(),
                    key: Value::Const(Const::key(&id.relation, &id.key)),
                },
                fields,
            })
        })
        .collect()
}
type ProducedHead = (Vec<SymRow>, Vec<ReadOnlyBirth>);
type ChaseTrigger = (ReadOnlyEvent, Vec<SymRow>, Lease, Lease);

fn produce_head(
    rule: &CheckedRule,
    witness: &Match,
    m: &Meter,
) -> Result<Run<ProducedHead>, InputError> {
    let mut bindings = witness.bindings.clone();
    let mut preimage = NullDoc {
        frontier: rule
            .head
            .pattern()
            .vars
            .keys()
            .filter_map(|v| witness.bindings.get(v).map(|x| (v.clone(), x.clone())))
            .collect(),
        rule: rule.id,
        slot: String::new(),
    };
    let mut births = Vec::new();
    for (slot, sort) in &rule.exists {
        preimage.slot.clone_from(slot);
        // Birth metadata is already charged in the final log. Preflight its
        // digest input now, but do not charge the same metadata a second time.
        let bytes = match encode_generated_doc(&preimage, m)? {
            Run::Finished(bytes) => bytes,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        let birth = doc_digest_of_bytes(NullDoc::FORMAT, &bytes);
        let null = Null {
            sort: sort.clone(),
            birth,
        };
        bindings.insert(slot.clone(), Value::Null(null.clone()));
        births.push(ReadOnlyBirth {
            null,
            rule: rule.id,
            slot: slot.clone(),
            frontier: preimage.frontier.clone(),
        });
    }
    let mut rows = Vec::new();
    for atom in rule.head.pattern().rows.values() {
        let get = |t: &Term| {
            term(t, &bindings).ok_or_else(|| InputError::new("$.head", "unbound head variable"))
        };
        rows.push(SymRow {
            id: RowKey {
                relation: atom.relation.clone(),
                key: get(&atom.key)?,
            },
            fields: atom
                .fields
                .iter()
                .map(|(f, t)| Ok((f.clone(), get(t)?)))
                .collect::<Result<_, InputError>>()?,
        });
    }
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(Run::Finished((rows, births)))
}
/// Derive one active trigger, respecting full-before-existential priority.
fn next_trigger(
    cat: &Catalogue,
    rows: &[SymRow],
    spec: &CheckedReadOnlySpec,
    engine: Engine,
    pending: &mut Option<(D, Match)>,
    m: &mut Meter,
) -> Result<Run<Option<ChaseTrigger>>, InputError> {
    if let Err(l) = m.charge(Limit::Work, 1 + rows.len() as u64) {
        return Ok(Run::Unfinished(stop(l, vec![])));
    }
    let _instance_lease = match m.reserve(Limit::Rows, rows.len() as u64) {
        Ok(v) => v,
        Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
    };
    let instance = super::Instance::new(cat, rows.to_vec())?;
    for rule in &spec.rules {
        let matches = match find_with_seed(&instance, &rule.body, BTreeMap::new(), engine, m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        for witness in matches {
            let seed = rule
                .head
                .pattern()
                .vars
                .keys()
                .filter_map(|v| witness.bindings.get(v).map(|x| (v.clone(), x.clone())))
                .collect();
            let head = match find_with_seed(&instance, &rule.head, seed, engine, m)? {
                Run::Finished(v) => v,
                Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            };
            if !head.is_empty() {
                continue;
            }
            *pending = Some((rule.id, witness.clone()));
            if let Err(l) = m.charge(Limit::Firings, 1) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let row_lease = match m.reserve(
                Limit::Rows,
                (rule.head.pattern().rows.len() as u64).saturating_mul(2),
            ) {
                Ok(v) => v,
                Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
            };
            let null_lease = match m.reserve(Limit::Nulls, rule.exists.len() as u64) {
                Ok(v) => v,
                Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
            };
            let (produced, births) = match produce_head(rule, &witness, m)? {
                Run::Finished(head) => head,
                Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            };
            return Ok(Run::Finished(Some((
                ReadOnlyEvent::Fire {
                    rule: rule.id,
                    witness,
                    produced: produced.clone(),
                    births,
                },
                produced,
                row_lease,
                null_lease,
            ))));
        }
    }
    Ok(Run::Finished(None))
}
// Independent, direct Cartesian matcher used by replay and pinned finish. It
// does not call the production indexed/scan matcher or trust its results.
fn independent_matches(
    rows: &[SymRow],
    p: &CheckedPattern,
    seed: BTreeMap<String, Value>,
    m: &mut Meter,
) -> Result<Run<Vec<Match>>, InputError> {
    fn walk(
        rows: &[SymRow],
        p: &Pattern,
        labels: &[(&String, &Atom)],
        index: usize,
        state: Match,
        out: &mut Vec<Match>,
        m: &mut Meter,
    ) -> Result<(), Limit> {
        m.charge(Limit::Work, 1)?;
        let Match {
            bindings,
            rows: selected,
        } = state;
        if index == labels.len() {
            for test in &p.tests {
                m.charge(Limit::Work, 1)?;
                if let Test::Eq { a, b } = test {
                    if term(a, &bindings) != term(b, &bindings) {
                        return Ok(());
                    }
                } else {
                    return Ok(());
                }
            }
            m.charge(Limit::Matches, 1)?;
            out.push(Match {
                rows: selected,
                bindings,
            });
            return Ok(());
        }
        let (label, atom) = labels[index];
        for row in rows {
            // This matcher scans the whole slice; a row from an unrelated
            // relation is scan work but is not a candidate assignment.
            m.charge(Limit::Work, 1)?;
            if row.id.relation != atom.relation {
                continue;
            }
            m.charge(Limit::Attempts, 1)?;
            let mut vars = bindings.clone();
            let mut bind = |t: &Term, v: &Value| match t {
                Term::Const(c) => v == &Value::Const(c.clone()),
                Term::Var(n) => match vars.get(n) {
                    Some(old) => old == v,
                    None => {
                        vars.insert(n.clone(), v.clone());
                        true
                    }
                },
            };
            if !bind(&atom.key, &row.id.key)
                || !atom
                    .fields
                    .iter()
                    .all(|(f, t)| row.fields.get(f).is_some_and(|v| bind(t, v)))
            {
                continue;
            }
            let mut picked = selected.clone();
            picked.insert(label.clone(), row.id.clone());
            m.enter()?;
            let state = Match {
                rows: picked,
                bindings: vars,
            };
            let result = walk(rows, p, labels, index + 1, state, out, m);
            m.leave();
            result?;
        }
        Ok(())
    }
    let labels: Vec<_> = p.pattern().rows.iter().collect();
    let mut out = Vec::new();
    if let Err(l) = walk(
        rows,
        p.pattern(),
        &labels,
        0,
        Match {
            rows: BTreeMap::new(),
            bindings: seed,
        },
        &mut out,
        m,
    ) {
        return Ok(Run::Unfinished(stop(l, out)));
    }
    out.sort();
    Ok(Run::Finished(out))
}
fn independent_next(
    rows: &[SymRow],
    spec: &CheckedReadOnlySpec,
    charge_firing: bool,
    pending: &mut Option<(D, Match)>,
    m: &mut Meter,
) -> Result<Run<Option<ChaseTrigger>>, InputError> {
    for rule in &spec.rules {
        let bodies = match independent_matches(rows, &rule.body, BTreeMap::new(), m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        for witness in bodies {
            let seed = rule
                .head
                .pattern()
                .vars
                .keys()
                .filter_map(|v| witness.bindings.get(v).map(|x| (v.clone(), x.clone())))
                .collect();
            let heads = match independent_matches(rows, &rule.head, seed, m)? {
                Run::Finished(v) => v,
                Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            };
            if !heads.is_empty() {
                continue;
            }
            *pending = Some((rule.id, witness.clone()));
            if charge_firing {
                if let Err(l) = m.charge(Limit::Firings, 1) {
                    return Ok(Run::Unfinished(stop(l, vec![])));
                }
            }
            let row_lease = match m.reserve(
                Limit::Rows,
                (rule.head.pattern().rows.len() as u64).saturating_mul(2),
            ) {
                Ok(v) => v,
                Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
            };
            let null_lease = match m.reserve(Limit::Nulls, rule.exists.len() as u64) {
                Ok(v) => v,
                Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
            };
            let (produced, births) = match produce_head(rule, &witness, m)? {
                Run::Finished(head) => head,
                Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            };
            return Ok(Run::Finished(Some((
                ReadOnlyEvent::Fire {
                    rule: rule.id,
                    witness,
                    produced: produced.clone(),
                    births,
                },
                produced,
                row_lease,
                null_lease,
            ))));
        }
    }
    Ok(Run::Finished(None))
}
fn denial_issues(index: usize, found: &[Match]) -> impl Iterator<Item = ReadOnlyIssue> + '_ {
    found.iter().map(move |witness| ReadOnlyIssue::Denial {
        index,
        witness: witness.clone(),
    })
}
/// The violations among the matches a stopped enumeration had already found.
fn equality_issues<'a>(
    egd: &'a ReadOnlyEgd,
    index: usize,
    found: &'a [Match],
) -> impl Iterator<Item = ReadOnlyIssue> + 'a {
    found.iter().filter_map(move |witness| {
        let a = term(&egd.a, &witness.bindings)?;
        let b = term(&egd.b, &witness.bindings)?;
        (a != b).then(|| ReadOnlyIssue::Equality {
            index,
            witness: witness.clone(),
            a,
            b,
        })
    })
}
fn finish_for_instance(
    instance: &super::Instance,
    spec: &CheckedReadOnlySpec,
    issues: &mut Vec<ReadOnlyIssue>,
    m: &mut Meter,
) -> Result<Run<ReadOnlyFinish>, InputError> {
    for (i, p) in spec.denials.iter().enumerate() {
        let found = match matches_all(instance, p, m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => {
                issues.extend(denial_issues(i, &s.found));
                return Ok(Run::Unfinished(s));
            }
        };
        for witness in found {
            issues.push(ReadOnlyIssue::Denial { index: i, witness });
        }
    }
    for (i, p) in spec.equalities.iter().enumerate() {
        let found = match matches_all(instance, p, m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => {
                issues.extend(equality_issues(&spec.spec.equalities[i], i, &s.found));
                return Ok(Run::Unfinished(s));
            }
        };
        for witness in found {
            if let Err(l) = m.charge(Limit::Work, 1) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let a = term(&spec.spec.equalities[i].a, &witness.bindings)
                .ok_or_else(|| InputError::new("$.equality", "unbound term"))?;
            let b = term(&spec.spec.equalities[i].b, &witness.bindings)
                .ok_or_else(|| InputError::new("$.equality", "unbound term"))?;
            if a != b {
                issues.push(ReadOnlyIssue::Equality {
                    index: i,
                    witness,
                    a,
                    b,
                });
            }
        }
    }
    Ok(Run::Finished(if issues.is_empty() {
        ReadOnlyFinish::Satisfied
    } else {
        ReadOnlyFinish::Remaining(issues.clone())
    }))
}
fn independent_finish(
    rows: &[SymRow],
    spec: &CheckedReadOnlySpec,
    issues: &mut Vec<ReadOnlyIssue>,
    m: &mut Meter,
) -> Result<Run<ReadOnlyFinish>, InputError> {
    for (i, p) in spec.denials.iter().enumerate() {
        let found = match independent_matches(rows, p, BTreeMap::new(), m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => {
                issues.extend(denial_issues(i, &s.found));
                return Ok(Run::Unfinished(s));
            }
        };
        for witness in found {
            issues.push(ReadOnlyIssue::Denial { index: i, witness });
        }
    }
    for (i, p) in spec.equalities.iter().enumerate() {
        let found = match independent_matches(rows, p, BTreeMap::new(), m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => {
                issues.extend(equality_issues(&spec.spec.equalities[i], i, &s.found));
                return Ok(Run::Unfinished(s));
            }
        };
        for witness in found {
            if let Err(l) = m.charge(Limit::Work, 1) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let a = term(&spec.spec.equalities[i].a, &witness.bindings)
                .ok_or_else(|| InputError::new("$.equality", "unbound term"))?;
            let b = term(&spec.spec.equalities[i].b, &witness.bindings)
                .ok_or_else(|| InputError::new("$.equality", "unbound term"))?;
            if a != b {
                issues.push(ReadOnlyIssue::Equality {
                    index: i,
                    witness,
                    a,
                    b,
                });
            }
        }
    }
    Ok(Run::Finished(if issues.is_empty() {
        ReadOnlyFinish::Satisfied
    } else {
        ReadOnlyFinish::Remaining(issues.clone())
    }))
}

/// Check the byte budget of an internal chase document before allocating its
/// canonical encoding. For the log and null preimage, compact JSON uses the
/// same escaping and tokens; sorting keys changes order, not length.
/// Only an interruption from this counting sink is a byte stop.
pub(super) fn encode_generated_doc<T: WireDoc>(
    body: &T,
    m: &Meter,
) -> Result<Run<Vec<u8>>, InputError> {
    struct BoundedSize {
        remaining: usize,
        exhausted: bool,
    }

    impl Write for BoundedSize {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let Some(remaining) = self.remaining.checked_sub(buf.len()) else {
                self.exhausted = true;
                return Err(io::Error::other("generated log byte limit exceeded"));
            };
            self.remaining = remaining;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let remaining = m.limits().bytes - m.used().bytes;
    let cap = remaining.min(WireLimits::V1.max_bytes as u64) as usize;
    let mut size = BoundedSize {
        remaining: cap,
        exhausted: false,
    };
    match serde_json::to_writer(
        &mut size,
        &Doc {
            format: T::FORMAT.into(),
            body,
        },
    ) {
        Ok(()) => (),
        Err(e) if size.exhausted && e.is_io() => {
            return Ok(Run::Unfinished(stop(Limit::Bytes, vec![])));
        }
        Err(e) => return Err(InputError::new("$", e.to_string())),
    }

    // Preserve the canonical codec's strict validation for in-bound documents.
    let bytes = encode_doc(body)?;
    debug_assert_eq!(bytes.len(), cap - size.remaining);
    Ok(Run::Finished(bytes))
}

#[derive(Clone)]
struct Occurrence {
    row: SymRow,
    support: BTreeSet<ReadOnlyOrigin>,
}
#[derive(Serialize, Deserialize)]
struct EgdConstraintDoc {
    kind: String,
    body: ReadOnlyEgd,
}
impl WireDoc for EgdConstraintDoc {
    const FORMAT: &'static str = "brix.world.constraint@1";
}
fn ordered_support(support: BTreeSet<ReadOnlyOrigin>) -> Vec<ReadOnlyOrigin> {
    let mut support: Vec<_> = support.into_iter().collect();
    support.sort_by_cached_key(|origin| canonical_json(origin).expect("origin is serializable"));
    support
}
#[derive(Clone)]
struct EqualityCandidate {
    cause: ReadOnlyEqualityCause,
    a: Value,
    b: Value,
}

/// Rebuild FD candidates from all labelled occurrences, including collisions
/// created by earlier re-keying. The support includes prior substitutions.
fn fd_candidate(
    occ: &[Occurrence],
    seen: &mut Option<EqualityCandidate>,
    m: &mut Meter,
) -> Result<Run<Option<EqualityCandidate>>, InputError> {
    type CandidateOrder = (String, Value, String, Value, Value, Vec<u8>);
    let mut best: Option<(CandidateOrder, EqualityCandidate)> = None;
    let mut groups: BTreeMap<&RowKey, Vec<&Occurrence>> = BTreeMap::new();
    for o in occ {
        if let Err(l) = m.charge(Limit::Work, 1) {
            return Ok(Run::Unfinished(stop(l, vec![])));
        }
        groups.entry(&o.row.id).or_default().push(o);
    }
    for group in groups.values() {
        for (i, left) in group.iter().enumerate() {
            for right in &group[i + 1..] {
                if let Err(l) = m.charge(Limit::Work, 1) {
                    return Ok(Run::Unfinished(stop(l, vec![])));
                }
                for (field, a) in &left.row.fields {
                    let Some(b) = right.row.fields.get(field) else {
                        return Err(InputError::new("$.target", "same-key rows differ in shape"));
                    };
                    if a == b {
                        continue;
                    }
                    if a.sort() != b.sort() {
                        return Err(InputError::new(
                            "$.target",
                            "equality operands have different sorts",
                        ));
                    }
                    let (a, b) = if a < b {
                        (a.clone(), b.clone())
                    } else {
                        (b.clone(), a.clone())
                    };
                    if let Err(l) = m.charge(
                        Limit::Work,
                        1 + (left.support.len() + right.support.len()) as u64,
                    ) {
                        return Ok(Run::Unfinished(stop(l, vec![])));
                    }
                    let support: BTreeSet<_> =
                        left.support.union(&right.support).cloned().collect();
                    let support = ordered_support(support);
                    let bytes = canonical_json(&support)?;
                    let key = (
                        left.row.id.relation.clone(),
                        left.row.id.key.clone(),
                        field.clone(),
                        a.clone(),
                        b.clone(),
                        bytes,
                    );
                    let candidate = EqualityCandidate {
                        cause: ReadOnlyEqualityCause::KeyFd {
                            relation: left.row.id.relation.clone(),
                            key: left.row.id.key.clone(),
                            field: field.clone(),
                            support,
                        },
                        a,
                        b,
                    };
                    if best.as_ref().is_none_or(|(old, _)| key < *old) {
                        *seen = Some(candidate.clone());
                        best = Some((key, candidate));
                    }
                }
            }
        }
    }
    Ok(Run::Finished(best.map(|(_, v)| v)))
}
// Replay rebuilds an independently grouped FD index from the retained
// occurrences, instead of using the producer's pairwise traversal.
fn independent_fd(
    occ: &[Occurrence],
    seen: &mut Option<EqualityCandidate>,
    m: &mut Meter,
) -> Result<Run<Option<EqualityCandidate>>, InputError> {
    type GroupedValue<'a> = (&'a Value, &'a BTreeSet<ReadOnlyOrigin>);
    let mut groups: BTreeMap<(String, Value, String), Vec<GroupedValue<'_>>> = BTreeMap::new();
    for o in occ {
        for (field, value) in &o.row.fields {
            if let Err(l) = m.charge(Limit::Work, 1) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            groups
                .entry((
                    o.row.id.relation.clone(),
                    o.row.id.key.clone(),
                    field.clone(),
                ))
                .or_default()
                .push((value, &o.support));
        }
    }
    for ((relation, key, field), items) in groups {
        let mut best: Option<(Value, Value, Vec<u8>, Vec<ReadOnlyOrigin>)> = None;
        for (i, (a, sa)) in items.iter().enumerate() {
            for (b, sb) in &items[i + 1..] {
                if let Err(l) = m.charge(Limit::Work, 1) {
                    return Ok(Run::Unfinished(stop(l, vec![])));
                }
                if a == b {
                    continue;
                }
                if a.sort() != b.sort() {
                    return Err(InputError::new(
                        "$.target",
                        "equality operands have different sorts",
                    ));
                }
                let (a, b) = if a < b {
                    ((*a).clone(), (*b).clone())
                } else {
                    ((*b).clone(), (*a).clone())
                };
                if let Err(l) = m.charge(Limit::Work, 1 + (sa.len() + sb.len()) as u64) {
                    return Ok(Run::Unfinished(stop(l, vec![])));
                }
                let support: BTreeSet<_> = sa.union(sb).cloned().collect();
                let support = ordered_support(support);
                let candidate = (a, b, canonical_json(&support)?, support);
                if best.as_ref().is_none_or(|old| {
                    (&candidate.0, &candidate.1, &candidate.2) < (&old.0, &old.1, &old.2)
                }) {
                    *seen = Some(EqualityCandidate {
                        cause: ReadOnlyEqualityCause::KeyFd {
                            relation: relation.clone(),
                            key: key.clone(),
                            field: field.clone(),
                            support: candidate.3.clone(),
                        },
                        a: candidate.0.clone(),
                        b: candidate.1.clone(),
                    });
                    best = Some(candidate);
                }
            }
        }
        if let Some((a, b, _, support)) = best {
            return Ok(Run::Finished(Some(EqualityCandidate {
                cause: ReadOnlyEqualityCause::KeyFd {
                    relation,
                    key,
                    field,
                    support,
                },
                a,
                b,
            })));
        }
    }
    Ok(Run::Finished(None))
}
fn materialize(occ: &[Occurrence]) -> Result<Vec<SymRow>, InputError> {
    let mut map = BTreeMap::<RowKey, SymRow>::new();
    for o in occ {
        if let Some(old) = map.get(&o.row.id) {
            if old != &o.row {
                return Err(InputError::new("$.target", "FD closure incomplete"));
            }
        } else {
            map.insert(o.row.id.clone(), o.row.clone());
        }
    }
    Ok(map.into_values().collect())
}
/// THE one EGD tie-break (C-6 line 156): `(constraint digest, canonical encoded
/// Match bytes)`. The read-only chase, the migration chase and both verifiers
/// select among active EGD witnesses with exactly this key (Astra r3 R21).
pub fn egd_order_key<W: serde::Serialize>(
    constraint: D,
    witness: &W,
) -> Result<(D, Vec<u8>), InputError> {
    Ok((constraint, canonical_json(witness)?))
}

fn egd_candidate(
    cat: &Catalogue,
    rows: &[SymRow],
    occ: &[Occurrence],
    spec: &CheckedReadOnlySpec,
    independent: bool,
    seen: &mut Option<EqualityCandidate>,
    m: &mut Meter,
) -> Result<Run<Option<EqualityCandidate>>, InputError> {
    let _instance_lease = if independent {
        None
    } else {
        Some(match m.reserve(Limit::Rows, rows.len() as u64) {
            Ok(v) => v,
            Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
        })
    };
    let instance = if independent {
        None
    } else {
        Some(super::Instance::new(cat, rows.to_vec())?)
    };
    let mut best: Option<((D, Vec<u8>), EqualityCandidate)> = None;
    for (i, body) in spec.equalities.iter().enumerate() {
        let decl = &spec.spec.equalities[i];
        let id = doc_digest(&EgdConstraintDoc {
            kind: "egd".into(),
            body: decl.clone(),
        })?;
        let witnesses = if independent {
            independent_matches(rows, body, BTreeMap::new(), m)?
        } else {
            find_with_seed(
                instance.as_ref().unwrap(),
                body,
                BTreeMap::new(),
                Engine::Indexed,
                m,
            )?
        };
        let witnesses = match witnesses {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        for witness in witnesses {
            if let Err(l) = m.charge(Limit::Work, 1) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let a = term(&decl.a, &witness.bindings)
                .ok_or_else(|| InputError::new("$.egd", "unbound term"))?;
            let b = term(&decl.b, &witness.bindings)
                .ok_or_else(|| InputError::new("$.egd", "unbound term"))?;
            if a == b {
                continue;
            }
            if a.sort() != b.sort() {
                return Err(InputError::new("$.egd", "unequal sorts"));
            }
            let (a, b) = if a < b { (a, b) } else { (b, a) };
            if let Err(l) = m.charge(Limit::Work, 1 + occ.len() as u64) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let ids: BTreeSet<_> = witness.rows.values().cloned().collect();
            let mut support = BTreeSet::new();
            for o in occ.iter().filter(|o| ids.contains(&o.row.id)) {
                support.extend(o.support.iter().cloned());
            }
            // C-6 (l.156): active egds order by (constraint digest, canonical Match bytes).
            let key = egd_order_key(id, &witness)?;
            let candidate = EqualityCandidate {
                cause: ReadOnlyEqualityCause::Egd {
                    constraint: id,
                    witness,
                    support: ordered_support(support),
                },
                a,
                b,
            };
            if best.as_ref().is_none_or(|(old, _)| key < *old) {
                *seen = Some(candidate.clone());
                best = Some((key, candidate));
            }
        }
    }
    Ok(Run::Finished(best.map(|(_, v)| v)))
}
fn staged_head(
    spec: &CheckedReadOnlySpec,
    event: &ReadOnlyEvent,
    index: u64,
) -> Result<Vec<Occurrence>, InputError> {
    let ReadOnlyEvent::Fire {
        rule,
        witness,
        produced,
        births,
    } = event
    else {
        return Err(InputError::new("$.event", "expected firing"));
    };
    let checked = spec
        .rules
        .iter()
        .find(|r| r.id == *rule)
        .ok_or_else(|| InputError::new("$.event.rule", "unknown rule"))?;
    let mut bindings = witness.bindings.clone();
    for b in births {
        bindings.insert(b.slot.clone(), Value::Null(b.null.clone()));
    }
    let mut labelled = Vec::new();
    for (label, atom) in &checked.head.pattern().rows {
        let get = |t: &Term| {
            term(t, &bindings).ok_or_else(|| InputError::new("$.event", "unbound head term"))
        };
        let row = SymRow {
            id: RowKey {
                relation: atom.relation.clone(),
                key: get(&atom.key)?,
            },
            fields: atom
                .fields
                .iter()
                .map(|(f, t)| Ok((f.clone(), get(t)?)))
                .collect::<Result<_, InputError>>()?,
        };
        labelled.push((row, label.clone()));
    }
    labelled.sort_by(|(a, la), (b, lb)| a.id.cmp(&b.id).then_with(|| la.cmp(lb)));
    if labelled.iter().map(|(r, _)| r).ne(produced.iter()) {
        return Err(InputError::new("$.event", "head occurrence mismatch"));
    }
    Ok(labelled
        .into_iter()
        .map(|(row, label)| Occurrence {
            row,
            support: BTreeSet::from([ReadOnlyOrigin {
                event: index,
                label,
            }]),
        })
        .collect())
}
fn substitute(occ: &mut [Occurrence], from: &Value, to: &Value, event: u64) {
    for o in occ {
        let mut changed = false;
        if &o.row.id.key == from {
            o.row.id.key = to.clone();
            changed = true;
        }
        for value in o.row.fields.values_mut() {
            if value == from {
                *value = to.clone();
                changed = true;
            }
        }
        if changed {
            o.support.insert(ReadOnlyOrigin {
                event,
                label: "~merge".into(),
            });
        }
    }
}

/// What a run has established so far. A stop reports it.
#[derive(Default)]
struct Facts {
    events: Vec<ReadOnlyEvent>,
    /// An equality found and not yet applied, or the terminal clash.
    equality: Option<EqualityCandidate>,
    /// A violated rule body whose firing is not applied yet.
    firing: Option<(D, Match)>,
    issues: Vec<ReadOnlyIssue>,
}

#[derive(Serialize, Deserialize)]
struct DenialConstraintDoc {
    kind: String,
    body: Pattern,
}
impl WireDoc for DenialConstraintDoc {
    const FORMAT: &'static str = "brix.world.constraint@1";
}

fn trigger_id(constraint: D, witness: &Match, pin: Pin) -> TriggerId {
    TriggerId {
        constraint,
        binding: witness.bindings.clone(),
        source: Some(pin),
    }
}

fn contract_cause(cause: &ReadOnlyEqualityCause, schema: D, pin: Pin) -> Cause {
    match cause {
        ReadOnlyEqualityCause::KeyFd {
            relation, field, ..
        } => Cause::KeyFd {
            relation: relation.clone(),
            field: field.clone(),
        },
        ReadOnlyEqualityCause::PathEquation { equation, .. } => Cause::Equation {
            schema,
            equation: *equation,
        },
        ReadOnlyEqualityCause::Egd {
            constraint,
            witness,
            ..
        } => Cause::Trigger(trigger_id(*constraint, witness, pin)),
    }
}

/// Two rigid values forced equal are a `Conflict`; an equality with a null is
/// still an open `Unify`. The clash is scoped to the pinned goal that was
/// chased, never to the original goal at large.
fn report_equality(
    known: &mut Known,
    eq: &EqualityCandidate,
    events: &[ReadOnlyEvent],
    schema: D,
    goal_ref: &Ref,
    pin: Pin,
) -> Result<(), InputError> {
    let cause = contract_cause(&eq.cause, schema, pin);
    let (Value::Const(a), Value::Const(b)) = (&eq.a, &eq.b) else {
        known.obligation(Obligation::Unify {
            cause,
            a: eq.a.clone(),
            b: eq.b.clone(),
        });
        return Ok(());
    };
    let (ReadOnlyEqualityCause::KeyFd { support, .. }
    | ReadOnlyEqualityCause::PathEquation { support, .. }
    | ReadOnlyEqualityCause::Egd { support, .. }) = &eq.cause;
    let mut origins = Vec::new();
    let mut numbers = BTreeSet::new();
    let mut rows = Vec::new();
    for origin in support {
        numbers.insert(origin.event);
        let from = match events.get(origin.event as usize) {
            Some(ReadOnlyEvent::Keep { pin, row }) => {
                rows.push(SourceRow {
                    pin: *pin,
                    id: row.clone(),
                });
                Cause::Frame {
                    pin: *pin,
                    row: row.clone(),
                }
            }
            _ => Cause::Prior {
                event: origin.event,
            },
        };
        if !origins.contains(&from) {
            origins.push(from);
        }
    }
    if matches!(events.last(), Some(ReadOnlyEvent::Conflict { .. })) {
        numbers.insert(events.len() as u64 - 1);
    }
    known.conflict(Conflict {
        trigger: match &cause {
            Cause::Trigger(id) => Some(id.clone()),
            _ => None,
        },
        cause,
        a: a.clone(),
        b: b.clone(),
        origins,
        events: numbers,
        support: source_set(rows)?,
        scope: ConflictScope::UnderInputs {
            goal: goal_ref.clone(),
            target: pin,
            bindings: Vec::new(),
            adoptions: Vec::new(),
        },
    });
    Ok(())
}

fn issue_obligation(
    issue: &ReadOnlyIssue,
    spec: &CheckedReadOnlySpec,
    pin: Pin,
) -> Result<Obligation, InputError> {
    Ok(match issue {
        ReadOnlyIssue::DanglingArrow {
            source,
            arrow,
            target,
        } => Obligation::Dangling {
            row: source.clone(),
            field: arrow.clone(),
            target: target.clone(),
        },
        ReadOnlyIssue::Tgd { rule, witness } => Obligation::Tgd(trigger_id(*rule, witness, pin)),
        ReadOnlyIssue::Denial { index, witness } => {
            let id = doc_digest(&DenialConstraintDoc {
                kind: "denial".into(),
                body: spec.spec.denials[*index].clone(),
            })?;
            Obligation::Denial(trigger_id(id, witness, pin))
        }
        ReadOnlyIssue::Equality {
            index,
            witness,
            a,
            b,
        } => {
            let id = doc_digest(&EgdConstraintDoc {
                kind: "egd".into(),
                body: spec.spec.equalities[*index].clone(),
            })?;
            Obligation::Unify {
                cause: Cause::Trigger(trigger_id(id, witness, pin)),
                a: a.clone(),
                b: b.clone(),
            }
        }
    })
}

impl Facts {
    fn report<T>(
        self,
        run: Run<T>,
        spec: &CheckedReadOnlySpec,
        goal_ref: &Ref,
        pin: Pin,
    ) -> Result<Run<T>, InputError> {
        if matches!(run, Run::Finished(_)) {
            return Ok(run);
        }
        let mut known = Known::default();
        if let Some(eq) = &self.equality {
            report_equality(&mut known, eq, &self.events, spec.catalogue, goal_ref, pin)?;
        }
        if let Some((rule, witness)) = &self.firing {
            known.obligation(Obligation::Tgd(trigger_id(*rule, witness, pin)));
        }
        for issue in &self.issues {
            known.obligation(issue_obligation(issue, spec, pin)?);
        }
        Ok(known.attach(run))
    }
}

fn run(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    proposal: Option<&ReadOnlyLog>,
    engine: Engine,
    m: &mut Meter,
) -> Result<Run<ReadOnlyResult>, InputError> {
    let mut facts = Facts::default();
    let outcome = run_inner(store, goal, spec, proposal, engine, &mut facts, m)?;
    let goal_ref = check_inputs(goal, spec)?;
    facts.report(outcome, spec, &goal_ref, goal.pin)
}

fn run_inner(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    proposal: Option<&ReadOnlyLog>,
    engine: Engine,
    facts: &mut Facts,
    m: &mut Meter,
) -> Result<Run<ReadOnlyResult>, InputError> {
    let goal_ref = check_inputs(goal, spec)?;
    if !store.verify_chase_scope(&goal.ids) {
        return Err(InputError::new(
            "$.goal.ids",
            "world identities are not attested by this store",
        ));
    }
    if proposal.is_some_and(|p| p.goal != goal_ref) {
        return Err(InputError::new("$.log.goal", "goal mismatch"));
    }
    let verified = match scan_at(store, goal.pin, &goal.ids, m)
        .map_err(|_| InputError::new("$.goal.pin", "pin or world identity was not authenticated"))?
    {
        Run::Finished(x) => x,
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
    };
    let _initial_lease = match m.reserve(Limit::Rows, verified.rows().len() as u64) {
        Ok(v) => v,
        Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
    };
    let mut rows = ground_rows(store.catalogue(), verified.rows())?;
    facts.events = verified
        .rows()
        .keys()
        .cloned()
        .map(|row| ReadOnlyEvent::Keep { pin: goal.pin, row })
        .collect();
    let events = &mut facts.events;
    if proposal.is_some_and(|p| p.events.get(..events.len()) != Some(events.as_slice())) {
        return Err(InputError::new(
            "$.log.events",
            "frame differs from pinned world",
        ));
    }
    let mut leases = Vec::new();
    let occurrence_lease = match m.reserve(Limit::Rows, rows.len() as u64) {
        Ok(v) => v,
        Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
    };
    leases.push(occurrence_lease);
    let mut occurrences: Vec<Occurrence> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| Occurrence {
            row: row.clone(),
            support: BTreeSet::from([ReadOnlyOrigin {
                event: i as u64,
                label: "~frame".into(),
            }]),
        })
        .collect();
    let mut contradiction: Option<ReadOnlyFinish> = None;
    loop {
        let pending_fd = if proposal.is_some() {
            independent_fd(&occurrences, &mut facts.equality, m)?
        } else {
            fd_candidate(&occurrences, &mut facts.equality, m)?
        };
        let fd = match pending_fd {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        let mut equality = fd;
        if equality.is_none() {
            rows = materialize(&occurrences)?;
            equality = match references::next_equation(
                store.catalogue(),
                &rows,
                &occurrences,
                &spec.equations,
                m,
            ) {
                Run::Finished(v) => v,
                Run::Unfinished(s) => {
                    return Ok(scope_stop(Run::Unfinished(s), goal_ref, Phase::Equality));
                }
            };
            if equality.is_none() {
                equality = match egd_candidate(
                    store.catalogue(),
                    &rows,
                    &occurrences,
                    spec,
                    proposal.is_some(),
                    &mut facts.equality,
                    m,
                )? {
                    Run::Finished(v) => v,
                    Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
                };
            }
        }
        if let Some(eq) = equality {
            facts.equality = Some(eq.clone());
            let event = match (&eq.a, &eq.b) {
                (Value::Const(a), Value::Const(b)) => ReadOnlyEvent::Conflict {
                    scope: ReadOnlyConflictScope {
                        goal: goal_ref.clone(),
                        target: goal.pin,
                    },
                    cause: eq.cause.clone(),
                    a: a.clone(),
                    b: b.clone(),
                },
                _ => {
                    let representative = if matches!(&eq.a, Value::Const(_)) {
                        eq.a.clone()
                    } else if matches!(&eq.b, Value::Const(_)) {
                        eq.b.clone()
                    } else {
                        eq.a.clone().min(eq.b.clone())
                    };
                    ReadOnlyEvent::Merge {
                        cause: eq.cause.clone(),
                        a: eq.a.clone(),
                        b: eq.b.clone(),
                        representative,
                    }
                }
            };
            if proposal.is_some_and(|p| p.events.get(events.len()) != Some(&event)) {
                return Err(InputError::new(
                    "$.log.events",
                    "missing, incorrect or out-of-priority equality",
                ));
            }
            match &event {
                ReadOnlyEvent::Conflict { scope, cause, a, b } => {
                    contradiction = Some(ReadOnlyFinish::Contradicted {
                        scope: Box::new(scope.clone()),
                        cause: Box::new(cause.clone()),
                        a: a.clone(),
                        b: b.clone(),
                    });
                    events.push(event);
                    break;
                }
                ReadOnlyEvent::Merge {
                    a,
                    b,
                    representative,
                    ..
                } => {
                    if let Err(l) = m.charge(Limit::Unions, 1) {
                        return Ok(Run::Unfinished(stop(l, vec![])));
                    }
                    if let Err(l) = m.charge(Limit::Work, 1 + occurrences.len() as u64) {
                        return Ok(Run::Unfinished(stop(l, vec![])));
                    }
                    let from = if a == representative { b } else { a };
                    substitute(&mut occurrences, from, representative, events.len() as u64);
                    facts.equality = None;
                }
                _ => unreachable!(),
            }
            events.push(event);
            continue;
        }
        let candidate = if proposal.is_some() {
            independent_next(&rows, spec, true, &mut facts.firing, m)?
        } else {
            next_trigger(store.catalogue(), &rows, spec, engine, &mut facts.firing, m)?
        };
        let next = match candidate {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        let Some((event, produced, row_lease, null_lease)) = next else {
            break;
        };
        leases.push(row_lease);
        leases.push(null_lease);
        if proposal.is_some_and(|p| p.events.get(events.len()) != Some(&event)) {
            return Err(InputError::new(
                "$.log.events",
                "missing, incorrect or out-of-priority firing",
            ));
        }
        let occ_lease = match m.reserve(Limit::Rows, produced.len() as u64) {
            Ok(v) => v,
            Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
        };
        leases.push(occ_lease);
        occurrences.extend(staged_head(spec, &event, events.len() as u64)?);
        events.push(event);
        facts.firing = None;
    }
    if proposal.is_some_and(|p| p.events.len() != events.len()) {
        return Err(InputError::new(
            "$.log.events",
            "extra events after saturation",
        ));
    }
    let finish = if let Some(contradiction) = contradiction {
        contradiction
    } else {
        match references::missing_targets(store.catalogue(), &rows, &mut facts.issues, m) {
            Run::Finished(()) => (),
            Run::Unfinished(s) => {
                return Ok(scope_stop(Run::Unfinished(s), goal_ref, Phase::Finish));
            }
        }
        let checked_finish = if proposal.is_some() {
            independent_finish(&rows, spec, &mut facts.issues, m)?
        } else {
            if let Err(l) = m.charge(Limit::Work, 1 + rows.len() as u64) {
                return Ok(Run::Unfinished(stop(l, vec![])));
            }
            let _finish_lease = match m.reserve(Limit::Rows, rows.len() as u64) {
                Ok(v) => v,
                Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
            };
            let instance = super::Instance::new(store.catalogue(), rows.clone())?;
            finish_for_instance(&instance, spec, &mut facts.issues, m)?
        };
        match checked_finish {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        }
    };
    let log = ReadOnlyLog {
        goal: goal_ref,
        events: std::mem::take(&mut facts.events),
    };
    let interrupted = match encode_generated_doc(&log, m)? {
        Run::Finished(bytes) => m
            .charge(Limit::Bytes, bytes.len() as u64)
            .err()
            .map(|l| stop(l, vec![])),
        Run::Unfinished(s) => Some(s),
    };
    if let Some(s) = interrupted {
        facts.events = log.events;
        return Ok(Run::Unfinished(s));
    }
    Ok(Run::Finished(ReadOnlyResult {
        log,
        target: rows,
        finish,
    }))
}
/// Produce a bounded symbolic target. It is not a publication authority.
pub fn read_only_chase(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    m: &mut Meter,
) -> Result<Run<ReadOnlyResult>, InputError> {
    let input = check_inputs(goal, spec)?;
    Ok(scope_stop(
        run(store, goal, spec, None, Engine::Indexed, m)?,
        input,
        Phase::TargetBody,
    ))
}
/// Check a proposed log against separately supplied goal and pin, re-enumerating every trigger.
pub fn verify_read_only_log(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    log: &ReadOnlyLog,
    m: &mut Meter,
) -> Result<Run<ReadOnlyResult>, InputError> {
    let input = check_inputs(goal, spec)?;
    Ok(scope_stop(
        run(store, goal, spec, Some(log), Engine::Scan, m)?,
        input,
        Phase::TargetBody,
    ))
}
/// Check the exact pinned rows, without treating a simulated target as published.
fn check_goal_inner(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    issues: &mut Vec<ReadOnlyIssue>,
    m: &mut Meter,
) -> Result<Run<ReadOnlyFinish>, InputError> {
    check_inputs(goal, spec)?;
    if !store.verify_chase_scope(&goal.ids) {
        return Err(InputError::new(
            "$.goal.ids",
            "world identities are not attested by this store",
        ));
    }
    let verified = match scan_at(store, goal.pin, &goal.ids, m)
        .map_err(|_| InputError::new("$.goal.pin", "pin or world identity was not authenticated"))?
    {
        Run::Finished(x) => x,
        Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
    };
    let _rows_lease = match m.reserve(Limit::Rows, verified.rows().len() as u64) {
        Ok(v) => v,
        Err(l) => return Ok(Run::Unfinished(stop(l, vec![]))),
    };
    let rows = ground_rows(store.catalogue(), verified.rows())?;
    for rule in &spec.rules {
        let bodies = match independent_matches(&rows, &rule.body, BTreeMap::new(), m)? {
            Run::Finished(v) => v,
            Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
        };
        for witness in bodies {
            let seed = rule
                .head
                .pattern()
                .vars
                .keys()
                .filter_map(|v| witness.bindings.get(v).map(|x| (v.clone(), x.clone())))
                .collect();
            let heads = match independent_matches(&rows, &rule.head, seed, m)? {
                Run::Finished(v) => v,
                Run::Unfinished(s) => return Ok(Run::Unfinished(s)),
            };
            if heads.is_empty() {
                issues.push(ReadOnlyIssue::Tgd {
                    rule: rule.id,
                    witness,
                });
            }
        }
    }
    independent_finish(&rows, spec, issues, m)
}
/// Independently check all admitted constraints against the actual pinned rows.
pub fn check_read_only_goal(
    store: &PinnedStore,
    goal: &ReadOnlyGoal,
    spec: &CheckedReadOnlySpec,
    m: &mut Meter,
) -> Result<Run<ReadOnlyFinish>, InputError> {
    let input = check_inputs(goal, spec)?;
    let mut facts = Facts::default();
    let outcome = check_goal_inner(store, goal, spec, &mut facts.issues, m)?;
    let outcome = facts.report(outcome, spec, &input, goal.pin)?;
    Ok(scope_stop(outcome, input, Phase::Finish))
}
