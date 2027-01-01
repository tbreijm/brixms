use std::collections::BTreeSet;

use crate::{ExplicitTerm, TermKind, Var};

/// External hypotheses a checked proof may depend on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsedSet {
    Named(BTreeSet<String>),
    All,
}

/// Derive hypothesis use from the actual term. An external positional
/// reference needs the ordering of the whole checked context.
pub fn used_hypotheses(term: &ExplicitTerm) -> UsedSet {
    enum Work<'a> {
        Visit(&'a TermKind),
        WithBinder(Option<&'a str>, &'a TermKind),
        PopBinder,
    }

    use TermKind::*;
    use Work::*;

    let mut pending = vec![Visit(&term.kind)];
    let mut scope = Vec::new();
    let mut used = BTreeSet::new();
    while let Some(work) = pending.pop() {
        let term = match work {
            Visit(term) => term,
            WithBinder(name, body) => {
                scope.push(name);
                pending.extend([PopBinder, Visit(body)]);
                continue;
            }
            PopBinder => {
                scope.pop();
                continue;
            }
        };
        match term {
            Hyp(Var::Named(name)) => {
                if !scope.contains(&Some(name.as_str())) {
                    used.insert(name.clone());
                }
            }
            Hyp(Var::Index(index)) if *index < scope.len() => {}
            Hyp(Var::Index(_)) | Unsupported(_) => return UsedSet::All,
            Lam { var_name, body } => pending.push(WithBinder(var_name.as_deref(), body)),
            App { function, argument } => pending.extend([Visit(argument), Visit(function)]),
            Pair { fst, snd } => pending.extend([Visit(snd), Visit(fst)]),
            Proj1(inner) | Proj2(inner) | Inl(inner) | Inr(inner) => pending.push(Visit(inner)),
            Case {
                discriminant,
                left_var,
                left_body,
                right_var,
                right_body,
            } => pending.extend([
                WithBinder(right_var.as_deref(), right_body),
                WithBinder(left_var.as_deref(), left_body),
                Visit(discriminant),
            ]),
            Subst { eq, sub, .. } => pending.extend([Visit(sub), Visit(eq)]),
            Pack { body_proof, .. } => pending.push(Visit(body_proof)),
            Unpack {
                scrutinee,
                proof_var,
                body,
                ..
            } => {
                pending.extend([WithBinder(proof_var.as_deref(), body), Visit(scrutinee)]);
            }
            Pres {
                realizes,
                preserves,
                sub,
                ..
            } => {
                pending.extend([Visit(sub), Visit(preserves), Visit(realizes)]);
            }
            RealizesComp { left, right } | RealizesTensor { left, right } => {
                pending.extend([Visit(right), Visit(left)]);
            }
            Refl(_) | RealizesId(_) | PrimRealizes { .. } | PrimScalarCmp { .. } => {}
        }
    }
    UsedSet::Named(used)
}
