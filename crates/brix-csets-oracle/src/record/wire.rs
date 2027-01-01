//! Publication byte order of a retained migration intent. Request digests
//! cover compact JSON in declaration order, unlike document digests, which
//! sort object keys. Each table below states one declared field order. An
//! unlisted field has no encoding, so it can never be silently dropped.
use crate::json::{canon, write_str, J};

type Enc = fn(&J) -> Option<Vec<u8>>;

fn plain(j: &J) -> Option<Vec<u8>> {
    Some(canon(j))
}

/// Encode the listed fields in order. `!` marks a field that may be absent.
fn object(j: &J, fields: &[(&str, Enc)]) -> Option<Vec<u8>> {
    let J::Obj(present) = j else { return None };
    let known = |k: &str| fields.iter().any(|(f, _)| f.trim_start_matches('!') == k);
    if present.iter().any(|(k, _)| !known(k)) {
        return None;
    }
    let mut out = vec![b'{'];
    for (name, enc) in fields {
        let value = match (j.get(name.trim_start_matches('!')), name.starts_with('!')) {
            (Some(value), _) => value,
            (None, true) => continue,
            (None, false) => return None,
        };
        if out.len() > 1 {
            out.push(b',');
        }
        write_str(&mut out, name.trim_start_matches('!'));
        out.push(b':');
        out.extend(enc(value)?);
    }
    out.push(b'}');
    Some(out)
}

fn list(j: &J, enc: Enc) -> Option<Vec<u8>> {
    let J::Arr(items) = j else { return None };
    let mut out = vec![b'['];
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            out.push(b',');
        }
        out.extend(enc(item)?);
    }
    out.push(b']');
    Some(out)
}

/// A string-keyed map is sorted by key; its values keep their own order.
fn map(j: &J, enc: Enc) -> Option<Vec<u8>> {
    let J::Obj(fields) = j else { return None };
    let mut entries: Vec<_> = fields.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = vec![b'{'];
    for (index, (name, value)) in entries.into_iter().enumerate() {
        if index != 0 {
            out.push(b',');
        }
        write_str(&mut out, name);
        out.push(b':');
        out.extend(enc(value)?);
    }
    out.push(b'}');
    Some(out)
}

fn pin(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("manifest_digest", plain),
            ("revision_seq", plain),
            ("revision_digest", plain),
        ],
    )
}

fn reference(j: &J) -> Option<Vec<u8>> {
    object(j, &[("format", plain), ("digest", plain)])
}

fn references(j: &J) -> Option<Vec<u8>> {
    list(j, reference)
}

fn null(j: &J) -> Option<Vec<u8>> {
    object(j, &[("sort", plain), ("birth", plain)])
}

fn bind(j: &J) -> Option<Vec<u8>> {
    // A constant's declared order, sort then text, is already the sorted one.
    object(j, &[("null", null), ("value", plain)])
}

fn binds(j: &J) -> Option<Vec<u8>> {
    list(j, bind)
}

fn row_id(j: &J) -> Option<Vec<u8>> {
    object(j, &[("relation", plain), ("key", plain)])
}

fn tagged(j: &J) -> Option<Vec<u8>> {
    // The variant tag precedes its payload.
    object(
        j,
        &[
            ("kind", plain),
            ("!prefix", plain),
            ("!field", plain),
            ("!value", plain),
        ],
    )
}

fn head_values(j: &J) -> Option<Vec<u8>> {
    map(j, tagged)
}

fn atom(j: &J) -> Option<Vec<u8>> {
    // Terms are `kind` then `name` or `value`, already in sorted order.
    object(j, &[("relation", plain), ("key", plain), ("fields", plain)])
}

fn atoms(j: &J) -> Option<Vec<u8>> {
    list(j, atom)
}

fn spec(j: &J) -> Option<Vec<u8>> {
    fn rewires(j: &J) -> Option<Vec<u8>> {
        list(j, |j| object(j, &[("victim", row_id), ("into", row_id)]))
    }
    fn revise(j: &J) -> Option<Vec<u8>> {
        list(j, |j| object(j, &[("row", row_id), ("set", plain)]))
    }
    fn retire(j: &J) -> Option<Vec<u8>> {
        list(j, |j| {
            object(
                j,
                &[("relation", plain), ("arrow", plain), ("victim", row_id)],
            )
        })
    }
    fn st(j: &J) -> Option<Vec<u8>> {
        list(j, |j| {
            object(
                j,
                &[
                    ("name", plain),
                    ("source_relation", plain),
                    ("head_relation", plain),
                    ("slot", plain),
                    ("key", tagged),
                    ("fields", head_values),
                ],
            )
        })
    }
    fn tgds(j: &J) -> Option<Vec<u8>> {
        list(j, |j| {
            object(
                j,
                &[
                    ("name", plain),
                    ("body", atoms),
                    ("head", atoms),
                    ("exists", plain),
                ],
            )
        })
    }
    fn egds(j: &J) -> Option<Vec<u8>> {
        list(j, |j| {
            object(
                j,
                &[("name", plain), ("body", atoms), ("a", plain), ("b", plain)],
            )
        })
    }
    fn denials(j: &J) -> Option<Vec<u8>> {
        list(j, |j| object(j, &[("name", plain), ("body", atoms)]))
    }
    object(
        j,
        &[
            ("!refutation_profile", plain),
            ("!egd_order", plain),
            ("!target_births", plain),
            ("rewires", rewires),
            ("!revise", revise),
            ("!retire", retire),
            ("!st", st),
            ("!target_tgds", tgds),
            ("!egds", egds),
            ("!denials", denials),
        ],
    )
}

fn goal(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("origin", pin),
            ("dest_origin", pin),
            ("enrolled", |j| list(j, pin)),
            ("!spec_ref", reference),
            ("spec", spec),
        ],
    )
}

fn adoption_doc(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("goal", reference),
            ("base", pin),
            ("prior_bindings", binds),
            ("prior_adoptions", references),
            ("log", reference),
            ("birth", plain),
            ("requested_value", plain),
        ],
    )
}

/// `UnitRequest.intent`.
pub(super) fn retained(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("goal", goal),
            ("!adoption_docs", |j| list(j, adoption_doc)),
        ],
    )
}

/// `FinalGoal.intent`.
pub(super) fn bound(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("goal", reference),
            ("bindings", binds),
            ("adoptions", references),
        ],
    )
}

/// `Purpose::Continue`.
pub(super) fn continuation(j: &J) -> Option<Vec<u8>> {
    object(
        j,
        &[
            ("kind", plain),
            ("goal", reference),
            ("bindings", binds),
            ("adoptions", references),
        ],
    )
}
