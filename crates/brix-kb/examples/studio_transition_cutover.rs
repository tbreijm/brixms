//! Qualify a checked motif cutover with the actual Sweet Tea Studio model.
//!
//! `cargo run -p brix-kb --example studio_transition_cutover -- STUDIO_ROOT NEW_DIR`

use brix_canon::Digest;
use brix_kb::world::transition_preview::proof_gate::{
    record_proof_gate, verify_proof_gate, ProofGatePolarity, ProofGatePolicy, ProofGateReport,
    ProofGateRole,
};
use brix_kb::world::transition_preview::{
    apply, current_base, init, preview, verify, AttrType, Base, DecisionGate, GateInput,
    GateReport, GateScalar, GateSnapshot, GateSource, GateTrigger, Preview, Relation, RowId, Rows,
    Rule, Schema, Violation,
};
use brix_kb::world::{TupleRecord, WorldBatch, WorldBatchOp, WorldKey, WorldSession};
use brix_kernel::Budget;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

const MOTIFS: &str = "catalogue::motifs";
const USES: &str = "catalogue::motif_uses";
const SONGS: &str = "identity::songs";
const MEMBERSHIP: &str = "catalogue::motif_membership";
const STANDING: &str = "claims::standing";
const CLAIMS: &str = "claims::claims";
const GATE: &str = "retire_only_unreferenced_drafts";
// Studio's `motif_membership` lets a curated use (via 0) outrank any heard
// Suggested evidence, so retiring a motif silently drops that curated Member.
// Policy: only a draft motif that no curated use still points at may be retired.
// Lower priority numbers win: `allow` fires for a draft with zero remaining uses.
const RETIRE_POLICY: &str = "input status: Str\n\
input uses: Int\n\
propose allow() priority 1 when status == \"draft\" && uses == 0 = true\n\
propose deny() priority 2 when true = false\n\
commit c from (allow, deny)\n";
const OLD: &str = "draft-motif";
const NEW: &str = "canonical-motif";
const STUDIO_CLAIM: &str = "occurrence-review";
const EVIDENCE_SONG: &str = "song-evidence";
const CURATED_MEMBERS: [(&str, &str, &str); 2] = [
    ("song-a", "use-a-old", "use-a-new"),
    ("song-b", "use-b-old", "use-b-new"),
];

fn load_studio(root: &Path) -> BTreeMap<String, String> {
    let mut sources = BTreeMap::new();
    for entry in std::fs::read_dir(root.join("crates/model/brix")).expect("Studio model directory")
    {
        let path = entry.expect("Studio model entry").path();
        if path.extension().is_some_and(|ext| ext == "brix") {
            let module = path.file_stem().unwrap().to_str().unwrap().to_owned();
            sources.insert(
                module,
                std::fs::read_to_string(path).expect("Studio source"),
            );
        }
    }
    sources
}

fn schema() -> Schema {
    let relation = |arrows: &[(&str, &str)]| Relation {
        key_field: "id".into(),
        attributes: Default::default(),
        arrows: arrows
            .iter()
            .map(|(field, target)| ((*field).into(), (*target).into()))
            .collect(),
    };
    Schema {
        relations: BTreeMap::from([
            (MOTIFS.into(), motif_relation()),
            (SONGS.into(), relation(&[])),
            (USES.into(), relation(&[("motif", MOTIFS), ("song", SONGS)])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::from([(GATE.into(), retire_gate())]),
    }
}

fn motif_relation() -> Relation {
    Relation {
        key_field: "id".into(),
        attributes: BTreeMap::from([("status".into(), AttrType::Str)]),
        arrows: Default::default(),
    }
}

/// `status` is read from the parent (the removed row no longer exists after the
/// transition); `uses` is counted in the result, so a retirement must have
/// rewired every curated use away from the motif in the same transition.
fn retire_gate() -> DecisionGate {
    let input = |snapshot, source, ty| GateInput {
        snapshot,
        source,
        ty,
    };
    DecisionGate {
        on: GateTrigger::Remove(MOTIFS.into()),
        source: RETIRE_POLICY.into(),
        inputs: BTreeMap::from([
            (
                "status".into(),
                input(
                    GateSnapshot::Parent,
                    GateSource::Subject {
                        field: "status".into(),
                    },
                    GateScalar::Str,
                ),
            ),
            (
                "uses".into(),
                input(
                    GateSnapshot::Parent,
                    GateSource::IncomingCount {
                        relation: USES.into(),
                        arrow: "motif".into(),
                    },
                    GateScalar::Int,
                ),
            ),
        ]),
    }
}

fn motif(status: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("status".into(), status.into())])
}

fn row(relation: &str, key: &str) -> RowId {
    RowId {
        relation: relation.into(),
        key: key.into(),
    }
}

fn membership(song: &str, motif: &str) -> BTreeMap<String, String> {
    BTreeMap::from([("song".into(), song.into()), ("motif".into(), motif.into())])
}

fn initial_catalogue() -> Rule {
    let mut right = Rows::from([
        (row(MOTIFS, OLD), motif("draft")),
        (row(MOTIFS, NEW), motif("canonical")),
        (row(SONGS, EVIDENCE_SONG), BTreeMap::new()),
    ]);
    for (song, before, _) in CURATED_MEMBERS {
        right.insert(row(SONGS, song), BTreeMap::new());
        right.insert(row(USES, before), membership(song, OLD));
    }
    Rule {
        left: Rows::new(),
        interface: Rows::new(),
        right,
    }
}

/// Step one: point every curated use at the canonical motif. The draft motif
/// stays (it is interface), so nothing dangles and nothing is retired yet.
fn rewire(known_members: usize) -> Rule {
    let mut interface = Rows::from([
        (row(MOTIFS, NEW), motif("canonical")),
        (row(MOTIFS, OLD), motif("draft")),
    ]);
    for &(song, _, _) in &CURATED_MEMBERS[..known_members] {
        interface.insert(row(SONGS, song), BTreeMap::new());
    }
    let mut left = interface.clone();
    let mut right = interface.clone();
    for &(song, before, after) in &CURATED_MEMBERS[..known_members] {
        left.insert(row(USES, before), membership(song, OLD));
        right.insert(row(USES, after), membership(song, NEW));
    }
    Rule {
        left,
        interface,
        right,
    }
}

/// Step two: retire the draft motif once the parent no longer has any use of
/// it. Dropping its users in the same transition would not count: the gate
/// reads uses at the parent, so a transition cannot vouch for itself.
fn retire_old(dropped_uses: usize) -> Rule {
    let mut interface = Rows::new();
    let mut left = Rows::from([(row(MOTIFS, OLD), motif("draft"))]);
    for &(song, before, _) in &CURATED_MEMBERS[..dropped_uses] {
        interface.insert(row(SONGS, song), BTreeMap::new());
        left.insert(row(SONGS, song), BTreeMap::new());
        left.insert(row(USES, before), membership(song, OLD));
    }
    Rule {
        left,
        right: interface.clone(),
        interface,
    }
}

fn studio_input(relation: &str, key: &str, tuple: Value) -> WorldBatchOp {
    WorldBatchOp::Upsert {
        relation: relation.into(),
        key: WorldKey::from_str(key),
        tuple: TupleRecord::from_batch_fields(tuple.as_object().unwrap()).to_tuple(),
    }
}

/// Studio's `motifs` relation is `{ id }`; the catalogue's `status` attribute
/// exists only for the managed gate, so the replay drops it.
fn studio_projection(operations: Vec<WorldBatchOp>) -> Vec<WorldBatchOp> {
    operations
        .into_iter()
        .map(|op| match op {
            WorldBatchOp::Upsert { relation, key, .. } if relation == MOTIFS => {
                let id = key.to_string();
                studio_input(MOTIFS, &id, json!({ "id": id }))
            }
            other => other,
        })
        .collect()
}

fn variant(nominal: &str, name: &str) -> Value {
    json!({"type":"sum", "nominal":nominal, "variant":name, "args":[]})
}

fn occurrence_inputs() -> [WorldBatchOp; 5] {
    [
        studio_input(
            "identity::recordings",
            "take-evidence",
            json!({
                "id":"take-evidence", "song":EVIDENCE_SONG, "pcm":"synthetic-pcm", "ms":200_000
            }),
        ),
        studio_input(
            "identity::selected",
            EVIDENCE_SONG,
            json!({
                "song":EVIDENCE_SONG, "recording":"take-evidence"
            }),
        ),
        studio_input(
            "claims::subjects",
            "occurrence_of@take-evidence",
            json!({
                "id":"occurrence_of@take-evidence", "recording":"take-evidence", "concept":"occurrence_of"
            }),
        ),
        studio_input(
            "claims::runs",
            "occurrence-run",
            json!({
                "id":"occurrence-run", "subject":"occurrence_of@take-evidence", "pcm":"synthetic-pcm",
                "tool":"motif_finder", "source":variant("claims::Source", "Measured"),
                "output":"synthetic-run", "current":true
            }),
        ),
        studio_input(
            CLAIMS,
            STUDIO_CLAIM,
            json!({
                "id":STUDIO_CLAIM, "run":"occurrence-run", "about":"take-evidence", "concept":"occurrence_of",
                "value":OLD, "status":variant("claims::Status", "Proven"), "checker":"occurrence_checker",
                "basis":"synthetic checked occurrence"
            }),
        ),
    ]
}

fn decision_key(song: &str, motif: &str) -> String {
    json!([song, motif]).to_string()
}

fn candidate(world: &WorldSession, decision: &str, entity: &str) -> Option<String> {
    world
        .explain_decision_for(decision, entity)
        .unwrap()
        .and_then(|explanation| explanation.winning_candidate)
}

fn member_candidate(world: &WorldSession, song: &str, motif: &str) -> Option<String> {
    candidate(world, MEMBERSHIP, &decision_key(song, motif))
}

type Ready = (Digest, Vec<WorldBatchOp>, Vec<GateReport>);

fn ready(root: &Path, base: Base, schema: &Schema, rule: &Rule) -> Ready {
    match preview(root, base, schema, rule).expect("preview") {
        Preview::Ready {
            result_digest,
            operations,
            gate_reports,
            ..
        } => (result_digest, operations, gate_reports),
        result => panic!("expected a complete preview: {result:?}"),
    }
}

/// Retiring the canonical motif is structurally clean (nothing points at it),
/// so only the evidence gate can stop it.
fn retire_canonical() -> Rule {
    Rule {
        left: Rows::from([(row(MOTIFS, NEW), motif("canonical"))]),
        interface: Rows::new(),
        right: Rows::new(),
    }
}

fn replay_retirement_proof(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
) -> ProofGateReport {
    let policy = ProofGatePolicy {
        name: "retire_only_unreferenced_motifs".into(),
        trigger_relation: MOTIFS.into(),
        role: ProofGateRole::Authorization,
        incoming_relation: USES.into(),
        incoming_arrow: "motif".into(),
    };
    let expected_policy = policy.digest().expect("Studio proof policy identity");
    let subject = row(MOTIFS, OLD);
    let budget = Budget::new(32_768, 32);
    let report = record_proof_gate(
        root,
        base,
        schema,
        rule,
        expected_policy,
        &policy,
        &subject,
        budget,
    )
    .expect("ground and check Studio's incoming-use proposition")
    .expect("proof check completed");
    let replayed = verify_proof_gate(
        root,
        base,
        schema,
        rule,
        expected_policy,
        &policy,
        &subject,
        budget,
        &report,
    )
    .expect("reopen and replay the proof against the exact Studio catalogue parent")
    .expect("proof replay completed");
    assert_eq!(replayed.report(), &report);
    assert_eq!(current_base(root).unwrap(), base);
    report
}

fn run(studio: &Path, scratch: &Path) {
    let sources = load_studio(studio);
    std::fs::create_dir(scratch).expect("scratch directory must be new");
    let managed_root = scratch.join("checked-catalogue");
    let decision_root = scratch.join("studio-model");
    let schema = schema();

    let empty =
        init(&managed_root, "studio-curated-motifs", &schema).expect("checked world genesis");
    let seed = initial_catalogue();
    let (seed_digest, seed_operations, _) = ready(&managed_root, empty, &schema, &seed);
    let seed_receipt = apply(
        &managed_root,
        empty,
        &schema,
        &seed,
        "studio-seed",
        seed_digest,
    )
    .expect("publish checked catalogue inputs");
    let base = Base {
        revision_seq: seed_receipt.revision_seq,
        revision_digest: seed_receipt.revision_digest,
        ..empty
    };

    let mut world = WorldSession::from_program_with_sources(&decision_root, "main", &sources)
        .expect("open Studio's full executable BrixMS model");
    let studio_head = std::process::Command::new("git")
        .arg("-C")
        .arg(studio)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".into());
    println!(
        "Studio git HEAD {studio_head}; program {}.",
        world.manifest().program_digest.to_hex()
    );
    let studio_before = world
        .apply_batch(WorldBatch::new(
            0,
            "studio-seed",
            studio_projection(seed_operations)
                .into_iter()
                .chain(occurrence_inputs())
                .collect(),
        ))
        .expect("seed Studio memberships and a synthetic occurrence claim");
    let checked_key = decision_key(EVIDENCE_SONG, OLD);
    assert_eq!(
        member_candidate(&world, EVIDENCE_SONG, OLD).as_deref(),
        Some("suggested")
    );
    assert_eq!(
        member_candidate(&world, "song-b", OLD).as_deref(),
        Some("member")
    );
    assert_eq!(
        candidate(&world, STANDING, STUDIO_CLAIM).as_deref(),
        Some("established")
    );
    let old_evidence = world
        .request_decision_evidence(
            studio_before.revision_seq,
            MEMBERSHIP,
            &checked_key,
            Vec::new(),
            true,
        )
        .expect("capture portable old Suggested decision evidence");
    let old_claim = world
        .get(CLAIMS, &WorldKey::from_str(STUDIO_CLAIM))
        .unwrap()
        .unwrap();

    // Retiring the draft motif while a curated use still points at it.
    let omitted_user = retire_old(1);
    assert_eq!(
        preview(&managed_root, base, &schema, &omitted_user).unwrap(),
        Preview::Blocked(Violation::Dangling {
            source: row(USES, "use-b-old"),
            arrow: "motif".into(),
            target: row(MOTIFS, OLD),
        }),
    );
    assert_eq!(current_base(&managed_root).unwrap(), base);

    let denied = preview(&managed_root, base, &schema, &retire_canonical()).unwrap();
    let Preview::Blocked(Violation::GateDenied {
        gate,
        row: Some(denied_row),
        candidate: verdict,
        ..
    }) = denied
    else {
        panic!("expected the canonical motif's retirement to be denied: {denied:?}");
    };
    assert_eq!((gate.as_str(), &denied_row), (GATE, &row(MOTIFS, NEW)));
    assert_eq!(current_base(&managed_root).unwrap(), base);
    println!(
        "Gate {gate} denied retiring {}/{} (candidate {verdict}). HEAD stayed at revision {}.",
        denied_row.relation, denied_row.key, base.revision_seq
    );

    // Dropping the uses together with the motif cannot authorize retirement.
    let sneaky = retire_old(CURATED_MEMBERS.len());
    let sneaked = preview(&managed_root, base, &schema, &sneaky).unwrap();
    let Preview::Blocked(Violation::GateDenied {
        row: Some(sneaked_row),
        ..
    }) = sneaked
    else {
        panic!("deleting the witnesses must not authorize retirement: {sneaked:?}");
    };
    assert_eq!(sneaked_row, row(MOTIFS, OLD));
    println!("Gate {GATE} denied retiring {MOTIFS}/{OLD} together with its uses: the count binds to the parent.");
    let blocked_proof = replay_retirement_proof(&managed_root, base, &schema, &sneaky);
    assert_eq!(blocked_proof.proof.polarity, ProofGatePolarity::DualHolds);
    assert_eq!(
        blocked_proof.incoming_rows,
        CURATED_MEMBERS.map(|(_, old_use, _)| row(USES, old_use))
    );

    let rewire_rule = rewire(CURATED_MEMBERS.len());
    let (rewired, rewire_operations, _) = ready(&managed_root, base, &schema, &rewire_rule);
    let rewire_receipt = apply(
        &managed_root,
        base,
        &schema,
        &rewire_rule,
        "studio-rewire",
        rewired,
    )
    .expect("publish checked rewiring");
    verify(
        &managed_root,
        &schema,
        rewire_receipt.revision_seq,
        rewire_receipt.revision_digest,
    )
    .expect("replay the rewiring");
    println!(
        "Committed and verified rewiring revision {} {}.",
        rewire_receipt.revision_seq,
        rewire_receipt.revision_digest.to_hex()
    );
    let base = current_base(&managed_root).unwrap();
    let complete = retire_old(0);
    let ready_proof = replay_retirement_proof(&managed_root, base, &schema, &complete);
    assert_eq!(ready_proof.proof.polarity, ProofGatePolarity::Holds);
    assert!(ready_proof.incoming_rows.is_empty());
    println!("The read-only kernel gate replayed two incoming uses at the original parent and an empty extent after rewiring.");
    let (result, retire_operations, reports) = ready(&managed_root, base, &schema, &complete);
    let studio_operations = studio_projection(
        rewire_operations
            .into_iter()
            .chain(retire_operations)
            .collect(),
    );
    // Test the same attempted omission in the currently executable Studio model.
    let omitted_keys = [
        WorldKey::from_str("use-b-old"),
        WorldKey::from_str("use-b-new"),
    ];
    let unchecked_operations = studio_operations
        .iter()
        .filter(|op| op.relation() != USES || !omitted_keys.contains(op.key()))
        .cloned()
        .collect();
    let unchecked = world
        .preview_batch(&WorldBatch::new(
            studio_before.revision_seq,
            "unchecked-control",
            unchecked_operations,
        ))
        .expect("ordinary Studio preview permits a stale membership");
    let stale_member = unchecked
        .explain_decision_for(MEMBERSHIP, &decision_key("song-b", OLD))
        .unwrap()
        .unwrap();
    assert_eq!(stale_member.winning_candidate.as_deref(), Some("member"));
    println!("Blocked {USES}/use-b-old.motif -> {MOTIFS}/{OLD}. An unchecked Studio preview still settled Member for the retired motif.");

    let receipt = apply(
        &managed_root,
        base,
        &schema,
        &complete,
        "studio-cutover",
        result,
    )
    .expect("publish checked motif consolidation");
    let verified_result = verify(
        &managed_root,
        &schema,
        receipt.revision_seq,
        receipt.revision_digest,
    )
    .expect("replay the managed transition against its anchored receipt");
    assert_eq!(verified_result, result);
    for report in &reports {
        let audited = report
            .audited
            .as_ref()
            .expect("the retirement gate was audited");
        let row = report
            .row
            .as_ref()
            .expect("the gate is bound to a removed row");
        println!(
            "Gate {} allowed retiring {}/{} (candidate {}, receipt {}).",
            report.gate,
            row.relation,
            row.key,
            audited.candidate,
            &audited.receipt_digest[..16.min(audited.receipt_digest.len())]
        );
    }
    println!(
        "Committed and verified retirement revision {} {}.",
        receipt.revision_seq,
        receipt.revision_digest.to_hex()
    );

    // Exercise the same delta in a disposable copy of the full Studio program.
    let studio_after = world
        .apply_batch(WorldBatch::new(
            studio_before.revision_seq,
            "studio-cutover",
            studio_operations,
        ))
        .expect("settle the full Studio model after the checked catalogue delta");
    for (song, _, _) in CURATED_MEMBERS {
        assert_eq!(
            member_candidate(&world, song, NEW).as_deref(),
            Some("member")
        );
        assert_eq!(member_candidate(&world, song, OLD), None);
    }
    assert_eq!(member_candidate(&world, EVIDENCE_SONG, OLD), None);
    assert_eq!(member_candidate(&world, EVIDENCE_SONG, NEW), None);
    assert_eq!(
        candidate(&world, STANDING, STUDIO_CLAIM).as_deref(),
        Some("established")
    );
    assert_eq!(
        world
            .get(CLAIMS, &WorldKey::from_str(STUDIO_CLAIM))
            .unwrap(),
        Some(old_claim)
    );

    let destination_key = decision_key("song-a", NEW);
    let destination_evidence = world
        .request_decision_evidence(
            studio_after.revision_seq,
            MEMBERSHIP,
            &destination_key,
            Vec::new(),
            true,
        )
        .expect("capture fresh Member evidence at the destination");
    let reopened = WorldSession::open(&decision_root).expect("reopen Studio's decision history");
    reopened
        .use_decision_evidence(
            &old_evidence,
            studio_before.revision_seq,
            MEMBERSHIP,
            &checked_key,
            Vec::new(),
        )
        .expect("old Suggested receipt still verifies at its original revision");
    assert!(reopened
        .use_decision_evidence(
            &old_evidence,
            studio_after.revision_seq,
            MEMBERSHIP,
            &checked_key,
            Vec::new()
        )
        .is_err());
    reopened
        .use_decision_evidence(
            &destination_evidence,
            studio_after.revision_seq,
            MEMBERSHIP,
            &destination_key,
            Vec::new(),
        )
        .expect("fresh Member evidence verifies at the destination");
    println!("Studio revision {} settled Member on {NEW} for both curated songs. The occurrence stayed Established, and the Suggested receipt verifies only at its original revision {}.", studio_after.revision_seq, studio_before.revision_seq);
    println!("The managed receipt covers the curated catalogue projection. The full Studio replay used synthetic rows and the supplied model sources.");
}

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [studio, scratch] = args.as_slice() else {
        eprintln!("Usage: studio_transition_cutover STUDIO_ROOT NEW_DIR");
        std::process::exit(2);
    };
    run(Path::new(studio), Path::new(scratch));
}
