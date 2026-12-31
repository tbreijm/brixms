//! Re-derive what a goal-carrying request must carry. The retained goal, its
//! source pins and any adoption chain are resolved against authenticated
//! ancestors of the base. A finish must then equal the read-only spec and the
//! final obligations derived here, so a caller-supplied subset never passes.
use std::collections::{BTreeMap, BTreeSet};

use super::{keys, text};
use crate::dpo::GRows;
use crate::gate::GSchema;
use crate::json::{canon, OErr, J};
use crate::matcher::Work;
use crate::migrate::{self, Adoption, Chase, Replayed, StTrigger};
use crate::model::{
    self, dec_pin, dec_ref, digest, doc_digest, enc_pattern, hex, Atom, Attr, Const, Digest32,
    Pattern, Pin, Sort, Term,
};
use crate::plan::{self, const_atom, one_row, Obligation, Spec};
use crate::policy::{enc_schema, Schema2};

const AT: &str = "$.record.request.intent";
const GOAL: &str = "brix.world.migration-goal@1";
const SPEC: &str = "brix.world.migration-spec@1";
const LOG: &str = "brix.world.chase-log@1";
const ADOPTION: &str = "brix.world.binding-adoption@1";
const PATTERN: &str = "brix.world.pattern@1";

/// The base and its ancestors, authenticated by the caller: every digest is on
/// the hash chain that ends at the base, and every row set rebuilds its pin.
pub(crate) struct Past {
    manifest: Digest32,
    digests: BTreeMap<u64, Digest32>,
    rows: BTreeMap<u64, GRows>,
}

impl Past {
    pub(crate) fn new(base: &Pin, rows: GRows) -> Self {
        Self {
            manifest: base.manifest_digest,
            digests: BTreeMap::from([(base.revision_seq, base.revision_digest)]),
            rows: BTreeMap::from([(base.revision_seq, rows)]),
        }
    }

    pub(crate) fn insert(&mut self, pin: &Pin, rows: Option<GRows>) {
        self.digests.insert(pin.revision_seq, pin.revision_digest);
        if let Some(rows) = rows {
            self.rows.insert(pin.revision_seq, rows);
        }
    }

    fn at(&self, pin: &Pin) -> Out<&GRows> {
        if pin.manifest_digest != self.manifest
            || self.digests.get(&pin.revision_seq) != Some(&pin.revision_digest)
        {
            return no("intent_pin_is_not_an_authenticated_ancestor");
        }
        self.rows
            .get(&pin.revision_seq)
            .ok_or_else(|| No::Refused("intent_pin_rows_not_supplied".into()))
    }
}

pub(crate) struct Meters<'a> {
    pub(crate) work: &'a mut Work,
    pub(crate) firings: &'a mut Work,
    pub(crate) unions: &'a mut Work,
}

impl Meters<'_> {
    fn charge(&mut self, units: usize) -> Out<()> {
        if self.work.charge(units as u64) {
            Ok(())
        } else {
            Err(No::Halt(OErr::new(AT, "work")))
        }
    }
}

enum No {
    Refused(String),
    Halt(OErr),
}
type Out<T> = Result<T, No>;

fn no<T>(why: &str) -> Out<T> {
    Err(No::Refused(why.into()))
}
fn need(condition: bool, why: &str) -> Out<()> {
    condition
        .then_some(())
        .ok_or_else(|| No::Refused(why.into()))
}
impl From<OErr> for No {
    fn from(e: OErr) -> Self {
        No::Halt(e)
    }
}
impl From<plan::Stop> for No {
    fn from(e: plan::Stop) -> Self {
        match e {
            plan::Stop::Limit(limit) => No::Halt(OErr::new(AT, limit)),
            plan::Stop::Invalid(why) => No::Refused(format!("intent_goal_invalid:{why}")),
        }
    }
}
impl From<migrate::Stop> for No {
    fn from(e: migrate::Stop) -> Self {
        let limit = match e {
            migrate::Stop::Work => "work",
            migrate::Stop::Firings => "firings",
            migrate::Stop::Unions => "unions",
            migrate::Stop::Invalid(why) => {
                return No::Refused(format!("intent_assignment_invalid:{why}"))
            }
        };
        No::Halt(OErr::new(AT, limit))
    }
}

fn array<'a>(j: &'a J, key: &str) -> Out<&'a [J]> {
    match j.get(key) {
        Some(J::Arr(items)) => Ok(items),
        _ => no("intent_shape_invalid"),
    }
}

/// A list omitted from the wire when empty.
fn optional<'a>(j: &'a J, key: &str) -> Out<&'a [J]> {
    match j.get(key) {
        None => Ok(&[]),
        Some(J::Arr(items)) if !items.is_empty() => Ok(items),
        _ => no("intent_shape_invalid"),
    }
}

fn string(j: &J, key: &str) -> Out<String> {
    text(j.get(key))
        .map(str::to_owned)
        .ok_or_else(|| No::Refused("intent_shape_invalid".into()))
}

fn ascending<T: Ord>(items: &[T]) -> bool {
    items.windows(2).all(|w| w[0] < w[1])
}

/// Set members are stored in strict order, which also makes them distinct.
fn by_name(items: &[J]) -> Out<()> {
    let names = items
        .iter()
        .map(|item| string(item, "name"))
        .collect::<Out<Vec<_>>>()?;
    need(ascending(&names), "intent_goal_sets_not_canonical")
}

fn catalogue_schema(policy: &Schema2) -> Result<GSchema, OErr> {
    GSchema::decode(
        enc_schema(policy)
            .get("catalogue")
            .expect("encoded catalogue"),
    )
}

/// Structural admission of the goal at `base`. Returns its source pins, origin
/// first and then by revision.
fn admit_goal(goal: &J, spec: &Spec, schema: &GSchema, base: &Pin) -> Out<Vec<Pin>> {
    if !keys(
        goal,
        &["origin", "dest_origin", "enrolled", "spec"],
        &["spec_ref"],
    ) {
        return no("intent_goal_shape_invalid");
    }
    let body = goal.get("spec").expect("checked goal shape");
    if !keys(
        body,
        &["rewires"],
        &[
            "refutation_profile",
            "egd_order",
            "target_births",
            "revise",
            "retire",
            "st",
            "target_tgds",
            "egds",
            "denials",
        ],
    ) {
        return no("intent_goal_shape_invalid");
    }
    // The equality-refutation profile only adds evidence to a contradiction.
    // The trace profile also changes generated keys, which this chase does
    // not reproduce.
    if !matches!(body.get("refutation_profile"), None | Some(J::Str(_)))
        || text(body.get("refutation_profile")).is_some_and(|p| p != "lean_fd_v1")
    {
        return no("intent_refutation_profile_unsupported");
    }
    if let Some(named) = goal.get("spec_ref") {
        let named = dec_ref(named, AT)?;
        need(
            named.format == SPEC && named.digest == doc_digest(SPEC, body),
            "intent_spec_does_not_match_its_address",
        )?;
    }
    let origin = dec_pin(goal.get("origin").expect("checked goal shape"), AT)?;
    let dest = dec_pin(goal.get("dest_origin").expect("checked goal shape"), AT)?;
    need(
        origin == dest && origin.manifest_digest == base.manifest_digest,
        "intent_goal_is_outside_this_world",
    )?;
    let members = array(goal, "enrolled")?;
    need(
        ascending(&members.iter().map(canon).collect::<Vec<_>>()),
        "intent_goal_sets_not_canonical",
    )?;
    let mut enrolled = members
        .iter()
        .map(|pin| dec_pin(pin, AT))
        .collect::<Result<Vec<_>, _>>()?;
    enrolled.sort_by_key(|pin| pin.revision_seq);
    let mut pins = vec![origin];
    pins.extend(enrolled);
    need(
        pins.windows(2)
            .all(|w| w[0].revision_seq < w[1].revision_seq),
        "intent_enrolled_pins_invalid",
    )?;

    let (st, tgds, egds, denials) = (
        optional(body, "st")?,
        optional(body, "target_tgds")?,
        optional(body, "egds")?,
        optional(body, "denials")?,
    );
    for named in [st, tgds, egds, denials] {
        by_name(named)?;
    }
    array(body, "rewires")?;
    optional(body, "revise")?;
    optional(body, "retire")?;
    need(
        ascending(&spec.rewires) && ascending(&spec.revise) && ascending(&spec.retire),
        "intent_goal_sets_not_canonical",
    )?;
    let victims: BTreeSet<_> = spec.rewires.iter().map(|(victim, _)| victim).collect();
    let revised: BTreeSet<_> = spec.revise.iter().map(|(row, _)| row).collect();
    let valid = !(spec.rewires.is_empty() && spec.revise.is_empty() && st.is_empty())
        && (!st.is_empty() || (tgds.is_empty() && egds.is_empty() && denials.is_empty()))
        && victims.len() == spec.rewires.len()
        && revised.len() == spec.revise.len()
        && victims.is_disjoint(&revised)
        && spec.revise.iter().all(|(_, set)| !set.is_empty())
        && spec
            .rewires
            .iter()
            .all(|(v, into)| v.0 == into.0 && !victims.contains(into))
        && spec
            .retire
            .iter()
            .all(|(relation, _, v)| victims.contains(v) && *relation != v.0);
    need(valid, "intent_goal_inconsistent")?;
    for rule in st {
        admit_rule(rule, schema)?;
    }
    Ok(pins)
}

/// Relations, fields and sorts of one source-to-target rule. An empty extent
/// is no reason to skip this check.
fn admit_rule(rule: &J, schema: &GSchema) -> Out<()> {
    const WHY: &str = "intent_rule_is_ill_typed";
    if !keys(
        rule,
        &[
            "name",
            "source_relation",
            "head_relation",
            "slot",
            "key",
            "fields",
        ],
        &[],
    ) {
        return no("intent_goal_shape_invalid");
    }
    let source = string(rule, "source_relation")?;
    let head = string(rule, "head_relation")?;
    need(
        schema.arrows(&source).is_some() && schema.arrows(&head).is_some(),
        WHY,
    )?;
    let sort = |relation: &str, field: &str| {
        let declared = schema.has_attribute(relation, field)
            || schema
                .arrows(relation)
                .is_some_and(|arrows| arrows.contains_key(field));
        declared.then(|| schema.field_sort(relation, field))
    };
    // Row keys and strings are opaque text and join freely.
    let class = |sort: &Sort| match sort {
        Sort::Attr(Attr::Str) | Sort::Key(_) => None,
        Sort::Attr(other) => Some(*other),
    };
    let Some(J::Obj(fields)) = rule.get("fields") else {
        return no("intent_goal_shape_invalid");
    };
    for (field, value) in fields {
        let Some(want) = sort(&head, field) else {
            return no(WHY);
        };
        let agrees = match text(value.get("kind")) {
            Some("const") if keys(value, &["kind", "value"], &[]) => model::valid_const(&Const {
                sort: want,
                text: string(value, "value")?,
            })
            .is_ok(),
            Some("source_key") if keys(value, &["kind"], &[]) => class(&want).is_none(),
            Some("source_field") if keys(value, &["kind", "field"], &[]) => {
                sort(&source, &string(value, "field")?)
                    .is_some_and(|have| class(&have) == class(&want))
            }
            _ => false,
        };
        need(agrees, WHY)?;
    }
    let key = rule.get("key").expect("checked rule shape");
    let valid = match text(key.get("kind")) {
        Some("skolem") => keys(key, &["kind", "prefix"], &[]) && text(key.get("prefix")).is_some(),
        Some("operator") => keys(key, &["kind"], &[]),
        Some("source") if keys(key, &["kind", "field"], &[]) => match key.get("field") {
            Some(J::Null) => true,
            Some(J::Str(field)) => sort(&source, field).is_some(),
            _ => false,
        },
        _ => false,
    };
    need(valid, WHY)
}

struct Goal<'a> {
    body: &'a J,
    spec_body: &'a J,
    /// The goal's content address in wire form.
    address: J,
    spec: Spec,
    schema: GSchema,
    sources: Vec<(u64, GRows)>,
    past: &'a Past,
}

struct Run {
    events: Vec<J>,
    triggers: Vec<StTrigger>,
    replayed: Replayed,
}

impl<'a> Goal<'a> {
    /// Admit the goal at `base` and read every source it names from `past`.
    fn open(
        body: &'a J,
        policy: &Schema2,
        base: &Pin,
        past: &'a Past,
        m: &mut Meters,
    ) -> Out<Self> {
        let Some(spec_body) = body.get("spec") else {
            return no("intent_goal_shape_invalid");
        };
        let schema = catalogue_schema(policy)?;
        let spec = plan::decode_spec(body)?;
        let mut sources = Vec::new();
        for pin in admit_goal(body, &spec, &schema, base)? {
            let rows = past.at(&pin)?;
            m.charge(1 + rows.len())?;
            sources.push((pin.revision_seq, rows.clone()));
        }
        Ok(Self {
            body,
            spec_body,
            address: address(body),
            spec,
            schema,
            sources,
            past,
        })
    }
}

fn address(goal: &J) -> J {
    J::obj(vec![
        ("format", J::s(GOAL)),
        ("digest", J::Str(hex(&doc_digest(GOAL, goal)))),
    ])
}

impl Goal<'_> {
    fn origin(&self) -> &GRows {
        &self.sources[0].1
    }

    /// The current rows with the goal's own replacements applied, which is the
    /// state a migration chase runs over.
    fn repaired(&self, now: &GRows, m: &mut Meters) -> Out<GRows> {
        m.charge(now.len())?;
        // In one world the destination frame is the origin itself.
        Ok(plan::chase_dest(
            self.body,
            &self.schema,
            &self.sources,
            self.origin(),
            now,
            m.work,
        )?)
    }

    /// Validate an assignment and, unless only that is wanted, saturate.
    fn chase(
        &self,
        now: &GRows,
        bindings: &[J],
        adoptions: &[Adoption],
        saturate: bool,
        m: &mut Meters,
    ) -> Out<Option<Run>> {
        let dest = self.repaired(now, m)?;
        let mut chase = Chase::new(
            self.spec_body,
            &self.schema,
            self.origin(),
            &dest,
            bindings,
            adoptions,
            m.work,
            m.firings,
            m.unions,
        )?;
        if !saturate {
            return Ok(None);
        }
        let mut events = Vec::new();
        while let Some(event) = chase.step()? {
            events.push(event);
        }
        Ok(Some(Run {
            events,
            triggers: chase.st_triggers(),
            replayed: chase.finish()?,
        }))
    }

    /// Resolve `refs` at `target` from exactly the retained `docs`.
    fn resolve(&self, refs: &[J], docs: &[J], target: u64, m: &mut Meters) -> Out<Vec<Adoption>> {
        let mut known = BTreeMap::new();
        for doc in docs {
            if !keys(
                doc,
                &[
                    "goal",
                    "base",
                    "prior_bindings",
                    "prior_adoptions",
                    "log",
                    "birth",
                    "requested_value",
                ],
                &[],
            ) {
                return no("intent_adoption_document_malformed");
            }
            if known.insert(doc_digest(ADOPTION, doc), doc).is_some() {
                return no("intent_adoption_document_ambiguous");
            }
        }
        let mut used = BTreeSet::new();
        let adoptions = self.adoptions(refs, &known, target, &mut used, m)?;
        need(
            used.len() == known.len(),
            "intent_adoption_document_unreferenced",
        )?;
        Ok(adoptions)
    }

    /// Resolve an adoption list at `target`. Each document's log is replayed at
    /// its own base under strictly fewer prior adoptions, and the adopted class
    /// must have fired there.
    fn adoptions(
        &self,
        refs: &[J],
        docs: &BTreeMap<Digest32, &J>,
        target: u64,
        used: &mut BTreeSet<Digest32>,
        m: &mut Meters,
    ) -> Out<Vec<Adoption>> {
        let named = refs
            .iter()
            .map(|r| dec_ref(r, AT))
            .collect::<Result<Vec<_>, _>>()?;
        need(
            named.iter().all(|r| r.format == ADOPTION)
                && ascending(&named.iter().map(|r| r.digest).collect::<Vec<_>>()),
            "intent_adoptions_not_canonical",
        )?;
        let mut out = Vec::new();
        for (wire, reference) in refs.iter().zip(&named) {
            let Some(doc) = docs.get(&reference.digest) else {
                return no("intent_adoption_document_missing");
            };
            used.insert(reference.digest);
            let part = |k: &str| doc.get(k).expect("checked adoption shape");
            need(
                canon(part("goal")) == canon(&self.address),
                "intent_adoption_is_for_another_goal",
            )?;
            let prior_refs = array(doc, "prior_adoptions")?;
            need(
                prior_refs.len() < refs.len(),
                "intent_adoption_chain_not_shorter",
            )?;
            let base = dec_pin(part("base"), AT)?;
            need(
                (self.sources[0].0..=target).contains(&base.revision_seq),
                "intent_adoption_base_outside_goal_history",
            )?;
            let rows = self.past.at(&base)?;
            let prior = self.adoptions(prior_refs, docs, base.revision_seq, used, m)?;
            let bindings = array(doc, "prior_bindings")?;
            let run = self
                .chase(rows, bindings, &prior, true, m)?
                .expect("saturating run");
            let birth = digest(part("birth"), AT)?;
            let fired = run.events.iter().any(|event| {
                text(event.get("kind")) == Some("fire")
                    && event.get("birth") == Some(&J::Str(hex(&birth)))
            });
            let log = J::obj(vec![
                ("goal", self.address.clone()),
                ("current", part("base").clone()),
                ("bindings", part("prior_bindings").clone()),
                ("adoptions", part("prior_adoptions").clone()),
                ("events", J::Arr(run.events)),
            ]);
            let claimed = dec_ref(part("log"), AT)?;
            need(
                claimed.format == LOG && claimed.digest == doc_digest(LOG, &log),
                "intent_adoption_log_does_not_replay",
            )?;
            let value = string(doc, "requested_value")?;
            need(
                fired && !value.is_empty(),
                "intent_adopted_class_did_not_fire",
            )?;
            out.push(Adoption {
                birth,
                value,
                adoption: wire.clone(),
            });
        }
        out.sort_by_key(|a| a.birth);
        Ok(out)
    }

    /// Every exact successor follows from its replacement, no victim or
    /// directive survives, revisions hold and demanded rows follow from their
    /// retained sources.
    fn finish_spec(&self, now: &GRows, owed: &[Obligation], run: Option<&Run>) -> Out<J> {
        let schema = &self.schema;
        let none = BTreeMap::new();
        let mut target = Vec::new();
        for ob in owed {
            for into in &ob.intos {
                let Some(fields) = now.get(into) else {
                    return no("intent_replacement_row_is_absent");
                };
                target.push((
                    const_atom(schema, into, fields),
                    const_atom(schema, &ob.successor, &ob.successor_fields),
                ));
            }
        }
        let mut denials = Vec::new();
        for (victim, _) in &self.spec.rewires {
            denials.push(one_row("victim", const_atom(schema, victim, &none)));
            for relation in schema.relation_names() {
                for (arrow, _) in schema
                    .arrows(&relation)
                    .into_iter()
                    .flatten()
                    .filter(|(_, to)| **to == victim.0)
                {
                    let value = Term::Const(Const {
                        sort: Sort::Key(victim.0.clone()),
                        text: victim.1.clone(),
                    });
                    denials.push(Pattern {
                        vars: BTreeMap::from([("k".into(), Sort::Key(relation.clone()))]),
                        ..one_row(
                            "ref",
                            Atom {
                                relation: relation.clone(),
                                key: Term::Var("k".into()),
                                fields: BTreeMap::from([(arrow.clone(), value)]),
                            },
                        )
                    });
                }
            }
        }
        for (row, _) in self.retired() {
            denials.push(one_row("directive", const_atom(schema, row, &none)));
        }
        for (row, set) in &self.spec.revise {
            target.push((const_atom(schema, row, &none), const_atom(schema, row, set)));
            let Some(original) = self.origin().get(row) else {
                return no("intent_revised_row_is_absent");
            };
            for (field, new) in set {
                if let Some(old) = original.get(field).filter(|old| *old != new) {
                    let stale = BTreeMap::from([(field.clone(), old.clone())]);
                    denials.push(one_row("stale", const_atom(schema, row, &stale)));
                }
            }
        }
        if let Some(run) = run {
            for event in &run.events {
                if !matches!(text(event.get("kind")), Some("fire" | "adopted" | "merge")) {
                    continue;
                }
                let id = |k: &str| {
                    let row = event.get(k)?;
                    Some((
                        text(row.get("relation"))?.to_owned(),
                        text(row.get("key"))?.to_owned(),
                    ))
                };
                let (Some(source), Some(row)) = (id("source"), id("row")) else {
                    return no("intent_chase_event_malformed");
                };
                let demanded = run.replayed.demanded.iter().find(|d| d.0 == row);
                if let (Some(d), Some(fields)) = (demanded, self.origin().get(&source)) {
                    target.push((
                        const_atom(schema, &source, fields),
                        const_atom(schema, &d.0, &d.1),
                    ));
                }
            }
        }
        let mut target: Vec<_> = target
            .into_iter()
            .map(|(body, head)| {
                let body = enc_pattern(&one_row("body", body));
                let head = enc_pattern(&one_row("head", head));
                (doc_digest(PATTERN, &head), body, head)
            })
            .collect();
        target.sort_by_key(|t| t.0);
        target.dedup_by(|a, b| a.0 == b.0 && canon(&a.1) == canon(&b.1));
        Ok(J::obj(vec![
            (
                "target",
                J::Arr(
                    target
                        .into_iter()
                        .map(|(_, body, head)| {
                            J::obj(vec![
                                ("body", body),
                                ("head", head),
                                ("exists", J::Obj(vec![])),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("denials", J::Arr(denials.iter().map(enc_pattern).collect())),
            ("equalities", J::Arr(vec![])),
        ]))
    }

    /// Directive rows of the frame, in row order.
    fn retired(&self) -> impl Iterator<Item = (&plan::Id, &BTreeMap<String, String>)> {
        self.origin()
            .iter()
            .filter(|(id, fields)| plan::retires(&self.spec, &self.schema, id, fields))
    }

    /// The final obligations of the goal, never those of a planned diff.
    fn final_goal(
        &self,
        owed: &[Obligation],
        run: Option<&Run>,
        bindings: &[J],
        adoptions: &[Adoption],
    ) -> Out<J> {
        let row = |id: &plan::Id, mut rest: Vec<(&str, J)>| {
            let mut out = vec![("relation", J::s(&id.0)), ("key", J::s(&id.1))];
            out.append(&mut rest);
            J::obj(out)
        };
        let values = |f: &BTreeMap<String, String>| {
            J::Obj(f.iter().map(|(k, v)| (k.clone(), J::s(v))).collect())
        };
        let revised: BTreeMap<_, _> = self.spec.revise.iter().map(|(r, set)| (r, set)).collect();
        let retired: BTreeSet<_> = self.retired().map(|(id, _)| id).collect();
        let victims: BTreeSet<_> = self.spec.rewires.iter().map(|(v, _)| v).collect();
        let released: BTreeSet<_> = owed.iter().map(|o| &o.source).collect();
        let mut frame = Vec::new();
        let mut revisions = Vec::new();
        for (id, fields) in self.origin() {
            if let Some(set) = revised.get(id) {
                let mut want = fields.clone();
                want.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
                revisions.push(row(id, vec![("fields", values(&want))]));
            } else if !released.contains(id) && !victims.contains(id) && !retired.contains(id) {
                frame.push(row(id, vec![("fields", values(fields))]));
            }
        }
        // Items are sets ordered by their stable names.
        let mut absent = BTreeMap::new();
        for (label, ids) in [
            ("retired", &victims),
            ("retired-directive", &retired),
            ("source-released", &released),
        ] {
            for id in ids {
                let item = format!("{label}:{}/{}", id.0, id.1);
                let entry = row(id, vec![("item", J::s(&item))]);
                absent.insert(item, entry);
            }
        }
        let mut present = BTreeMap::new();
        for ob in owed {
            let item = format!("successor:{}/{}", ob.successor.0, ob.successor.1);
            let entry = row(
                &ob.successor,
                vec![
                    ("item", J::s(&item)),
                    ("fields", values(&ob.successor_fields)),
                ],
            );
            present.insert(item, entry);
        }
        let mut st = Vec::new();
        for t in run.iter().flat_map(|r| &r.triggers) {
            let bound = bindings.iter().find_map(|b| {
                (b.get("null")?.get("birth") == Some(&J::Str(hex(&t.birth))))
                    .then(|| text(b.get("value")?.get("text")).map(str::to_owned))?
            });
            let adopted = adoptions.iter().find(|a| a.birth == t.birth);
            // A fixed key identifies the class, so an unrelated row that
            // happens to match cannot stand in for it.
            let (item, key) = match (adopted, bound) {
                (Some(a), _) => (
                    format!("adopted:{}/{}", t.relation, a.value),
                    Some(a.value.clone()),
                ),
                (None, Some(value)) => (format!("bound:{}/{value}", t.relation), Some(value)),
                (None, None) => (
                    format!("st:{}/{}/{}", t.name, t.source.0, t.source.1),
                    t.key.clone(),
                ),
            };
            let mut entry = vec![
                ("item", J::Str(item)),
                ("relation", J::s(&t.relation)),
                ("head", values(&t.head)),
            ];
            entry.extend(key.map(|key| ("key", J::Str(key))));
            st.push(J::obj(entry));
        }
        let mut goal = Vec::new();
        for (kind, items) in [
            ("tgds", optional(self.spec_body, "target_tgds")?.to_vec()),
            ("egds", optional(self.spec_body, "egds")?.to_vec()),
            ("denials", optional(self.spec_body, "denials")?.to_vec()),
            ("revisions", revisions),
            ("st", st),
            ("frame", frame),
            ("absent", absent.into_values().collect()),
            ("present", present.into_values().collect()),
        ] {
            if !items.is_empty() {
                goal.push((kind, J::Arr(items)));
            }
        }
        Ok(J::obj(goal))
    }
}

/// Rows a plan was derived from: sources by revision, frame and current rows.
pub(crate) type PlannedRows<'a> = (&'a [(u64, GRows)], &'a GRows, &'a GRows);

/// The adoptions a plan at `base` relies on, replayed from its retained
/// documents. The rows it was planned from must be those of the pins it names.
/// Without `adopted`, only the rows are checked.
pub(crate) fn planned_adoptions(
    goal: &J,
    adopted: Option<(&[J], &[J])>,
    (sources, frame, now): PlannedRows,
    policy: &Schema2,
    base: &Pin,
    past: &Past,
    m: &mut Meters,
) -> Result<Result<Vec<Adoption>, String>, OErr> {
    let run = |m: &mut Meters| {
        let goal = Goal::open(goal, policy, base, past, m)?;
        need(
            goal.sources == sources && goal.origin() == frame && past.at(base)? == now,
            "plan_rows_are_not_those_of_its_pins",
        )?;
        let Some((refs, docs)) = adopted else {
            return Ok(Vec::new());
        };
        let order: Vec<_> = docs.iter().map(|doc| doc_digest(ADOPTION, doc)).collect();
        need(ascending(&order), "intent_adoptions_not_canonical")?;
        goal.resolve(refs, docs, base.revision_seq, m)
    };
    match run(m) {
        Ok(adoptions) => Ok(Ok(adoptions)),
        Err(No::Refused(why)) => Ok(Err(why)),
        Err(No::Halt(e)) => Err(e),
    }
}

/// `Ok(Err(why))` names the first difference between the request and the
/// intent it retains.
pub(super) fn check(
    purpose: &J,
    intent: &J,
    policy: &Schema2,
    base: &Pin,
    past: &Past,
    m: &mut Meters,
) -> Result<Result<(), String>, OErr> {
    match derive(purpose, intent, policy, base, past, m) {
        Ok(()) => Ok(Ok(())),
        Err(No::Refused(why)) => Ok(Err(why)),
        Err(No::Halt(e)) => Err(e),
    }
}

fn derive(
    purpose: &J,
    intent: &J,
    policy: &Schema2,
    base: &Pin,
    past: &Past,
    m: &mut Meters,
) -> Out<()> {
    if !keys(intent, &["goal"], &["adoption_docs"]) {
        return no("intent_shape_invalid");
    }
    let finishing = text(purpose.get("kind")) == Some("finish");
    let bound = if finishing {
        match purpose.get("goal").and_then(|g| g.get("intent")) {
            Some(bound) if keys(bound, &["goal", "bindings", "adoptions"], &[]) => bound,
            _ => return no("finish_does_not_name_its_retained_intent"),
        }
    } else {
        purpose
    };
    let body = intent.get("goal").expect("checked intent shape");
    if bound.get("goal").map(canon) != Some(canon(&address(body))) {
        return no("intent_names_another_goal");
    }
    let goal = Goal::open(body, policy, base, past, m)?;
    let now = past.at(base)?;
    let owed = plan::obligations(&goal.spec, &goal.schema, &goal.sources, m.work)?;

    let (bindings, refs) = (array(bound, "bindings")?, array(bound, "adoptions")?);
    let classless = optional(goal.spec_body, "st")?.is_empty();
    need(
        !classless || (bindings.is_empty() && refs.is_empty()),
        "intent_assigns_a_class_the_goal_does_not_have",
    )?;
    let docs = optional(intent, "adoption_docs")?;
    let adoptions = goal.resolve(refs, docs, base.revision_seq, m)?;
    let run = if classless {
        None
    } else {
        goal.chase(now, bindings, &adoptions, finishing, m)?
    };
    if !finishing {
        return Ok(());
    }
    m.charge(1 + goal.origin().len() + owed.len())?;
    let spec = goal.finish_spec(now, &owed, run.as_ref())?;
    if purpose.get("spec").map(canon) != Some(canon(&spec)) {
        return no("finish_spec_differs_from_the_retained_goal");
    }
    let wanted = goal.final_goal(&owed, run.as_ref(), bindings, &adoptions)?;
    let Some(J::Obj(carried)) = purpose.get("goal") else {
        return no("finish_goal_invalid");
    };
    let carried = J::Obj(
        carried
            .iter()
            .filter(|(k, _)| k != "intent")
            .cloned()
            .collect(),
    );
    need(
        canon(&carried) == canon(&wanted),
        "finish_goal_differs_from_the_retained_goal",
    )
}
