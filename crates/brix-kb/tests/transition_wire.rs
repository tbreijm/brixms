//! F8 wire types: `Response`, `RunFailure`, `ApplyError`, `Residual` and the
//! real `committed` receipts of `RunReport`: round trip and strict decode.
use brix_canon::Digest;
use brix_kb::world::categorical::plot::Blocker;
use brix_kb::world::transition_contract::{
    ApplyError, ApplyReceipt, MeterLimits, Residual, Response, Run, RunFailure, RunReport,
};
use brix_kb::world::transition_preview::proof_publication::v2::Edge;
use brix_kb::world::transition_preview::{Base, RowId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn d(b: u8) -> Digest {
    Digest::from_bytes([b; 32])
}
fn pin(n: u64) -> Base {
    Base {
        manifest_digest: d(1),
        revision_seq: n,
        revision_digest: d(2),
    }
}
fn report() -> RunReport {
    RunReport {
        inputs: BTreeMap::new(),
        pins: vec![pin(1)],
        plan: None,
        engine: "indexed".into(),
        limits: MeterLimits::default(),
        used: MeterLimits::default(),
        stop: None,
        committed: vec![ApplyReceipt {
            edge: Edge {
                parent: pin(1),
                child: pin(2),
                request: d(3),
                record: d(4),
                result: d(5),
            },
            request_key: "k".into(),
            replay: false,
        }],
    }
}
fn row(k: &str) -> RowId {
    RowId {
        relation: "motif".into(),
        key: k.into(),
    }
}

#[test]
fn wire_types_round_trip_and_keep_the_committed_receipts() {
    let ok = Response {
        outcome: Run::Finished(json!({"x": 1})),
        run: report(),
    };
    let v = serde_json::to_value(&ok).unwrap();
    assert_eq!(v["run"]["committed"][0]["edge"]["child"]["revision_seq"], 2);
    assert_eq!(serde_json::from_value::<Response<Value>>(v).unwrap(), ok);
    let errors = [
        ApplyError::DeliveryIndeterminate {
            base: pin(1),
            intent: d(9),
            request_key: "k".into(),
        },
        ApplyError::Rejected {
            reason: "artifact_digest".into(),
            message: "m".into(),
        },
        ApplyError::Unsupported {
            what: "w".into(),
            reason: "r".into(),
        },
        ApplyError::Usage {
            message: "u".into(),
        },
        ApplyError::Io {
            message: "i".into(),
        },
    ];
    let residuals = [
        None,
        Some(Residual::Blocked {
            blockers: vec![Blocker::ForeignReference {
                source: row("a"),
                arrow: "motif".into(),
                target: row("b"),
            }],
        }),
        Some(Residual::Remaining { items: vec![] }),
        Some(Residual::Unevaluated {
            obligation: vec!["s".into()],
            remaining_units: vec![2, 1],
            cursor: vec![],
        }),
        Some(Residual::RefusedUnit {
            obligation: vec![],
            remaining_units: vec![],
        }),
        Some(Residual::NeedsBindings { open: vec![] }),
        Some(Residual::Contradicted {
            event: 1,
            clash: Box::new(brix_kb::world::categorical::migrate_chase::MEvent::Clash {
                cause: brix_kb::world::categorical::migrate_chase::ClashCause::KeyFd {
                    relation: "succ".into(),
                    key: "s".into(),
                    field: "value".into(),
                },
                a: "A".into(),
                b: "B".into(),
                origins: vec![],
                under_inputs: false,
            }),
            origins: vec![],
            under_inputs: false,
            unexamined: vec![row("d3")],
            constraints_unexamined: false,
        }),
        Some(Residual::Recheck {
            state: "interrupted".into(),
        }),
    ];
    for (i, error) in errors.into_iter().enumerate() {
        let f = RunFailure {
            error,
            run: report(),
            residual: residuals[i % residuals.len()].clone(),
        };
        let v = serde_json::to_value(&f).unwrap();
        assert_eq!(serde_json::from_value::<RunFailure>(v).unwrap(), f);
    }
    for r in residuals.iter().flatten() {
        let v = serde_json::to_value(r).unwrap();
        assert_eq!(&serde_json::from_value::<Residual>(v).unwrap(), r);
    }
}

#[test]
fn wire_types_decode_strictly() {
    let f = RunFailure {
        error: ApplyError::Usage {
            message: "u".into(),
        },
        run: report(),
        residual: None,
    };
    let good = serde_json::to_value(&f).unwrap();
    // `residual` is required even when null.
    let mut missing = good.clone();
    missing.as_object_mut().unwrap().remove("residual");
    assert!(serde_json::from_value::<RunFailure>(missing).is_err());
    // Unknown fields are refused at every level.
    let mut extra = good.clone();
    extra["surprise"] = json!(1);
    assert!(serde_json::from_value::<RunFailure>(extra).is_err());
    let mut nested = good.clone();
    nested["run"]["committed"][0]["edge"]["extra"] = json!(1);
    assert!(serde_json::from_value::<RunFailure>(nested).is_err());
    let mut err = good.clone();
    err["error"]["extra"] = json!(1);
    assert!(serde_json::from_value::<RunFailure>(err).is_err());
    // Unknown tags and the old empty placeholder receipt are refused.
    let mut tag = good.clone();
    tag["error"] = json!({"kind": "nonsense"});
    assert!(serde_json::from_value::<RunFailure>(tag).is_err());
    let mut empty = good.clone();
    empty["run"]["committed"] = json!([{}]);
    assert!(serde_json::from_value::<RunFailure>(empty).is_err());
    assert!(serde_json::from_value::<Residual>(json!({"kind":"recheck"})).is_err());
    let mut resp = serde_json::to_value(&Response {
        outcome: Run::Finished(json!(1)),
        run: report(),
    })
    .unwrap();
    resp["unknown"] = json!(true);
    assert!(serde_json::from_value::<Response<Value>>(resp).is_err());
}
