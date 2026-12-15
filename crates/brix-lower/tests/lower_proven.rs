use brix_lower::{check_module, LowerError};
use brix_semantic::Outcome;
use brix_syntax::parse;
use soc_regimes::type_realization::{bool_ty, Ty as TrTy, TypeError};

#[test]
fn test_id_fixture_proven() {
    let source = include_str!("fixtures/id.brix");
    let module = parse(source).expect("id.brix should parse");
    let results = check_module(&module);

    assert_eq!(results.len(), 1);
    let check_res = results
        .into_iter()
        .next()
        .unwrap()
        .expect("let r binding should lower & type-check successfully");

    assert_eq!(check_res.name, "r");
    // The λ-calculus core (var/λ/app) is discharged, so `id(42)` earns Proven.
    assert_eq!(check_res.outcome, Outcome::Proven);
    assert_eq!(check_res.ty, Some(TrTy::Con("Int")));
}

#[test]
fn test_let_lit_earns_proven() {
    let source = "let x = 42";
    let module = parse(source).expect("let x = 42 should parse");
    let results = check_module(&module);

    assert_eq!(results.len(), 1);
    let check_res = results
        .into_iter()
        .next()
        .unwrap()
        .expect("let x = 42 should lower & prove successfully");

    assert_eq!(check_res.name, "x");
    // A pure literal rests only on the discharged (tight) `g_lit`, so it earns Proven.
    assert_eq!(check_res.outcome, Outcome::Proven);
    assert_eq!(check_res.ty, Some(TrTy::Con("Int")));
}

#[test]
fn test_unsupported_construct_negative() {
    // `then`/`and` now lower onto the kernel's composition operators, so the
    // fragment gap is elsewhere: `prove` is still unlowered.
    let source = "let y = prove 1";
    let module = parse(source).expect("witness-composition expression should parse");
    let results = check_module(&module);

    assert_eq!(results.len(), 1);
    let (name, err) = results
        .into_iter()
        .next()
        .unwrap()
        .expect_err("unsupported construct should fail lowering");

    assert_eq!(name, "y");
    match err {
        LowerError::Unsupported(msg) => {
            assert!(msg.contains("L2-first fragment"), "{msg}");
        }
        _ => panic!("Expected LowerError::Unsupported, got {:?}", err),
    }
}

#[test]
fn proving_exhaustive_match_gets_kernel_certified_coverage() {
    use brix_lower::CoverageOutcome;
    let src = "config Opt = None | Some(Int)\nlet a = match Some(3) {\n  None => 0\n  Some(k) => k\n} proving exhaustive\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0].as_ref().expect("should check");
    assert_eq!(cr.name, "a");
    // The typing result is Proven; coverage is a separate, kernel-Proven claim.
    assert_eq!(cr.outcome, Outcome::Proven);
    assert_eq!(cr.coverage, Some(CoverageOutcome::Proven));
}

#[test]
fn proving_exhaustive_with_wildcard_is_not_certified_but_still_checks() {
    use brix_lower::CoverageOutcome;
    // A wildcard is structurally exhaustive (ordinary match is fine) but is
    // outside the certified fragment → coverage Unknown, never a false Proven.
    let src = "config Opt = None | Some(Int)\nlet a = match Some(3) {\n  Some(k) => k\n  _ => 0\n} proving exhaustive\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0].as_ref().expect("should check");
    // The catch-all is structurally exhaustive, but its repeated coproduct
    // premises are not represented in the realization tree yet. Its type and
    // distinct coverage certificate therefore both remain below Proven.
    assert_eq!(cr.outcome, Outcome::Audited);
    assert!(matches!(cr.coverage, Some(CoverageOutcome::Unknown(_))));
}

#[test]
fn ordinary_match_has_no_coverage_claim() {
    let src =
        "config Opt = None | Some(Int)\nlet a = match Some(3) {\n  None => 0\n  Some(k) => k\n}\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0].as_ref().expect("should check");
    assert_eq!(cr.outcome, Outcome::Proven);
    assert_eq!(cr.coverage, None);
}

#[test]
fn grade_assertion_satisfied_and_downgrade_ok() {
    // Arithmetic bridge closure is occurrence-based; both assertions are
    // satisfied at Proven, and @Derived remains a free downgrade.
    for (src, name, grade) in [
        ("let a: Int @Proven = 42", "a", Outcome::Proven),
        ("let b: Int @Audited = 1 + 2", "b", Outcome::Proven),
        ("let c: Int @Derived = 1 + 2", "c", Outcome::Proven),
    ] {
        let module = parse(src).expect("parse");
        let results = check_module(&module);
        let cr = results[0]
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("{src}: {n}: {e:?}"));
        assert_eq!(cr.name, name, "{src}");
        assert_eq!(cr.outcome, grade, "{src}");
    }
}

#[test]
fn grade_over_claim_is_epistemic_erasure() {
    // Comparisons still have an open primitive obligation, so claiming Proven
    // remains an epistemic over-claim and is erased.
    let module = parse("let d: Bool @Proven = 1 < 2").expect("parse");
    let (name, err) = check_module(&module)
        .into_iter()
        .next()
        .unwrap()
        .expect_err("over-claiming @Proven must fail");
    assert_eq!(name, "d");
    assert_eq!(
        err,
        LowerError::GradeErasure {
            asserted: "Proven".to_string(),
            actual: "Audited".to_string(),
        }
    );
}

#[test]
fn test_unresolved_function_call() {
    let source = "let z = unknown(42)";
    let module = parse(source).expect("call expression should parse");
    let results = check_module(&module);

    assert_eq!(results.len(), 1);
    let (name, err) = results
        .into_iter()
        .next()
        .unwrap()
        .expect_err("unresolved call should fail lowering");

    assert_eq!(name, "z");
    assert_eq!(err, LowerError::Unresolved("unknown".to_string()));
}

#[test]
fn test_record_and_field_proven() {
    let source = r#"
        let p = Item { x: 1, y: 2 }
        let a = p.x
    "#;
    let module = parse(source).expect("record program should parse");
    let results = check_module(&module);

    assert_eq!(results.len(), 2);

    let res_p = results[0]
        .as_ref()
        .expect("let p should lower & type-check successfully");
    assert_eq!(res_p.name, "p");
    assert_eq!(res_p.outcome, Outcome::Proven);
    assert_eq!(
        res_p.ty,
        Some(TrTy::Record(vec![
            ("x".to_string(), TrTy::Con("Int")),
            ("y".to_string(), TrTy::Con("Int")),
        ]))
    );

    let res_a = results[1]
        .as_ref()
        .expect("let a should lower & type-check successfully");
    assert_eq!(res_a.name, "a");
    assert_eq!(res_a.outcome, Outcome::Proven);
    assert_eq!(res_a.ty, Some(TrTy::Con("Int")));
}

#[test]
fn arithmetic_int_float_and_mixed_promotion_typecheck_proven() {
    // Int+Int→Int, Float+Float→Float, and mixed Int+Float→Float (via the
    // Int↪Float promotion witness) all type-check through accepted arithmetic
    // bridge proofs with the expected type.
    let cases = [
        ("let a = 1 + 2", "a", TrTy::Con("Int")),
        ("let b = 1.5 + 2.5", "b", TrTy::Con("Float")),
        ("let c = 1 + 2.5", "c", TrTy::Con("Float")),
        ("let d = 3.0 * 2", "d", TrTy::Con("Float")),
        ("let e = 10 - 4 * 2", "e", TrTy::Con("Int")),
        // Div forces the field of fractions: Int/Int → Float.
        ("let q = 7 / 2", "q", TrTy::Con("Float")),
        ("let h = 9.0 / 4.0", "h", TrTy::Con("Float")),
    ];
    for (src, name, want) in cases {
        let module = parse(src).unwrap_or_else(|e| panic!("{src}: parse {e:?}"));
        let results = check_module(&module);
        assert_eq!(results.len(), 1, "{src}");
        let cr = results[0]
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("{src}: {n}: {e:?}"));
        assert_eq!(cr.name, name, "{src}");
        assert_eq!(cr.outcome, Outcome::Proven, "{src} wrong grade");
        assert_eq!(cr.ty, Some(want), "{src} wrong type");
    }
}

#[test]
fn function_using_arithmetic_reaches_proven() {
    // `n + n` defaults the parameter to Int, so `double : Int → Int` and the
    // applied result types as Int with both arithmetic bridge occurrences closed.
    let src = "fn double(n) = n + n\nlet r = double(21)";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let cr = results[0].as_ref().expect("double(21) should type-check");
    assert_eq!(cr.name, "r");
    assert_eq!(cr.outcome, Outcome::Proven);
    assert_eq!(cr.ty, Some(TrTy::Con("Int")));
}

#[test]
fn arithmetic_on_string_is_a_type_error() {
    // "hi" + 1 mixes a non-numeric operand → a real type error, not Proven.
    let module = parse("let bad = 1 + \"hi\"").expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let (name, err) = results
        .into_iter()
        .next()
        .unwrap()
        .expect_err("string arithmetic should fail type checking");
    assert_eq!(name, "bad");
    assert!(
        matches!(err, LowerError::TypeError(_)),
        "expected a TypeError, got {err:?}"
    );
}

#[test]
fn str_literal_record_and_field_earn_proven() {
    // String literals, nonempty records, and field access all rest only on
    // discharged introduction/elimination rules.
    let src = "let s = \"hi\"\nlet w = Item { name: \"widget\", base: 10 }\nlet n = w.name\n";
    let module = brix_syntax::parse(src).expect("parse");
    let results = brix_lower::check_module(&module);
    assert_eq!(results.len(), 3);

    let expected = [
        ("s", Outcome::Proven),
        ("w", Outcome::Proven),
        ("n", Outcome::Proven),
    ];
    for (r, (name, grade)) in results.iter().zip(expected) {
        let cr = r
            .as_ref()
            .unwrap_or_else(|(name, e)| panic!("{name}: {e:?}"));
        assert_eq!(cr.name, name);
        assert_eq!(cr.outcome, grade, "{name} has wrong grade");
    }
}

#[test]
fn test_declared_record_config_success() {
    let src = r#"
        config Item = { name: Str, base: Int }
        let w = Item { name: "widget", base: 10 }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let check_res = results[0]
        .as_ref()
        .expect("declared record literal should lower & type-check");
    assert_eq!(check_res.name, "w");
    assert_eq!(check_res.outcome, Outcome::Proven);
}

#[test]
fn test_declared_record_config_missing_field() {
    let src = r#"
        config Item = { name: Str, base: Int }
        let w = Item { name: "widget" }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let (name, err) = results[0]
        .as_ref()
        .expect_err("missing field should fail lowering");
    assert_eq!(name, "w");
    assert_eq!(
        *err,
        LowerError::MissingField {
            config: "Item".to_string(),
            field: "base".to_string(),
        }
    );
}

#[test]
fn test_declared_record_config_unknown_field() {
    let src = r#"
        config Item = { name: Str, base: Int }
        let w = Item { name: "widget", base: 10, extra: 1 }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let (name, err) = results[0]
        .as_ref()
        .expect_err("unknown field should fail lowering");
    assert_eq!(name, "w");
    assert_eq!(
        *err,
        LowerError::UnknownField {
            config: "Item".to_string(),
            field: "extra".to_string(),
        }
    );
}

#[test]
fn test_sum_config_used_as_record_literal_error() {
    let src = r#"
        config Item = Zero | Succ(Nat)
        let w = Item { name: "widget" }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);
    let (name, err) = results[0]
        .as_ref()
        .expect_err("sum config used as record literal should fail lowering");
    assert_eq!(name, "w");
    match err {
        LowerError::Unsupported(msg) => {
            assert!(
                msg.contains("sum config"),
                "expected 'sum config' in message, got: {msg}"
            );
        }
        _ => panic!("Expected LowerError::Unsupported, got {:?}", err),
    }
}

#[test]
fn test_sum_match_honest_outcomes() {
    let src = r#"
        config Opt = None | Some(Int)
        let a = match Some(3) { None => 0 Some(k) => k }
        let b = match None { None => 0 Some(k) => k }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 2);

    let res_a = results[0]
        .as_ref()
        .expect("let a should lower & type-check");
    assert_eq!(res_a.name, "a");
    assert_eq!(res_a.outcome, Outcome::Proven);
    assert_eq!(res_a.ty, Some(TrTy::Con("Int")));

    let res_b = results[1]
        .as_ref()
        .expect("let b should lower & type-check");
    assert_eq!(res_b.name, "b");
    // `None` is a nullary constructor. This used to stay Audited on the
    // grounds that "the current kernel has no zero/unit introduction" — true,
    // but the wrong test: that is what the *structural* coproduct rules must
    // correspond to, and a nullary constructor has no payload to inject, so it
    // is a zero-premise introduction discharged on `g_lit`'s ground instead.
    // See `g_ctor_nullary`'s doc and
    // `soc_regimes::type_realization::tests::zero_arity_intro_generators_are_faithful`.
    //
    // Every leaf here is independently discharged — g_match_split,
    // g_ctor_nullary, g_lit, g_var, g_match — and the match is exhaustive, so
    // it emits `g_match` rather than the undischarged `g_match_catchall`.
    assert_eq!(res_b.outcome, Outcome::Proven);
    assert_eq!(res_b.ty, Some(TrTy::Con("Int")));
}

#[test]
fn test_sum_match_non_exhaustive() {
    let src = r#"
        config Opt = None | Some(Int)
        let c = match Some(3) { Some(k) => k }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 1);

    let (name, err) = results[0]
        .as_ref()
        .expect_err("non-exhaustive match should fail type check");
    assert_eq!(name, "c");
    assert_eq!(
        *err,
        LowerError::TypeError(TypeError::NonExhaustive(vec!["None".to_string()]))
    );
}

/// Direct self-reference is a real type: `config List = Nil | Cons(Int, List)`
/// becomes a μ-type and its values check.
///
/// This previously asserted a refusal. Recursion is now supported, so the
/// assertion is obsolete by feature rather than by convenience — the test is
/// rewritten to pin what the language does instead of what it used to refuse.
#[test]
fn test_direct_recursion_is_supported() {
    let src = r#"
        config List = Nil | Cons(Int, List)
        let empty = Nil
        let three = Cons(1, Cons(2, Cons(3, Nil)))
        let head = match three { Nil => 0  Cons(h, t) => h }
        let tail = match three { Nil => Nil  Cons(h, t) => t }
        let nested = match tail { Nil => 0  Cons(h, t) => h }
    "#;
    let module = parse(src).expect("parse");
    for r in check_module(&module) {
        r.unwrap_or_else(|(n, e)| panic!("binding '{n}' should check, got {e:?}"));
    }
}

/// A recursive scrutinee unfolds before coverage is decided.
///
/// This is the trap the μ-type encoding has to avoid: a `Rec` carries no
/// variants of its own, so reading its shape without unfolding would leave
/// nothing uncovered and pass a non-exhaustive match **vacuously** — accepting
/// unsound code rather than rejecting it.
#[test]
fn test_recursive_match_coverage_is_decided_not_skipped() {
    use brix_lower::CoverageOutcome;

    let src = "config List = Nil | Cons(Int, List)\n\
               let l = Cons(1, Nil)\n\
               let ok = match l { Nil => 0  Cons(h, t) => h } proving exhaustive\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[1].as_ref().expect("should check");
    assert_eq!(cr.coverage, Some(CoverageOutcome::Proven));

    // And a missing arm is still caught, rather than passing vacuously.
    let src = "config List = Nil | Cons(Int, List)\n\
               let l = Cons(1, Nil)\n\
               let bad = match l { Nil => 0 }\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let (_, err) = results[1]
        .as_ref()
        .expect_err("a non-exhaustive recursive match must be refused");
    assert_eq!(
        *err,
        LowerError::TypeError(TypeError::NonExhaustive(vec!["Cons".to_string()]))
    );
}

/// Mutual recursion is refused by name, with the cycle.
///
/// Expansion is by inlining, so `A` and `B` would each acquire a different
/// μ-type depending on which was entered first and the two would not unify.
/// **This used to overflow the stack** — a crash establishes nothing and takes
/// the process with it, which is the one outcome worse than a refusal.
#[test]
fn test_mutually_recursive_configs_are_refused_not_crashed() {
    let src = r#"
        config A = MkA(B) | AEnd
        config B = MkB(A) | BEnd
        let x = MkA(BEnd)
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);

    let (_, err) = results[0]
        .as_ref()
        .expect_err("mutual recursion must be refused");
    match err {
        LowerError::MutuallyRecursiveConfig { cycle, .. } => {
            assert!(
                cycle.len() >= 3 && cycle.first() == cycle.last(),
                "the cycle must close on itself, got {cycle:?}"
            );
        }
        other => panic!("expected MutuallyRecursiveConfig, got {other:?}"),
    }
}

/// A sum variant may carry another `config` — the composition that makes a
/// data model out of data models.
#[test]
fn test_sum_variant_takes_another_config() {
    let src = r#"
        config Attribute = Dark | Earth
        config Stats = { atk: Int }
        config Card = MonsterCard(Attribute, Stats) | SpellCard(Int)

        let s = Stats { atk: 1500 }
        let m = MonsterCard(Earth, s)
        let p = SpellCard(3)
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 3);

    for (i, expected) in [("s", None), ("m", Some("Card")), ("p", Some("Card"))]
        .iter()
        .enumerate()
    {
        let r = results[i]
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("binding '{n}' should check, got {e:?}"));
        assert_eq!(&r.name, expected.0);
        if let Some(ty) = expected.1 {
            assert!(
                format!("{:?}", r.ty).contains(ty),
                "binding '{}' should have type {ty}, got {:?}",
                r.name,
                r.ty
            );
        }
    }
}

/// A variant parameter naming a type that does not exist is reported against
/// the declaration, naming both the variant and the offending type.
#[test]
fn test_unknown_variant_type_names_the_declaration() {
    let src = r#"
        config Card = MonsterCard(Nonexistent)
        let m = MonsterCard(1)
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);

    let (_, err) = results[0].as_ref().expect_err("Nonexistent is not a type");
    assert_eq!(
        *err,
        LowerError::UnknownVariantType {
            config: "Card".to_string(),
            variant: "MonsterCard".to_string(),
            ty: "Nonexistent".to_string(),
        }
    );
}

/// A named-field sum variant checks, and its constructor is applied with the
/// same named syntax it was declared with.
#[test]
fn test_named_field_variant_constructs_and_checks() {
    let src = r#"
        config Frame = Normal | Effect
        config Stats = { atk: Int, def: Int }
        config Card =
            MonsterCard { frame: Frame, stats: Stats }
          | SpellCard { subtype: Int }

        let m = MonsterCard { frame: Effect, stats: Stats { atk: 1500, def: 1400 } }
        let s = SpellCard { subtype: 2 }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 2);

    for r in &results {
        let cr = r
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("binding '{n}' should check, got {e:?}"));
        assert!(
            format!("{:?}", cr.ty).contains("Card"),
            "'{}' should be a Card, got {:?}",
            cr.name,
            cr.ty
        );
    }
}

/// The field checks that apply to a record config apply to a named-field
/// variant too — the desugaring must not lose them.
#[test]
fn test_named_field_variant_field_errors() {
    for (src, expected) in [
        (
            "config C = M { a: Int, b: Int }\nlet x = M { a: 1 }",
            LowerError::MissingField {
                config: "M".to_string(),
                field: "b".to_string(),
            },
        ),
        (
            "config C = M { a: Int }\nlet x = M { a: 1, zz: 2 }",
            LowerError::UnknownField {
                config: "M".to_string(),
                field: "zz".to_string(),
            },
        ),
    ] {
        let module = parse(src).expect("parse");
        let results = check_module(&module);
        let (_, err) = results[0]
            .as_ref()
            .expect_err("field mismatch must be refused");
        assert_eq!(*err, expected, "for: {src}");
    }
}

/// A declared type is a contract, not decoration.
///
/// Every case below previously checked clean — most of them as `@Proven`,
/// which is the part that mattered: a program that looked like it declared a
/// contract collected the strongest grade with the contract unchecked.
#[test]
fn test_declared_types_are_checked() {
    // A `let` annotation must match the inferred type.
    let module = parse("let x: Str = 42").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0].as_ref().expect_err("Str vs Int must be refused");
    assert_eq!(
        *err,
        LowerError::TypeAnnotationMismatch {
            declared: "Str".to_string(),
            inferred: "Int".to_string(),
        }
    );

    // A declared type must name something real, in an annotation or in a
    // config declaration.
    for src in [
        "let y: Nonexistent = 42",
        "config Item = { base: Nonexistent }\nlet z = Item { base: 10 }",
    ] {
        let module = parse(src).expect("parse");
        let results = check_module(&module);
        let (_, err) = results[0]
            .as_ref()
            .expect_err("an undeclared type must be refused");
        assert_eq!(
            *err,
            LowerError::UnknownDeclaredType("Nonexistent".to_string()),
            "for: {src}"
        );
    }

    // A record literal's field values must match the declared field types.
    let module =
        parse("config Item = { name: Str, base: Int }\nlet bad = Item { name: 1, base: \"oops\" }")
            .expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("swapped field types must be refused");
    assert_eq!(
        *err,
        LowerError::RecordFieldTypeMismatch {
            config: "Item".to_string(),
            field: "name".to_string(),
            declared: "Str".to_string(),
            inferred: "Int".to_string(),
        }
    );
}

/// Correct programs still check, including where a declared type is a config
/// and where it is nested inside a named-field variant.
#[test]
fn test_declared_types_accept_agreeing_programs() {
    let src = r#"
        config Frame = Normal | Effect
        config Stats = { atk: Int, def: Int }
        config Card = MonsterCard { frame: Frame, stats: Stats }

        let s: Stats = Stats { atk: 1500, def: 1400 }
        let m: Card = MonsterCard { frame: Effect, stats: s }
        let n: Int = 42
    "#;
    let module = parse(src).expect("parse");
    for r in check_module(&module) {
        r.unwrap_or_else(|(n, e)| panic!("binding '{n}' should check, got {e:?}"));
    }
}

/// A named-field variant's payload is checked with the same rule as a record
/// config's — the desugaring must not create a hole.
#[test]
fn test_named_variant_field_types_are_checked() {
    let src = r#"
        config Card = MonsterCard { atk: Int }
        let bad = MonsterCard { atk: "not a number" }
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("a variant payload field must be checked");
    assert_eq!(
        *err,
        LowerError::RecordFieldTypeMismatch {
            config: "MonsterCard".to_string(),
            field: "atk".to_string(),
            declared: "Int".to_string(),
            inferred: "Str".to_string(),
        }
    );
}

/// Comparison types to `Bool`, and does so honestly: `g_cmp` asserts an
/// operation semantics the kernel does not own, so the result is capped at
/// `@Audited` exactly as arithmetic is.
#[test]
fn test_comparison_types_to_bool_at_audited() {
    let src = r#"
        config Stats = { atk: Int, def: Int }
        let a = Stats { atk: 1500, def: 1400 }
        let wins = a.atk > 1000
        let same = a.atk == a.def
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);

    for (i, name) in ["a", "wins", "same"].iter().enumerate() {
        let cr = results[i]
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
        assert_eq!(&cr.name, name);
    }
    for i in [1, 2] {
        let cr = results[i].as_ref().unwrap();
        assert_eq!(
            cr.ty,
            Some(bool_ty()),
            "{} should be Bool — a two-variant sum, so a boolean match is \
             coverage-certifiable like any other sum",
            cr.name
        );
        assert_eq!(
            cr.outcome,
            Outcome::Audited,
            "{} must not claim more than g_cmp earns",
            cr.name
        );
    }
}

/// A boolean literal is discharged like the other literal introductions: it
/// establishes `HasType(true, Bool)` and asserts nothing further.
#[test]
fn test_bool_literal_earns_proven() {
    for (src, name) in [("let t = true", "t"), ("let f = false", "f")] {
        let module = parse(src).expect("parse");
        let results = check_module(&module);
        let cr = results[0]
            .as_ref()
            .unwrap_or_else(|(n, e)| panic!("{n}: {e:?}"));
        assert_eq!(cr.name, name);
        assert_eq!(cr.ty, Some(bool_ty()));
        assert_eq!(cr.outcome, Outcome::Proven);
    }
}

/// Comparison does not promote: mixing types is refused rather than silently
/// coerced, because choosing which side moves is a decision a structural split
/// may not make (ADR-0015 D-SPLIT).
#[test]
fn test_comparison_operands_must_agree() {
    let module = parse("let x = 1 > \"a\"").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("comparing Int to Str must be refused");
    assert!(
        matches!(err, LowerError::TypeError(_)),
        "expected a type error, got {err:?}"
    );
}

/// A boolean `match` is coverage-certified like any other sum, and a missing
/// case is caught.
///
/// This is the payoff of `Bool` being a real two-variant sum rather than an
/// opaque constructor: "did you handle both cases" is the question a rules
/// engine asks constantly, and it gets a kernel certificate rather than a
/// convention.
#[test]
fn test_boolean_match_is_coverage_certified() {
    use brix_lower::CoverageOutcome;

    let src = "let a = match 1 > 2 {\n  true => 10\n  false => 20\n} proving exhaustive\n";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0].as_ref().expect("should check");
    assert_eq!(cr.coverage, Some(CoverageOutcome::Proven));

    // The typing result stays capped by `g_cmp`; coverage is a separate claim.
    assert_eq!(cr.outcome, Outcome::Audited);

    // A missing arm is a type error naming the uncovered constructor.
    let module = parse("let b = match 1 > 2 {\n  true => 10\n}\n").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("a missing boolean case must be refused");
    assert_eq!(
        *err,
        LowerError::TypeError(TypeError::NonExhaustive(vec!["false".to_string()]))
    );
}

/// Branching on a comparison — the shape every rule in a real engine has.
#[test]
fn test_branch_on_comparison() {
    let src = r#"
        config Outcome = AttackerWins | DefenderWins

        fn resolve(atk: Int, def: Int) = match atk > def {
          true  => AttackerWins
          false => DefenderWins
        }

        let r = resolve(1800, 1500)
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(cr.name, "r");
    assert!(
        format!("{:?}", cr.ty).contains("Outcome"),
        "expected Outcome, got {:?}",
        cr.ty
    );
}

/// A recursive `fn` now checks: the recursive call is a hypothesis lookup
/// under the definition's own declared type, not an inlined copy.
///
/// This previously asserted a refusal, and before that it overflowed the
/// stack. The refusal was always a guard rather than a design — the standard
/// treatment assumes the function's type, checks the body under that
/// assumption, and discharges, which is what `Expr::Fix` now does.
#[test]
fn test_recursive_fn_checks() {
    let src = "config Nat = Zero | Succ(Nat)\n\
               fn depth(n: Nat): Int = match n { Zero => 0  Succ(k) => depth(k) }\n\
               let d = depth(Succ(Succ(Zero)))";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(cr.ty, Some(TrTy::Con("Int")));
    assert_eq!(
        cr.outcome,
        Outcome::Audited,
        "capped by the undischarged `g_fix` — assuming what is being \
         established is not a correspondence the kernel owns"
    );
}

/// A fold over a generic recursive collection — the thing a core library is
/// made of, and the reason recursion was the blocker.
#[test]
fn test_fold_over_a_generic_list() {
    let src = "config List<T> = Nil | Cons(T, List<T>)\n\
               fn total(l: List<Int>): Int = match l { Nil => 0  Cons(h, t) => h + total(t) }\n\
               let s = total(Cons(10, Cons(20, Nil)))";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(cr.ty, Some(TrTy::Con("Int")));
}

/// A recursive definition must declare its type: it cannot be inferred from a
/// body that mentions the name being defined.
#[test]
fn test_recursive_fn_requires_annotation() {
    for (src, missing) in [
        ("fn loopy(n) = loopy(n)\nlet x = loopy(1)", "return type"),
        ("fn loopy(n): Int = loopy(n)\nlet x = loopy(1)", "parameter"),
    ] {
        let module = parse(src).expect("parse");
        let results = check_module(&module);
        let (_, err) = results[0]
            .as_ref()
            .expect_err("an unannotated recursive fn must be refused");
        match err {
            LowerError::RecursiveFunctionNeedsAnnotation {
                function,
                missing: m,
            } => {
                assert_eq!(function, "loopy");
                assert!(m.contains(missing), "expected '{missing}', got '{m}'");
            }
            other => panic!("expected RecursiveFunctionNeedsAnnotation, got {other:?}"),
        }
    }
}

/// Non-recursive nesting is unaffected — the guard must not catch a function
/// that merely calls another one twice.
#[test]
fn test_non_recursive_calls_still_inline() {
    let src = "fn twice(n) = n + n\nfn quad(n) = twice(n) + twice(n)\nlet x = quad(3)";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
}

/// `then` and `and` lower onto the kernel's own composition operators.
///
/// These were the only binary operators in the language with no lowering at
/// all, which left Brix able to express configurations and unable to express
/// witnesses — half a language in a two-piece paradigm.
#[test]
fn test_composition_operators_lower() {
    // Parallel composition is a `Tensor`: two arrows side by side, no shared
    // endpoint required, so it composes unconditionally.
    let module = parse("let pair = 1 and \"x\"").expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(
        cr.ty,
        Some(TrTy::Prod(
            Box::new(TrTy::Con("Int")),
            Box::new(TrTy::Con("Str"))
        ))
    );
    assert_eq!(cr.outcome, Outcome::Proven);

    // Sequential composition requires a shared middle object, and `1`'s
    // destination is not `2`'s source — so it is refused, by name.
    let module = parse("let x = 1 then 2").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("a composition with no shared middle must be refused");
    assert_eq!(
        *err,
        LowerError::TypeError(TypeError::CompositionEndpointMismatch),
        "the diagnostic must name the composition condition, not a bare structural failure"
    );
}

/// `witness w = e` is checked, not dropped.
///
/// The AST calls it sugar-equivalent to `let` and keeps it distinct only for
/// round-trip fidelity — but it lowered to nothing, so the one binding form
/// *named* for the witness half of the paradigm produced no judgement at all.
#[test]
fn test_witness_binding_is_checked() {
    let module = parse("let a = 42\nwitness w = a").expect("parse");
    let results = check_module(&module);
    assert_eq!(results.len(), 2, "the witness binding must be checked too");
    let cr = results[1]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(cr.name, "w");
    assert_eq!(cr.ty, Some(TrTy::Con("Int")));
}

/// A `fn`'s declared parameter and return types are contracts.
///
/// They were read for their names only, so `fn f(x: Str): Str = x` accepted
/// `f(42)` and published `@Proven` over it — the arrow that got witnessed was
/// not the arrow that was written.
#[test]
fn test_fn_declared_types_are_contracts() {
    let module = parse("fn f(x: Str): Str = x\nlet r = f(42)").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0].as_ref().expect_err("Str vs Int must be refused");
    assert_eq!(
        *err,
        LowerError::ParamTypeMismatch {
            function: "f".to_string(),
            param: "x".to_string(),
            declared: "Str".to_string(),
            inferred: "Int".to_string(),
        }
    );

    let module = parse("fn g(n: Int): Str = n\nlet r = g(1)").expect("parse");
    let results = check_module(&module);
    let (_, err) = results[0]
        .as_ref()
        .expect_err("a wrong return type must be refused");
    assert!(
        matches!(err, LowerError::ReturnTypeMismatch { .. }),
        "{err:?}"
    );
}

/// A declared parameter type binds **before** the body is inferred, which is
/// what makes a function over a generic recursive collection writable at all.
///
/// An unannotated `Lam` binds a fresh unification variable and infers the body
/// with the parameter unconstrained, so `match l { Nil => … }` cannot resolve
/// its scrutinee. This is the whole reason `LamAnn` exists.
#[test]
fn test_fn_over_generic_collection() {
    let src = r#"
        config List<T> = Nil | Cons(T, List<T>)

        fn head_or(l: List<Int>, d: Int): Int = match l {
          Nil       => d
          Cons(h,t) => h
        }

        let x = head_or(Cons(5, Nil), 0)
    "#;
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert_eq!(cr.ty, Some(TrTy::Con("Int")));
}

/// `Bool` is nameable in a declaration.
///
/// It has been a real two-variant sum in the checker since #297, but was not
/// among the resolvable type names — so a config could hold a boolean it could
/// not declare.
#[test]
fn test_bool_is_a_declarable_type() {
    let src = "config Flagged = MkFlagged { on: Bool }\nlet f = MkFlagged { on: true }";
    let module = parse(src).expect("parse");
    let results = check_module(&module);
    let cr = results[0]
        .as_ref()
        .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"));
    assert!(format!("{:?}", cr.ty).contains("Bool"), "{:?}", cr.ty);

    // And the declared type is still a contract.
    let module = parse("config F = MkF { on: Bool }\nlet bad = MkF { on: 1 }").expect("parse");
    let results = check_module(&module);
    assert!(
        results[0].is_err(),
        "an Int where Bool is declared must be refused"
    );
}

// ===========================================================================
// Beta 1 lane T: occurrence-scoped comparison typing (contract F5, C-13,
// owner D-CMP-1). `TypingCmpV1` closes a comparison *occurrence* over a uniform
// sort under `brix.typing.cmp@1`; that certifies `HasType`, never truth.
// ===========================================================================

mod lane_t {
    use brix_kernel::{TermKind, TypingProfile};
    use brix_lower::{check_module, check_module_in, CheckResult};
    use brix_semantic::Outcome;
    use brix_syntax::parse;
    use soc_regimes::type_realization::{bool_ty, g_cmp, Ty, TyCtx};

    type Checked = Result<CheckResult, (String, brix_lower::LowerError)>;

    fn run(src: &str, profile: TypingProfile, ctx: TyCtx) -> Vec<Checked> {
        check_module_in(&parse(src).expect("parse"), profile, ctx)
    }

    fn last_ok(results: Vec<Checked>) -> CheckResult {
        results
            .into_iter()
            .last()
            .expect("one result")
            .unwrap_or_else(|(n, e)| panic!("'{n}' should check, got {e:?}"))
    }

    /// The statuses of every comparison occurrence in an accepted proof.
    fn cmp_closed(cr: &CheckResult) -> Vec<bool> {
        cr.typing_proof
            .occurrences()
            .iter()
            .filter(|o| *o.generator() == g_cmp())
            .map(|o| o.is_closed())
            .collect()
    }

    fn term_mentions_scalar_cmp(kind: &TermKind) -> bool {
        match kind {
            TermKind::PrimScalarCmp { .. } => true,
            TermKind::Lam { body, .. } => term_mentions_scalar_cmp(body),
            TermKind::RealizesComp { left, right } | TermKind::RealizesTensor { left, right } => {
                term_mentions_scalar_cmp(left) || term_mentions_scalar_cmp(right)
            }
            _ => false,
        }
    }

    const OPS: [&str; 6] = ["<", "<=", ">", ">=", "==", "!="];

    /// Typed inputs `a_<sort>`, `b_<sort>` for every sort the matrix probes.
    fn inputs() -> (TyCtx, Vec<(&'static str, bool)>) {
        let rec = Ty::Rec(
            "L".into(),
            Box::new(Ty::Sum(
                "L".into(),
                vec![
                    ("Nil".into(), vec![]),
                    ("Cons".into(), vec![Ty::Con("Int"), Ty::RecVar("L".into())]),
                ],
            )),
        );
        let sorts: Vec<(&'static str, Ty, bool)> = vec![
            ("Nat", Ty::Con("Nat"), true),
            ("Int", Ty::Con("Int"), true),
            ("Rat", Ty::Con("Rat"), true),
            ("Real", Ty::Con("Real"), true),
            ("Float", Ty::Con("Float"), true),
            ("Str", Ty::Con("Str"), true),
            ("Date", Ty::NativeDate, true),
            // Capped: Complex has no order, Bool ordering is excluded, and the
            // raw `Con("Date")` is not the native sort.
            ("Complex", Ty::Con("Complex"), false),
            ("Bool", bool_ty(), false),
            ("RawDate", Ty::Con("Date"), false),
            ("Rec", Ty::Record(vec![("n".into(), Ty::Con("Int"))]), false),
            (
                "Fn",
                Ty::Fn(Box::new(Ty::Con("Int")), Box::new(Ty::Con("Int"))),
                false,
            ),
            ("List", rec, false),
        ];
        let mut ctx = TyCtx::new();
        let mut table = Vec::new();
        for (name, ty, closes) in sorts {
            ctx = ctx
                .extend(format!("a_{name}"), ty.clone())
                .extend(format!("b_{name}"), ty);
            table.push((name, closes));
        }
        (ctx, table)
    }

    #[test]
    fn opaque_cmp_leaf_closes_only_uniform_sorts() {
        let (ctx, table) = inputs();
        for (sort, closes) in &table {
            for op in OPS {
                let src = format!("let r = a_{sort} {op} b_{sort}");
                let legacy = last_ok(run(&src, TypingProfile::Legacy, ctx.clone()));
                assert_eq!(
                    cmp_closed(&legacy),
                    vec![false],
                    "{sort} {op}: the legacy profile never closes a comparison"
                );
                assert_eq!(legacy.outcome, Outcome::Audited, "{sort} {op} legacy");

                let native = last_ok(run(&src, TypingProfile::CmpV1, ctx.clone()));
                assert_eq!(native.ty, Some(bool_ty()), "{sort} {op}");
                assert_eq!(
                    cmp_closed(&native),
                    vec![*closes],
                    "{sort} {op}: closure must hold exactly for uniform sorts"
                );
                assert_eq!(
                    native.outcome,
                    if *closes {
                        Outcome::Proven
                    } else {
                        Outcome::Audited
                    },
                    "{sort} {op}"
                );
                // The derivation never changes with the profile; only the
                // proof built over it does.
                assert_eq!(native.tree_derivation.id(), legacy.tree_derivation.id());
                assert_eq!(native.context, legacy.context);
                if *closes {
                    assert_ne!(native.proposition, legacy.proposition, "{sort} {op}");
                    assert_ne!(native.certificate, legacy.certificate, "{sort} {op}");
                } else {
                    assert_eq!(native.proposition, legacy.proposition, "{sort} {op}");
                }
            }
        }
    }

    #[test]
    fn exhaustive_comparison_matrix_through_production_elaboration() {
        let (ctx, table) = inputs();
        let g = |s: &str| format!("a_{s}");

        // Failed mixed endpoints: every pairing of distinct sorts is refused at
        // elaboration (no promotion), in both profiles.
        for (x, _) in &table {
            for (y, _) in &table {
                if x == y {
                    continue;
                }
                let src = format!("let r = {} <= b_{y}", g(x));
                for profile in [TypingProfile::Legacy, TypingProfile::CmpV1] {
                    let res = run(&src, profile, ctx.clone());
                    let (_, err) = res[0].as_ref().expect_err("mixed endpoints must fail");
                    assert!(
                        matches!(err, brix_lower::LowerError::TypeError(_)),
                        "{x} vs {y}: {err:?}"
                    );
                }
            }
        }
        // Same through plain literals.
        for src in [
            "let r = 1 <= \"a\"",
            "let r = \"a\" == 1.5",
            "let r = 1 < 1.5",
        ] {
            let res = run(src, TypingProfile::CmpV1, TyCtx::new());
            assert!(res[0].is_err(), "{src}");
        }

        // The full sort x operator matrix reaches the same decision in the
        // *exhaustive* form: no sort/op pair is closed by anything but its sort.
        let mut closed_pairs = 0;
        for (sort, closes) in &table {
            for op in OPS {
                let src = format!("let r = a_{sort} {op} b_{sort}");
                let cr = last_ok(run(&src, TypingProfile::CmpV1, ctx.clone()));
                assert_eq!(cmp_closed(&cr), vec![*closes]);
                closed_pairs += usize::from(*closes);
            }
        }
        assert_eq!(closed_pairs, 7 * 6, "7 uniform sorts x 6 operators");

        // Bool sum: a comparison over booleans stays capped, including the
        // literal forms.
        for src in ["let r = true == false", "let r = true < false"] {
            let cr = last_ok(run(src, TypingProfile::CmpV1, TyCtx::new()));
            assert_eq!(cmp_closed(&cr), vec![false], "{src}");
            assert_eq!(cr.outcome, Outcome::Audited, "{src}");
        }

        // Literal Int, Float and Str comparisons close; their legacy twins do
        // not, and keep their bytes.
        for src in [
            "let r = 1 <= 2",
            "let r = 1.5 >= 2.5",
            "let r = \"a\" < \"b\"",
        ] {
            let native = last_ok(run(src, TypingProfile::CmpV1, TyCtx::new()));
            assert_eq!(cmp_closed(&native), vec![true], "{src}");
            assert_eq!(native.outcome, Outcome::Proven, "{src}");
        }

        // Functions: a comparison under a lambda closes for a uniform sort,
        // and an unresolved inference variable never closes.
        let lam = last_ok(run(
            "fn le(x: Int, y: Int) = x <= y\nlet r = le(1, 2)",
            TypingProfile::CmpV1,
            TyCtx::new(),
        ));
        assert_eq!(cmp_closed(&lam), vec![true]);
        let poly = run(
            "fn same(x, y) = x == y\nlet r = same(1, 2)",
            TypingProfile::CmpV1,
            TyCtx::new(),
        );
        let poly = last_ok(poly);
        // `x == y` is inferred at Int by the call, so this one closes; the
        // uninstantiated polymorphic function value does not close anything.
        assert_eq!(cmp_closed(&poly), vec![true]);
        let open_fn = run(
            "fn same(x, y) = x == y\nlet r = same",
            TypingProfile::CmpV1,
            TyCtx::new(),
        );
        if let Some(Ok(cr)) = open_fn.last() {
            assert!(
                cmp_closed(cr).iter().all(|closed| !closed),
                "an uninstantiated comparison must stay open"
            );
        }

        // Recursion: the comparison inside a recursive function still closes
        // at Int, and the `Fix` leaf is not a comparison.
        let rec = last_ok(run(
            "fn count(n: Int): Int = match n <= 0 { true => 0  false => count(n - 1) }\n\
             let r = count(3)",
            TypingProfile::CmpV1,
            TyCtx::new(),
        ));
        assert!(
            cmp_closed(&rec).iter().all(|c| *c) && !cmp_closed(&rec).is_empty(),
            "every comparison occurrence in the recursive body is an Int comparison"
        );

        // Catch-all: closing the comparison does not discharge the catch-all
        // obligation, so the grade stays capped.
        let catch = last_ok(run(
            "let r = match 1 <= 2 { true => 1  _ => 2 }",
            TypingProfile::CmpV1,
            TyCtx::new(),
        ));
        assert_eq!(cmp_closed(&catch), vec![true]);
        assert_eq!(
            catch.outcome,
            Outcome::Audited,
            "a closed comparison must not launder the catch-all arm"
        );
        let legacy_catch = last_ok(run(
            "let r = match 1 <= 2 { true => 1  _ => 2 }",
            TypingProfile::Legacy,
            TyCtx::new(),
        ));
        assert_eq!(cmp_closed(&legacy_catch), vec![false]);

        // Truth vs HasType: the closure certifies typing only. The accepted
        // proposition is the HasType conditional, its term contains no scalar
        // comparison proof, and it is a different artifact from the gate-profile
        // truth predicate of the same operands.
        let cr = last_ok(run("let r = 1 <= 2", TypingProfile::CmpV1, TyCtx::new()));
        let proof = &cr.typing_proof;
        assert_eq!(proof.profile(), TypingProfile::CmpV1);
        assert!(!term_mentions_scalar_cmp(&proof.term().kind));
        let truth = brix_kernel::cmp_pred(brix_kernel::ScalarOp::Le, brix_kernel::ScalarSort::Int);
        assert_ne!(proof.proposition_id(), truth);
        assert!(matches!(
            proof.proposition(),
            brix_kernel::Prop::Impl(..) | brix_kernel::Prop::Realizes(..)
        ));
        // The comparison would be *false* for `2 <= 1`; typing is identical in
        // shape (still closed, still Proven) because it never evaluated it.
        let falsy = last_ok(run("let r = 2 <= 1", TypingProfile::CmpV1, TyCtx::new()));
        assert_eq!(cmp_closed(&falsy), vec![true]);
        assert_eq!(falsy.outcome, Outcome::Proven);
    }

    /// Frozen from the pre-lane-T tree (`816fe91`): proposition, context,
    /// certificate, derivation and kernel certificate ids of comparison-bearing
    /// and control programs under the legacy profile.
    const FROZEN: &[(&str, &str, &str, &str, &str)] = &[
        (
            "let a = 1 <= 2",
            "Audited",
            "45d445bca6cc5525bedee00e21236fe20bfd3ea50801d8bcf229507ce889d0be",
            "342109d9b594ddcc80eee1d3149354f89ea2e8af0e82f84814ddf0037f5612fa",
            "fd27b24e1587cd36e2d85539b0a06d3f0dcd6fd3f3ffe1ca67468b6d950b7e7f",
        ),
        (
            "let a = 1 == 2",
            "Audited",
            "5351537ba2c7582ee3d4a6c0de4581eb9211fc703d3c5752ebd5ed9cbc1858c4",
            "10b83aa26cfc3ae183521c0279b95571ba82cd9846803233fc2bfc8ebe7f2043",
            "6134fc82675e446538865c63378816dc55cfd6e3acdb34acd1d85ac4682f4fb2",
        ),
        (
            "let a = \"a\" < \"b\"",
            "Audited",
            "5dfb13e0a7f815812730da00160fc343e276194770bd5c3a954fd56d1b658506",
            "9d127dace8570f3d677133784f5a2b141a8aa4331bdb48fdf38b94b73aa5d815",
            "4e03b0871290e14fd05af50939e47a2867bb02af79207bcc78887facd3887451",
        ),
        (
            "let a = 1.5 >= 2.5",
            "Audited",
            "2a8a899427c208e746892bad10ca81f311c68fb4687938ff8d07b13afaee10d3",
            "21881c1ac64dc43fbecc8c337b20aa3577968c9557244acf3ede5778d296ef19",
            "58ae230ab6fa8e2464a6aec87620dfefc9b3061eceaaf8526a2ecc2e55d55b08",
        ),
        (
            "let a = true == false",
            "Audited",
            "8d9d9ada17a53e54e36e3d49d360a377548271867881c8664a3b3c5b0c98d3b7",
            "4ea4498dcf0930e75a0e4936cdb83b6ea9500295f79f9da9ba1242035ae32ef8",
            "a876fec110c5e8247af5569890c875e18cbd255c79dba94d7d5131fdea77b76a",
        ),
        (
            "let a = 1 + 2",
            "Proven",
            "d4a2debdbb0da68ed56c6d650930ec41e96011c567076b6f5a4f37aea8476530",
            "9630908345b0098fc352c578e406819f27810e524afb8fcec2271a7a9b26ccad",
            "19d39adb296481a0c4f69d8a0332a1aa9d175951f7eb20df452e25501b144f0f",
        ),
        (
            "let a = 42",
            "Proven",
            "5342435a4f8cc1b96e83c31a0833d122f042a990d3a59c7ba3091e4ec63892c1",
            "19005b0f990b405af02815511c6f4093e15384de26daf5f067c087871e696b5f",
            "a16119c787eff59169a6d03bba57df174b0bf4223314bdb263d8e4bdfe21f52d",
        ),
        (
            "fn gt(x: Int, y: Int) = x > y\nlet a = gt(3, 2)",
            "Audited",
            "938b34f5b16377657357a49d49e04f6ba86c87587f45478e3ab12545ecb2e1a4",
            "f1a23a9007fdd830a03e0852493789aceb7e562800a2a22fb5030d6473d70950",
            "c623382870d7bfb40ecf911e138b2502e657d61359f08e89789f5b4a4459e6bc",
        ),
    ];
    const FROZEN_CONTEXT: &str = "a7d1f9a56c727ac00ad5dd6dd97d4af1e943df9f605efcc265248c2c7b355c5c";

    #[test]
    fn legacy_cmp_proposition_and_derivation_remain_byte_identical() {
        for (src, outcome, proposition, derivation, kernel_cert) in FROZEN {
            let module = parse(src).expect("parse");
            // The historical entry point and the explicit-profile one agree.
            let via_old = check_module(&module);
            let via_new = check_module_in(&module, TypingProfile::Legacy, TyCtx::new());
            for results in [via_old, via_new] {
                let cr = results.last().unwrap().as_ref().expect("checks");
                assert_eq!(format!("{:?}", cr.outcome), *outcome, "{src}");
                assert_eq!(cr.proposition.to_hex(), *proposition, "{src}: proposition");
                assert_eq!(cr.context.to_hex(), FROZEN_CONTEXT, "{src}: context");
                assert_eq!(
                    cr.tree_derivation.id().to_hex(),
                    *derivation,
                    "{src}: derivation"
                );
                assert_eq!(
                    cr.typing_proof.certificate().certificate_id.to_hex(),
                    *kernel_cert,
                    "{src}: kernel certificate"
                );
                assert_eq!(cr.typing_proof.profile(), TypingProfile::Legacy);
            }
        }
        // The native profile leaves the derivation, context and every
        // non-closing program byte-identical; only a newly closed comparison
        // gets its own proposition, term, certificate and grade.
        let mut moved = 0;
        for (src, _, proposition, derivation, kernel_cert) in FROZEN {
            let module = parse(src).expect("parse");
            let cr = check_module_in(&module, TypingProfile::CmpV1, TyCtx::new())
                .pop()
                .unwrap()
                .expect("checks");
            assert_eq!(cr.tree_derivation.id().to_hex(), *derivation, "{src}");
            assert_eq!(cr.context.to_hex(), FROZEN_CONTEXT, "{src}");
            if cr.proposition.to_hex() == *proposition {
                // A non-closing proof is still *issued* under the new verifier,
                // so its kernel certificate is a new artifact while the
                // published proposition is unchanged.
                assert_ne!(
                    cr.typing_proof.certificate().certificate_id.to_hex(),
                    *kernel_cert,
                    "{src}: a profile-issued certificate never reuses a legacy id"
                );
            } else {
                moved += 1;
            }
        }
        // 1<=2, 1==2, "a"<"b", 1.5>=2.5 and gt(3,2) close; Bool/arith/literal do not.
        assert_eq!(moved, 5, "exactly the uniform-sort comparisons move");
    }

    /// A materialized native context: a typed input whose assumption bytes use
    /// the native Date tag, decoded only under `brix.typing.cmp@1`.
    mod native_input {
        use super::*;
        use brix_semantic::{
            encode_context_model_v2, ArtifactRefV2, ContextDimensionsV2, ContextModelV2,
            ContextResolverV2, ModelLimits, ScenarioModeV2,
        };
        use soc_regimes::context_validation::{
            decode_closed_ty, decode_closed_ty_in_profile, encode_closed_ty,
            ty_context_from_model_v2, typed_assumption, TyDecodeError, TyDecodeLimits,
        };

        pub fn dims(kernel_profile: &str) -> ContextDimensionsV2 {
            ContextDimensionsV2 {
                parent: None,
                program: None,
                world: None,
                namespace: "n".into(),
                tenant: "t".into(),
                principal: "p".into(),
                capability_view: "c".into(),
                scenario_mode: ScenarioModeV2::Production,
                branch: None,
                valid_time_start: 1,
                valid_time_end: 9,
                transaction_time: None,
                correction_time: None,
                simulation_time: None,
                observation_profile: "obs@1".into(),
                redaction_profile: "redact@1".into(),
                kernel_profile: kernel_profile.into(),
                regime_profile: "brix.type@1".into(),
                axiom_profile: "none".into(),
                validity_start: 1,
                validity_end: 9,
                step_budget: 1000,
                depth_budget: 64,
            }
        }

        pub struct NoResolver;
        impl ContextResolverV2 for NoResolver {
            fn context_bytes(&self, _: &brix_semantic::ContextId) -> Option<Vec<u8>> {
                None
            }
            fn artifact_bytes(&self, _: &ArtifactRefV2) -> Option<Vec<u8>> {
                None
            }
        }

        /// Materialize `start: Date`, `due: Date` under the given kernel profile.
        pub fn materialize(profile: &str) -> Result<TyCtx, String> {
            let d = dims(profile);
            let model = ContextModelV2::new(
                d.clone(),
                vec![
                    typed_assumption("start", &Ty::NativeDate),
                    typed_assumption("due", &Ty::NativeDate),
                ],
            )
            .map_err(|e| format!("{e:?}"))?;
            ty_context_from_model_v2(
                &encode_context_model_v2(&model),
                model.id(),
                &d,
                ModelLimits::default(),
                &NoResolver,
            )
            .map_err(|e| format!("{e:?}"))
        }

        #[test]
        fn native_input_closes_only_in_the_new_profile() {
            let ctx = materialize("brix.typing.cmp@1").expect("native context");
            assert_eq!(ctx.get("start"), Some(&Ty::NativeDate));
            for op in OPS {
                let src = format!("let r = start {op} due");
                let legacy = last_ok(run(&src, TypingProfile::Legacy, ctx.clone()));
                assert_eq!(cmp_closed(&legacy), vec![false], "{op}");
                assert_eq!(legacy.outcome, Outcome::Audited);
                let native = last_ok(run(&src, TypingProfile::CmpV1, ctx.clone()));
                assert_eq!(cmp_closed(&native), vec![true], "{op}");
                assert_eq!(native.outcome, Outcome::Proven, "{op}");
                // The materialized context identity is the proof's context.
                assert_eq!(native.context, ctx.context());
                native
                    .typing_proof
                    .recheck(
                        &native.tree_derivation,
                        &ctx.context(),
                        brix_kernel::Budget::new(10_000, 256),
                    )
                    .expect("independent re-verification under the new profile");
            }
            // The legacy context kernel profile refuses the native assumption.
            assert!(materialize("brix.kernel@1").is_err());
        }

        #[test]
        fn native_bytes_are_distinct_and_decode_only_under_the_native_profile() {
            let native = encode_closed_ty(&Ty::NativeDate);
            let raw = encode_closed_ty(&Ty::Con("Date"));
            let nominal = encode_closed_ty(&Ty::Sum("Date".into(), vec![("D".into(), vec![])]));
            assert_ne!(native, raw);
            assert_ne!(native, nominal);
            assert_ne!(raw, nominal);
            let limits = TyDecodeLimits::default();
            assert_eq!(
                decode_closed_ty(&native, limits),
                Err(TyDecodeError::UnknownType(9)),
                "legacy decoder must not admit ordinal 9"
            );
            assert_eq!(
                decode_closed_ty_in_profile(&native, limits, TypingProfile::CmpV1),
                Ok(Ty::NativeDate)
            );
            // The raw constant is not a legacy-decodable constant either (it was
            // never one of the frozen scalar constants), and never becomes the
            // native type under any profile.
            assert!(matches!(
                decode_closed_ty_in_profile(&raw, limits, TypingProfile::CmpV1),
                Err(TyDecodeError::UnknownConstant(_))
            ));
        }
    }

    #[test]
    fn legacy_raw_date_atom_and_nominal_date_cannot_close_native_cmp() {
        // 1. Public Rust TyCtx carrying the raw `Ty::Con("Date")` atom.
        let raw = TyCtx::new()
            .extend("a", Ty::Con("Date"))
            .extend("b", Ty::Con("Date"));
        for profile in [TypingProfile::Legacy, TypingProfile::CmpV1] {
            let cr = last_ok(run("let r = a <= b", profile, raw.clone()));
            assert_eq!(cmp_closed(&cr), vec![false], "raw atom, {profile:?}");
            assert_eq!(cr.outcome, Outcome::Audited);
        }

        // 2. A source `config Date`: nominal in every profile, so the native
        //    fallback is never consulted and nothing closes.
        let nominal = "config Date = { day: Int }\n\
                       let a = Date { day: 1 }\n\
                       let b = Date { day: 2 }\n\
                       let r = a <= b";
        for profile in [TypingProfile::Legacy, TypingProfile::CmpV1] {
            let results = run(nominal, profile, TyCtx::new());
            let cr = results.last().unwrap().as_ref().expect("checks");
            assert_eq!(cmp_closed(cr), vec![false], "nominal config, {profile:?}");
            assert_ne!(
                cr.ty.as_ref().map(|_| ()),
                None,
                "the program still type checks"
            );
        }
        // A function parameter typed with the nominal config stays nominal.
        let nominal_fn = "config Date = { day: Int }\n\
                          fn before(x: Date, y: Date) = x < y\n\
                          let r = before(Date { day: 1 }, Date { day: 2 })";
        let cr = last_ok(run(nominal_fn, TypingProfile::CmpV1, TyCtx::new()));
        assert_eq!(cmp_closed(&cr), vec![false]);

        // 3. A type parameter named `Date` shadows the native sort: the use
        //    site binds it to Int, and the comparison closes *as Int*.
        let param = "config Box<Date> = Box(Date)\n\
                     let boxed = Box(5)\n\
                     let r = match boxed { Box(d) => d <= 3 }";
        let results = run(param, TypingProfile::CmpV1, TyCtx::new());
        let cr = results.last().unwrap().as_ref().expect("checks");
        assert_eq!(cmp_closed(cr), vec![true]);
        let rendered = format!("{:?}", results[0].as_ref().unwrap().ty);
        assert!(
            !rendered.contains("NativeDate") && rendered.contains("Int"),
            "the type parameter Date must bind to Int, got {rendered}"
        );

        // 4. A real native input closes in the new profile only.
        let ctx = native_input::materialize("brix.typing.cmp@1").expect("native context");
        let legacy = last_ok(run(
            "let r = start <= due",
            TypingProfile::Legacy,
            ctx.clone(),
        ));
        let native = last_ok(run("let r = start <= due", TypingProfile::CmpV1, ctx));
        assert_eq!(cmp_closed(&legacy), vec![false]);
        assert_eq!(cmp_closed(&native), vec![true]);

        // 5. Native Date resolves only in the new profile: the same type name
        //    is an unknown type under the legacy resolver, in a parameter
        //    annotation and in a `let` annotation alike.
        let ctx = native_input::materialize("brix.typing.cmp@1").expect("native context");
        let decl = "fn before(x: Date, y: Date) = x <= y\nlet r = before(start, due)";
        let legacy = run(decl, TypingProfile::Legacy, ctx.clone());
        assert!(
            legacy.iter().any(|r| r.is_err()),
            "an unbound type name Date must stay an error in the legacy profile"
        );
        let cr = last_ok(run(decl, TypingProfile::CmpV1, ctx.clone()));
        assert_eq!(cmp_closed(&cr), vec![true]);
        let annotated = "let d: Date = start";
        assert!(run(annotated, TypingProfile::Legacy, ctx.clone())[0].is_err());
        let cr = last_ok(run(annotated, TypingProfile::CmpV1, ctx));
        assert_eq!(cr.ty, Some(Ty::NativeDate));
    }

    /// The typing-control half of lane D's execution test of the same stem:
    /// a user function named `date` is a callable, not the native literal, and
    /// a nominal `Date` is a distinct type, in both profiles.
    #[test]
    fn declared_date_function_keeps_call_and_program_identity_typing_control() {
        let src = "fn date(s: Str): Int = 7\nlet r = date(\"2024-02-29\")";
        let legacy = last_ok(run(src, TypingProfile::Legacy, TyCtx::new()));
        let native = last_ok(run(src, TypingProfile::CmpV1, TyCtx::new()));
        assert_eq!(legacy.ty, Some(Ty::Con("Int")));
        assert_eq!(native.ty, Some(Ty::Con("Int")), "call keeps its value type");
        assert_eq!(
            legacy.tree_derivation.id(),
            native.tree_derivation.id(),
            "the historic call keeps its derivation bytes in both profiles"
        );
        assert_eq!(legacy.proposition, native.proposition);
        assert_eq!(cmp_closed(&native), Vec::<bool>::new());

        // Nominal-Date control: the nominal type and the call coexist, and the
        // nominal type never becomes the native one.
        let nominal = "config Date = Epoch | Later(Int)\n\
                       fn date(s: Str): Int = 7\n\
                       let r = date(\"x\")\n\
                       let moment = Later(r)";
        for profile in [TypingProfile::Legacy, TypingProfile::CmpV1] {
            let results = run(nominal, profile, TyCtx::new());
            for res in &results {
                res.as_ref().expect("checks");
            }
            let moment = results.last().unwrap().as_ref().unwrap();
            assert!(
                !format!("{:?}", moment.ty).contains("NativeDate"),
                "{profile:?}"
            );
        }
    }
}
