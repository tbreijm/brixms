use brix_kernel::{
    instantiate,
    ObjectTerm::{BoundVar, Const},
    Prop,
};
use brix_semantic::PropositionId;

#[test]
fn review6_preservation_motive_keeps_its_own_parameter() {
    // Open the outer x with c. The nested unary predicate z ↦ P(z, x)
    // has its own binder, whether used by Exists or Preserves.
    let c = Const(PropositionId::from_canon(b"c"));
    let p = PropositionId::from_canon(b"P");
    let body = Prop::Applied(p, vec![BoundVar(0), BoundVar(1)]);
    let opened = Prop::Applied(p, vec![BoundVar(0), c.clone()]);
    let control = Prop::Exists(Box::new(body.clone()));
    assert_eq!(
        instantiate(&control, &c),
        Prop::Exists(Box::new(opened.clone()))
    );

    let input = Prop::Preserves(BoundVar(0), Box::new(body));
    let expected = Prop::Preserves(c.clone(), Box::new(opened));
    assert_eq!(instantiate(&input, &c), expected);
}
