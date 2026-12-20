//! Proof bridge for original-goal migration refutations. The executable is
//! built from the kernel-checked Lean source and is part of the Rust build.

use super::migrate_chase::MigrateLog;
use super::plot::{Goal, RefutationProfile};
use crate::world::transition_contract::Meter;
use crate::world::transition_preview::{Rows, Schema};

#[cfg(feature = "lean-chase-refutation")]
mod trace;

pub(super) enum Error {
    #[cfg(feature = "lean-chase-refutation")]
    Limit(crate::world::transition_contract::Limit),
    Refused(&'static str),
}

pub(super) fn check(
    goal: &Goal,
    origin: &Rows,
    schema: &Schema,
    log: &MigrateLog,
    meter: &mut Meter,
) -> Result<(), Error> {
    use super::migrate_chase::MEvent;

    if goal.spec.refutation_profile == RefutationProfile::Legacy
        || !matches!(log.events.last(), Some(MEvent::Clash { .. }))
    {
        return Ok(());
    }

    #[cfg(feature = "lean-chase-refutation")]
    {
        match goal.spec.refutation_profile {
            RefutationProfile::Legacy => Ok(()),
            RefutationProfile::LeanFdV1 => proved::check(goal, origin, schema, log, meter),
            RefutationProfile::LeanTraceV1 => trace::check(goal, origin, schema, log, meter),
        }
    }
    #[cfg(not(feature = "lean-chase-refutation"))]
    {
        let _ = (origin, schema, meter);
        Err(Error::Refused(
            "the Lean refutation checker is unavailable in this build",
        ))
    }
}

#[cfg(feature = "lean-chase-refutation")]
mod proved {
    use std::fs;
    use std::io::{self, Write};
    use std::process::{Command, Stdio};

    use serde::Serialize;

    use super::super::migrate_chase::{ClashCause, HeadVal, KeyPolicy, MEvent, Origin, StTgd};
    use super::super::migrate_constraints::PTerm;
    use super::{Error, Goal, Meter, MigrateLog, Rows, Schema};
    use crate::world::transition_contract::{Limit, D};
    use crate::world::transition_preview::{AttrType, RowId};

    const CHECKER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/brix-chase-refutation.bin"));

    #[derive(Serialize)]
    pub(super) struct Cell<'a> {
        pub(super) field: &'a str,
        pub(super) value: &'a str,
    }

    #[derive(Serialize)]
    struct Row<'a> {
        relation: &'a str,
        key: &'a str,
        fields: Vec<Cell<'a>>,
    }

    #[derive(Serialize)]
    struct Projection<'a> {
        kind: &'static str,
        argument: &'a str,
    }

    impl<'a> From<&'a HeadVal> for Projection<'a> {
        fn from(value: &'a HeadVal) -> Self {
            match value {
                HeadVal::Const { value } => Self {
                    kind: "literal",
                    argument: value,
                },
                HeadVal::SourceKey => Self {
                    kind: "key",
                    argument: "",
                },
                HeadVal::SourceField { field } => Self {
                    kind: "field",
                    argument: field,
                },
            }
        }
    }

    #[derive(Serialize)]
    struct HeadField<'a> {
        field: &'a str,
        projection: Projection<'a>,
    }

    #[derive(Serialize)]
    struct SourceRule<'a> {
        id: String,
        source_relation: &'a str,
        target_relation: &'a str,
        key: Option<Projection<'a>>,
        fields: Vec<HeadField<'a>>,
    }

    impl<'a> SourceRule<'a> {
        fn read(id: D, rule: &'a StTgd) -> Self {
            let key = match &rule.key {
                KeyPolicy::Source { field: None } => Some(Projection {
                    kind: "key",
                    argument: "",
                }),
                KeyPolicy::Source { field: Some(field) } => Some(Projection {
                    kind: "field",
                    argument: field,
                }),
                KeyPolicy::Operator | KeyPolicy::Skolem { .. } => None,
            };
            Self {
                id: id.to_hex(),
                source_relation: &rule.source_relation,
                target_relation: &rule.head_relation,
                key,
                fields: rule
                    .fields
                    .iter()
                    .map(|(field, value)| HeadField {
                        field,
                        projection: Projection::from(value),
                    })
                    .collect(),
            }
        }
    }

    #[derive(Serialize)]
    pub(super) struct SourcePremise<'a> {
        rule: SourceRule<'a>,
        source: Row<'a>,
    }

    #[derive(Serialize)]
    struct KeyEgd<'a> {
        relation: &'a str,
        key: &'a str,
    }

    #[derive(Serialize)]
    struct Clash<'a> {
        relation: &'a str,
        key: &'a str,
        field: &'a str,
        a: &'a str,
        b: &'a str,
    }

    #[derive(Serialize)]
    struct Problem<'a> {
        left: SourcePremise<'a>,
        right: SourcePremise<'a>,
        key_egds: Vec<KeyEgd<'a>>,
        clash: Clash<'a>,
    }

    pub(super) fn source<'a>(
        goal: &'a Goal,
        origin: &'a Rows,
        rule: D,
        source: &'a RowId,
        meter: &mut Meter,
    ) -> Result<SourcePremise<'a>, Error> {
        let row = origin.get(source).ok_or(Error::Refused(
            "refutation source is absent from the pinned input",
        ))?;
        for candidate in &goal.spec.st {
            meter
                .charge(Limit::Work, 1 + candidate.fields.len() as u64)
                .map_err(Error::Limit)?;
            if candidate
                .id()
                .map_err(|_| Error::Refused("invalid source rule"))?
                != rule
            {
                continue;
            }
            meter
                .charge(Limit::Work, 1 + row.len() as u64)
                .map_err(Error::Limit)?;
            return Ok(SourcePremise {
                rule: SourceRule::read(rule, candidate),
                source: Row {
                    relation: &source.relation,
                    key: &source.key,
                    fields: row
                        .iter()
                        .map(|(field, value)| Cell { field, value })
                        .collect(),
                },
            });
        }
        Err(Error::Refused(
            "refutation rule is absent from the expected goal",
        ))
    }

    fn unit_key_egds<'a>(goal: &'a Goal, meter: &mut Meter) -> Result<Vec<KeyEgd<'a>>, Error> {
        let mut rules = Vec::new();
        for egd in &goal.spec.egds {
            meter.charge(Limit::Work, 1).map_err(Error::Limit)?;
            let [atom] = egd.body.as_slice() else {
                continue;
            };
            if !atom.fields.is_empty() || !matches!(&atom.key, PTerm::Var { .. }) {
                continue;
            }
            for (lhs, rhs) in [(&egd.a, &egd.b), (&egd.b, &egd.a)] {
                if lhs == &atom.key {
                    if let PTerm::Const { value } = rhs {
                        rules.push(KeyEgd {
                            relation: &atom.relation,
                            key: value,
                        });
                    }
                }
            }
        }
        Ok(rules)
    }

    pub(super) fn check(
        goal: &Goal,
        origin: &Rows,
        schema: &Schema,
        log: &MigrateLog,
        meter: &mut Meter,
    ) -> Result<(), Error> {
        // This profile certifies contradictions over original source rules.
        if log.current != goal.origin
            || !log.bindings.is_empty()
            || !log.adoptions.is_empty()
            || !goal.enrolled.is_empty()
            || !goal.spec.revise.is_empty()
            || !goal.spec.retire.is_empty()
            || !goal.spec.rewires.is_empty()
        {
            return Err(Error::Refused(
                "Lean FD refutation requires the original unbound intent",
            ));
        }
        let Some(MEvent::Clash {
            cause:
                ClashCause::KeyFd {
                    relation,
                    key,
                    field,
                },
            a,
            b,
            origins,
            under_inputs: false,
        }) = log.events.last()
        else {
            return Err(Error::Refused(
                "clash is outside the Lean FD refutation fragment",
            ));
        };
        if schema
            .relations
            .get(relation)
            .and_then(|r| r.attributes.get(field))
            != Some(&AttrType::Str)
        {
            return Err(Error::Refused(
                "Lean FD refutation currently covers rigid Str fields",
            ));
        }
        let [Origin::Source {
            rule: left_rule,
            source: left,
        }, Origin::Source {
            rule: right_rule,
            source: right,
        }] = origins.as_slice()
        else {
            return Err(Error::Refused(
                "Lean FD refutation requires two source-rule premises",
            ));
        };
        let problem = Problem {
            left: source(goal, origin, *left_rule, left, meter)?,
            right: source(goal, origin, *right_rule, right, meter)?,
            key_egds: unit_key_egds(goal, meter)?,
            clash: Clash {
                relation,
                key,
                field,
                a,
                b,
            },
        };
        check_problem(&problem, meter)
    }

    struct MeteredJson<'a> {
        bytes: Vec<u8>,
        meter: &'a mut Meter,
    }

    impl Write for MeteredJson<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.meter
                .charge(Limit::Bytes, data.len() as u64)
                .map_err(|_| io::Error::other("refutation input byte limit"))?;
            self.bytes.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn checked() -> Error {
        Error::Refused("the embedded Lean checker did not accept the refutation")
    }

    pub(super) fn check_problem(problem: &impl Serialize, meter: &mut Meter) -> Result<(), Error> {
        let mut json = MeteredJson {
            bytes: Vec::new(),
            meter,
        };
        if let Err(error) = serde_json::to_writer(&mut json, problem) {
            return Err(if error.is_io() {
                Error::Limit(Limit::Bytes)
            } else {
                checked()
            });
        }
        let directory = tempfile::tempdir().map_err(|_| checked())?;
        let binary = directory.path().join(format!(
            "brix-chase-refutation{}",
            std::env::consts::EXE_SUFFIX
        ));
        let input = directory.path().join("refutation.json");
        fs::write(&binary, CHECKER).map_err(|_| checked())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
                .map_err(|_| checked())?;
        }
        fs::write(&input, json.bytes).map_err(|_| checked())?;
        let status = Command::new(binary)
            .arg(input)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| checked())?;
        if status.success() {
            Ok(())
        } else {
            Err(checked())
        }
    }
}
