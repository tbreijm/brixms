//! The goal constraints a FINAL staged world must satisfy, independent of the
//! planner's diff (Astra 6.3 blocker 1).
//!
//! A [`FinalGoal`] retains the full goal intent that the reduced
//! `ReadOnlySpec` cannot express: declared target TGDs, EGDs and denials,
//! revised rows (their exact final fields) and the source-to-target
//! obligations that a witness satisfies. One verifier,
//! [`FinalGoal::items`], judges plain staged rows. The planner applies it to
//! the ground target (revisions already applied), the simulator and the
//! publisher apply it to the staged rows before a write token is minted, and
//! replay recomputes it from the retained request. `check_goal` reuses it for
//! its constraint, revision and ST items, so there is one definition.

use super::migrate_constraints::{match_scan, resolve, Denial, Env, TargetEgd, TargetTgd};
use crate::world::transition_contract::{Limit, Meter};
use crate::world::transition_preview::{RowId, Rows};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

type Fields = BTreeMap<String, String>;

/// A revised row must hold exactly these fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalRow {
    pub relation: String,
    pub key: String,
    /// `None`: the frame row is absent, so the revision is unsatisfiable.
    pub fields: Option<Fields>,
}

/// An ST obligation: a row of `relation` (at `key` when ground) carries `head`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalSt {
    pub item: String,
    pub relation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub head: Fields,
}

/// A ground row that must be ABSENT from the final rows, under a stable item name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalAbsent {
    pub item: String,
    pub relation: String,
    pub key: String,
}

/// A ground row that must be PRESENT with exactly these fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalPresent {
    pub item: String,
    pub relation: String,
    pub key: String,
    pub fields: Fields,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalGoal {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tgds: Vec<TargetTgd>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egds: Vec<TargetEgd>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denials: Vec<Denial>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revisions: Vec<FinalRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub st: Vec<FinalSt>,
    /// UNCONDITIONAL ground obligations derived from the pinned goal inputs
    /// (never from the step diff, so a step cannot delete its own premise):
    /// every preserved frame row stays exactly as pinned (`frame`), every
    /// retired victim, directive and released source is gone (`absent`), and
    /// every exact successor stands (`present`). `check_goal` and the staged
    /// publisher judge these through the same [`FinalGoal::items`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame: Vec<FinalRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<FinalAbsent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub present: Vec<FinalPresent>,
    /// The complete bound intent this goal was derived from (goal, bindings,
    /// adoptions). When present the publisher and every replay independently
    /// re-derive ALL the obligations above (and the finish spec) from the
    /// retained goal document and refuse any difference, so a caller-supplied
    /// subset is never trusted (Astra r2 B02; F2 lines 334-346, 372-374).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent: Option<super::execute::BoundIntent>,
}

impl FinalGoal {
    pub fn is_empty(&self) -> bool {
        self.tgds.is_empty()
            && self.egds.is_empty()
            && self.denials.is_empty()
            && self.revisions.is_empty()
            && self.st.is_empty()
            && self.frame.is_empty()
            && self.absent.is_empty()
            && self.present.is_empty()
            && self.intent.is_none()
    }

    /// Typed admission of every retained obligation against the catalogue
    /// (Astra r2 B07): constraint fields, revised-row and ST fields must be
    /// declared, so a misspelling is rejected rather than read as absence.
    pub fn check_typed(&self, cat: &super::Catalogue) -> Result<(), String> {
        super::migrate_constraints::Constraints {
            tgds: &self.tgds,
            egds: &self.egds,
            denials: &self.denials,
        }
        .check_typed(cat)?;
        let declared = |relation: &str, f: &str| {
            cat.value_fields(relation)
                .is_some_and(|fs| fs.contains_key(f))
        };
        for r in self.frame.iter().chain(&self.revisions) {
            if !cat.has_relation(&r.relation) {
                return Err(format!("revision names unknown relation `{}`", r.relation));
            }
            if let Some(fs) = &r.fields {
                if let Some(f) = fs.keys().find(|f| !declared(&r.relation, f)) {
                    return Err(format!(
                        "revision of `{}` names unknown field `{f}`",
                        r.relation
                    ));
                }
            }
        }
        for a in &self.absent {
            if !cat.has_relation(&a.relation) {
                return Err(format!(
                    "absent item names unknown relation `{}`",
                    a.relation
                ));
            }
        }
        for p in &self.present {
            if !cat.has_relation(&p.relation) {
                return Err(format!(
                    "present item names unknown relation `{}`",
                    p.relation
                ));
            }
            if let Some(f) = p.fields.keys().find(|f| !declared(&p.relation, f)) {
                return Err(format!(
                    "present item of `{}` names unknown field `{f}`",
                    p.relation
                ));
            }
        }
        for s in &self.st {
            if !cat.has_relation(&s.relation) {
                return Err(format!("st item names unknown relation `{}`", s.relation));
            }
            if let Some(f) = s.head.keys().find(|f| !declared(&s.relation, f)) {
                return Err(format!(
                    "st item of `{}` names unknown field `{f}`",
                    s.relation
                ));
            }
        }
        Ok(())
    }

    /// Every item judged on `rows`, as `(name, satisfied)`.
    pub fn items(&self, rows: &Rows, meter: &mut Meter) -> Result<Vec<(String, bool)>, Limit> {
        let mut out = Vec::new();
        self.items_into(rows, meter, &mut out)?;
        Ok(out)
    }

    /// As [`FinalGoal::items`]; on a stop `out` keeps the items already judged.
    pub(crate) fn items_into(
        &self,
        rows: &Rows,
        meter: &mut Meter,
        out: &mut Vec<(String, bool)>,
    ) -> Result<(), Limit> {
        if !self.frame.is_empty() {
            meter.charge(Limit::Work, self.frame.len() as u64)?;
            let kept = self.frame.iter().all(|r| {
                let id = RowId {
                    relation: r.relation.clone(),
                    key: r.key.clone(),
                };
                matches!((rows.get(&id), &r.fields), (Some(a), Some(b)) if a == b)
            });
            out.push(("frame".to_owned(), kept));
        }
        for a in &self.absent {
            let id = RowId {
                relation: a.relation.clone(),
                key: a.key.clone(),
            };
            out.push((a.item.clone(), !rows.contains_key(&id)));
        }
        for p in &self.present {
            let id = RowId {
                relation: p.relation.clone(),
                key: p.key.clone(),
            };
            out.push((p.item.clone(), rows.get(&id) == Some(&p.fields)));
        }
        for rev in &self.revisions {
            let id = RowId {
                relation: rev.relation.clone(),
                key: rev.key.clone(),
            };
            out.push((
                format!("revised:{}/{}", rev.relation, rev.key),
                matches!((rows.get(&id), &rev.fields), (Some(a), Some(b)) if a == b),
            ));
        }
        for st in &self.st {
            meter.charge(Limit::Work, 1 + rows.len() as u64 / 8)?;
            let has = |f: &Fields| st.head.iter().all(|(k, v)| f.get(k) == Some(v));
            let satisfied = match &st.key {
                Some(key) => rows
                    .get(&RowId {
                        relation: st.relation.clone(),
                        key: key.clone(),
                    })
                    .is_some_and(has),
                None => rows
                    .iter()
                    .any(|(id, f)| id.relation == st.relation && has(f)),
            };
            out.push((st.item.clone(), satisfied));
        }
        if self.tgds.is_empty() && self.egds.is_empty() && self.denials.is_empty() {
            return Ok(());
        }
        let scan: Vec<(RowId, Fields)> = rows.iter().map(|(i, f)| (i.clone(), f.clone())).collect();
        for e in &self.egds {
            let envs = match_scan(&e.body, &scan, &Env::new(), meter)?;
            out.push((
                format!("egd:{}", e.name),
                envs.iter()
                    .all(|env| resolve(&e.a, env) == resolve(&e.b, env)),
            ));
        }
        for t in &self.tgds {
            let mut ok = true;
            for env in match_scan(&t.body, &scan, &Env::new(), meter)? {
                ok &= !match_scan(&t.head, &scan, &env, meter)?.is_empty();
            }
            out.push((format!("tgd:{}", t.name), ok));
        }
        for d in &self.denials {
            out.push((
                format!("denial:{}", d.name),
                match_scan(&d.body, &scan, &Env::new(), meter)?.is_empty(),
            ));
        }
        Ok(())
    }

    /// The names of every violated item on `rows`.
    pub fn violations(&self, rows: &Rows, meter: &mut Meter) -> Result<Vec<String>, Limit> {
        let mut bad: Vec<String> = self
            .items(rows, meter)?
            .into_iter()
            .filter(|(_, ok)| !ok)
            .map(|(name, _)| name)
            .collect();
        bad.sort();
        Ok(bad)
    }
}
