//! Catalogue and pattern admission (F1 `check_pattern`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::super::transition_contract::{
    Atom, Attr, Const, InputError, Limit, Meter, Pattern, ReplayProfile, Run, Sort, Stop, Term,
    Test, D,
};
use super::super::transition_preview::{AttrType, Schema};

/// Names starting with this prefix are reserved for anonymous slots and can
/// never be user variables, row labels or fresh slots.
pub const RESERVED_PREFIX: &str = "~";

/// The current schema's relations and equations.
#[derive(Clone, Debug)]
pub struct Catalogue {
    schema: Arc<Schema>,
    digest: D,
}

pub(crate) fn attr_sort(t: AttrType) -> Sort {
    Sort::Attr {
        ty: match t {
            AttrType::Str => Attr::Str,
            AttrType::Int => Attr::Int,
            AttrType::Bool => Attr::Bool,
            AttrType::Date => Attr::Date,
        },
    }
}

impl Catalogue {
    /// Admit a schema (fully validated: closed arrows, acyclic relations,
    /// well-typed path equations, gates).
    pub fn new(schema: Schema) -> Result<Catalogue, InputError> {
        schema
            .validate()
            .map_err(|e| InputError::new("$.schema", e.to_string()))?;
        let digest = schema
            .digest()
            .map_err(|e| InputError::new("$.schema", e.to_string()))?;
        Ok(Catalogue {
            schema: Arc::new(schema),
            digest,
        })
    }

    /// A managed F2 catalogue is scoped to the complete admitted schema
    /// document, including its policy and replay profile.
    pub(in crate::world) fn with_schema_identity(mut self, identity: D) -> Self {
        self.digest = identity;
        self
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub fn digest(&self) -> D {
        self.digest
    }

    pub fn has_relation(&self, relation: &str) -> bool {
        self.schema.relations.contains_key(relation)
    }

    pub fn key_sort(&self, relation: &str) -> Sort {
        Sort::Key {
            relation: relation.to_string(),
        }
    }

    /// Value fields (attributes and arrows) of a relation with their sorts.
    pub fn value_fields(&self, relation: &str) -> Option<BTreeMap<String, Sort>> {
        let r = self.schema.relations.get(relation)?;
        let mut out = BTreeMap::new();
        for (f, t) in &r.attributes {
            out.insert(f.clone(), attr_sort(*t));
        }
        for (f, target) in &r.arrows {
            out.insert(f.clone(), self.key_sort(target));
        }
        Some(out)
    }

    pub fn is_arrow(&self, relation: &str, field: &str) -> bool {
        self.schema
            .relations
            .get(relation)
            .is_some_and(|r| r.arrows.contains_key(field))
    }

    pub(crate) fn sort_exists(&self, sort: &Sort) -> bool {
        match sort {
            Sort::Key { relation } => self.has_relation(relation),
            Sort::Attr { .. } => true,
        }
    }
}

pub(crate) fn stop(limit: Limit, found: Vec<super::super::transition_contract::Match>) -> Stop {
    stop_with(limit, found, Vec::new())
}

pub(crate) fn stop_with(
    limit: Limit,
    found: Vec<super::super::transition_contract::Match>,
    unsearched: Vec<super::super::transition_contract::Cursor>,
) -> Stop {
    let mut found = found;
    found.sort();
    Stop {
        limit,
        checkpoint: None,
        outstanding: Vec::new(),
        contradicted: Vec::new(),
        found,
        unsearched,
    }
}

/// A stopped mapping operation names the mapping (the morphism's reference, as
/// the cursor constraint), the source it ran on (its pinned revision) and the
/// remaining phase (`label`: the operation, whole because partial results are
/// discarded), so a resumed run knows exactly what was not examined (C-8 172).
pub(crate) fn mapping_stop(
    limit: Limit,
    f: &super::morphism::CheckedMorphism,
    source: &super::match_search::VerifiedInstance,
    operation: &str,
) -> Stop {
    use super::super::transition_contract::{Cursor, Phase, Point, WorkScope};
    stop_with(
        limit,
        Vec::new(),
        vec![Cursor {
            phase: Phase::Mapping,
            scope: WorkScope::Subtree {
                at: Point::Published(source.pin()),
                constraint: f.reference().digest,
                prefix: Default::default(),
                label: format!("mapping:{operation}:whole"),
                first_key: None,
            },
        }],
    )
}

/// Work units to visit every part of a pattern body once: the pattern, each
/// variable, each test, and each row with each of its field terms. Standalone
/// admission and template admission both charge this.
pub(crate) fn pattern_size(p: &Pattern) -> usize {
    1 + p.vars.len() + p.tests.len() + p.rows.values().map(|a| 1 + a.fields.len()).sum::<usize>()
}

/// Output of `check_pattern`: a normalized, well-sorted pattern bound to one
/// catalogue.
#[derive(Clone, Debug)]
pub struct CheckedPattern {
    catalogue: D,
    pattern: Pattern,
    digest: D,
}

impl CheckedPattern {
    pub fn pattern(&self) -> &Pattern {
        &self.pattern
    }
    /// Digest of the catalogue this pattern was checked against.
    pub fn catalogue_id(&self) -> D {
        self.catalogue
    }
    /// `Doc` digest of the normalized pattern.
    pub fn digest(&self) -> D {
        self.digest
    }
}

fn scalar(path: &str, c: &Const) -> Result<(), InputError> {
    Const::new(c.sort.clone(), c.text.clone())
        .map(|_| ())
        .map_err(|e| InputError::new(path, format!("invalid constant: {e}")))
}

fn const_in_catalogue(cat: &Catalogue, path: &str, c: &Const) -> Result<(), InputError> {
    scalar(path, c)?;
    if !cat.sort_exists(&c.sort) {
        return Err(InputError::new(
            path,
            "constant sort names an unknown relation",
        ));
    }
    Ok(())
}

fn term_sort(
    cat: &Catalogue,
    vars: &BTreeMap<String, Sort>,
    path: &str,
    t: &Term,
) -> Result<Sort, InputError> {
    match t {
        Term::Var(v) => vars
            .get(v)
            .cloned()
            .ok_or_else(|| InputError::new(path, format!("undeclared variable `{v}`"))),
        Term::Const(c) => {
            const_in_catalogue(cat, path, c)?;
            Ok(c.sort.clone())
        }
    }
}

fn note_var(bound: &mut BTreeSet<String>, t: &Term) {
    if let Term::Var(v) = t {
        bound.insert(v.clone());
    }
}

fn reserved(path: &str, name: &str, what: &str) -> Result<(), InputError> {
    if name.is_empty() {
        return Err(InputError::new(path, format!("empty {what} name")));
    }
    if name.starts_with(RESERVED_PREFIX) {
        return Err(InputError::new(
            path,
            format!("{what} name uses the reserved prefix `{RESERVED_PREFIX}`"),
        ));
    }
    Ok(())
}

/// Profile counts (`ReplayProfile::BETA1`) for a pattern.
pub(crate) fn pattern_profile(p: &Pattern, path: &str) -> Result<(), InputError> {
    let prof = ReplayProfile::BETA1;
    if p.rows.len() > prof.pattern_rows as usize {
        return Err(InputError::new(
            format!("{path}.rows"),
            "pattern row limit exceeded",
        ));
    }
    if p.vars.len() > prof.pattern_vars as usize {
        return Err(InputError::new(
            format!("{path}.vars"),
            "pattern variable limit exceeded",
        ));
    }
    if p.tests.len() > prof.tests as usize {
        return Err(InputError::new(
            format!("{path}.tests"),
            "pattern test limit exceeded",
        ));
    }
    Ok(())
}

fn check_atom(
    cat: &Catalogue,
    vars: &BTreeMap<String, Sort>,
    path: &str,
    atom: &Atom,
    bound: &mut BTreeSet<String>,
) -> Result<(), InputError> {
    let fields = cat.value_fields(&atom.relation).ok_or_else(|| {
        InputError::new(
            format!("{path}.relation"),
            format!("unknown relation `{}`", atom.relation),
        )
    })?;
    let ks = term_sort(cat, vars, &format!("{path}.key"), &atom.key)?;
    if ks != cat.key_sort(&atom.relation) {
        return Err(InputError::new(
            format!("{path}.key"),
            "key term sort differs from the relation's key sort",
        ));
    }
    note_var(bound, &atom.key);
    for (f, t) in &atom.fields {
        let fp = format!("{path}.fields.{f}");
        let want = fields.get(f).ok_or_else(|| {
            InputError::new(
                &fp,
                format!("`{f}` is not a value field of `{}`", atom.relation),
            )
        })?;
        let got = term_sort(cat, vars, &fp, t)?;
        if &got != want {
            return Err(InputError::new(
                fp,
                "field term sort differs from the field's sort",
            ));
        }
        note_var(bound, t);
    }
    Ok(())
}

fn check_test(
    cat: &Catalogue,
    vars: &BTreeMap<String, Sort>,
    path: &str,
    t: &Test,
    bound: &BTreeSet<String>,
) -> Result<Test, InputError> {
    let need_bound = |p: &str, term: &Term| -> Result<(), InputError> {
        if let Term::Var(v) = term {
            if !bound.contains(v) {
                return Err(InputError::new(
                    p,
                    format!("variable `{v}` is not range-bound by any row"),
                ));
            }
        }
        Ok(())
    };
    match t {
        Test::Eq { a, b } | Test::Ne { a, b } | Test::Lt { a, b } | Test::Le { a, b } => {
            let sa = term_sort(cat, vars, &format!("{path}.a"), a)?;
            let sb = term_sort(cat, vars, &format!("{path}.b"), b)?;
            need_bound(&format!("{path}.a"), a)?;
            need_bound(&format!("{path}.b"), b)?;
            if sa != sb {
                return Err(InputError::new(path, "test operands have different sorts"));
            }
            // Eq and Ne are symmetric: normalize so the same semantic test
            // has one representation.
            Ok(match t {
                Test::Eq { .. } => {
                    let (a, b) = if a <= b { (a, b) } else { (b, a) };
                    Test::Eq {
                        a: a.clone(),
                        b: b.clone(),
                    }
                }
                Test::Ne { .. } => {
                    let (a, b) = if a <= b { (a, b) } else { (b, a) };
                    Test::Ne {
                        a: a.clone(),
                        b: b.clone(),
                    }
                }
                _ => t.clone(),
            })
        }
        Test::In { a, choices } => {
            let sa = term_sort(cat, vars, &format!("{path}.a"), a)?;
            need_bound(&format!("{path}.a"), a)?;
            for (i, c) in choices.iter().enumerate() {
                let cp = format!("{path}.choices[{i}]");
                const_in_catalogue(cat, &cp, c)?;
                if c.sort != sa {
                    return Err(InputError::new(cp, "choice sort differs from the operand"));
                }
            }
            Ok(t.clone())
        }
    }
}

/// Validate and normalize a pattern body. `path` roots the error paths.
pub(crate) fn normalize_pattern(
    cat: &Catalogue,
    p: &Pattern,
    path: &str,
) -> Result<Pattern, InputError> {
    pattern_profile(p, path)?;
    for (name, sort) in &p.vars {
        let vp = format!("{path}.vars.{name}");
        reserved(&vp, name, "variable")?;
        if !cat.sort_exists(sort) {
            return Err(InputError::new(vp, "sort names an unknown relation"));
        }
    }
    let mut bound = BTreeSet::new();
    for (label, atom) in &p.rows {
        let rp = format!("{path}.rows.{label}");
        reserved(&rp, label, "row label")?;
        check_atom(cat, &p.vars, &rp, atom, &mut bound)?;
    }
    for name in p.vars.keys() {
        if !bound.contains(name) {
            return Err(InputError::new(
                format!("{path}.vars.{name}"),
                "variable is not range-bound by any row",
            ));
        }
    }
    let mut tests = BTreeSet::new();
    for (i, t) in p.tests.iter().enumerate() {
        tests.insert(check_test(
            cat,
            &p.vars,
            &format!("{path}.tests[{i}]"),
            t,
            &bound,
        )?);
    }
    Ok(Pattern {
        vars: p.vars.clone(),
        rows: p.rows.clone(),
        tests,
    })
}

/// F1 `check_pattern`. Profile and grammar violations are field-specific
/// [`InputError`]s; an exhausted meter is `Unfinished` (charged before work).
pub fn check_pattern(
    s: &Catalogue,
    p: Pattern,
    m: &mut Meter,
) -> Result<Run<CheckedPattern>, InputError> {
    pattern_profile(&p, "$")?;
    if let Err(limit) = m.charge(Limit::Work, pattern_size(&p) as u64) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    let pattern = normalize_pattern(s, &p, "$")?;
    // The identity encoding is built (and so charged) before hashing.
    let bytes = super::super::transition_contract::encode_doc(&pattern)?;
    if let Err(limit) = m.charge(Limit::Bytes, bytes.len() as u64) {
        return Ok(Run::Unfinished(stop(limit, Vec::new())));
    }
    let digest = super::super::transition_contract::doc_digest_of_bytes(
        <Pattern as super::super::transition_contract::WireDoc>::FORMAT,
        &bytes,
    );
    Ok(Run::Finished(CheckedPattern {
        catalogue: s.digest(),
        pattern,
        digest,
    }))
}
