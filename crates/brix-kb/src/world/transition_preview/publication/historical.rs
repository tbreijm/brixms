//! Private fixtures for the historical gated decision engine. Keep these
//! tests separate from the public refusal and managed publication tests.
use super::*;

mod world_transition_differential;
mod world_transition_gate;

fn init(root: &Path, id: &str, schema: &Schema) -> Result<Base, PreviewError> {
    if schema.gates.is_empty() {
        return super::init(root, id, schema);
    }
    schema.validate()?;
    assert_refused(super::init(root, id, schema));
    init_validated(root, id, schema)
}

fn preview(root: &Path, base: Base, schema: &Schema, rule: &Rule) -> Result<Preview, PreviewError> {
    let public = crate::world::transition_preview::preview(root, base, schema, rule);
    if schema.gates.is_empty() {
        return public;
    }
    assert_refused(public);
    let world = WorldSession::open_transition_for_views(root)?;
    plan(&world, base, schema, rule)
}

fn apply(
    root: &Path,
    base: Base,
    schema: &Schema,
    rule: &Rule,
    key: &str,
    digest: Digest,
) -> Result<RevisionReceipt, PreviewError> {
    let public = super::apply(root, base, schema, rule, key, digest);
    if schema.gates.is_empty() {
        return public;
    }
    assert_refused(public);
    apply_validated(root, base, schema, rule, key, digest)
}

fn verify(root: &Path, schema: &Schema, seq: u64, digest: Digest) -> Result<Digest, PreviewError> {
    let public = super::verify(root, schema, seq, digest);
    if schema.gates.is_empty() {
        return public;
    }
    assert_refused(public);
    verify_validated(root, schema, seq, digest)
}

fn assert_refused<T>(result: Result<T, PreviewError>) {
    assert!(matches!(
        result,
        Err(PreviewError::PolicyDenied {
            change: "managed_policy_required",
            ..
        })
    ));
}
