//! Isomorphism-invariant comparison and brute-force homomorphism enumeration
//! for small mapping instances.
//!
//! Physical keys of Σ and Π may legitimately differ between implementations;
//! only the instance up to renaming of entity keys is categorical content.
//! [`isomorphic`] decides it by bounded backtracking over key bijections;
//! [`canonical_iso_form`] gives a byte-comparable invariant (colour
//! refinement, then lexicographically least labelling over each colour
//! class). Both return `None` when the instance exceeds the search bound:
//! exhaustion is never a negative answer.

use std::collections::BTreeMap;

use crate::json::{canon, J};
use crate::morphism::{enc_instance, Instance, Schema};

/// A homomorphism: `(object, key)` -> key.
pub type Hom = BTreeMap<(String, String), String>;

const STEP_CAP: u64 = 2_000_000;

fn rows_list(i: &Instance) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for (o, m) in &i.rows {
        for k in m.keys() {
            v.push((o.clone(), k.clone()));
        }
    }
    v
}

struct Search<'a> {
    s: &'a Schema,
    a: &'a Instance,
    b: &'a Instance,
    order: Vec<(String, String)>,
    injective: bool,
    steps: u64,
    out: Vec<Hom>,
    limit: usize,
    overflow: bool,
}

impl Search<'_> {
    fn consistent(&self, cur: &Hom, o: &str, k: &str, img: &str) -> bool {
        let (Some(ra), Some(rb)) = (self.a.row(o, k), self.b.row(o, img)) else {
            return false;
        };
        if ra.attrs != rb.attrs {
            return false;
        }
        // Arrows from this row to already-assigned targets, and arrows from
        // already-assigned rows into this one.
        for (n, tk) in &ra.arrows {
            let t = &self.s.arrows[&(o.to_owned(), n.clone())];
            let want = rb.arrows.get(n);
            if tk == k && t == o {
                if want != Some(&img.to_owned()) {
                    return false;
                }
            } else if let Some(g) = cur.get(&(t.clone(), tk.clone())) {
                if want != Some(g) {
                    return false;
                }
            }
        }
        for ((so, n), t) in &self.s.arrows {
            if t != o {
                continue;
            }
            for (sk, row) in self.a.rows.get(so).into_iter().flatten() {
                if row.arrows.get(n).map(String::as_str) == Some(k) {
                    if let Some(g) = cur.get(&(so.clone(), sk.clone())) {
                        let got = self.b.row(so, g).and_then(|r| r.arrows.get(n));
                        if got != Some(&img.to_owned()) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    fn go(&mut self, ix: usize, cur: &mut Hom) {
        if self.overflow || self.out.len() >= self.limit {
            self.overflow |= self.out.len() >= self.limit && ix == 0;
            return;
        }
        if ix == self.order.len() {
            self.out.push(cur.clone());
            return;
        }
        let (o, k) = self.order[ix].clone();
        let cands: Vec<String> = self.b.keys(&o);
        for img in cands {
            self.steps += 1;
            if self.steps > STEP_CAP {
                self.overflow = true;
                return;
            }
            if self.injective && cur.iter().any(|((o2, _), v)| *o2 == o && *v == img) {
                continue;
            }
            if self.consistent(cur, &o, &k, &img) {
                cur.insert((o.clone(), k.clone()), img);
                self.go(ix + 1, cur);
                cur.remove(&(o.clone(), k.clone()));
                if self.overflow {
                    return;
                }
            }
        }
    }
}

/// All homomorphisms `a -> b` over `s` (brute force). `None` if more than
/// `limit` exist or the step cap is hit.
pub fn homs(s: &Schema, a: &Instance, b: &Instance, limit: usize) -> Option<Vec<Hom>> {
    let mut sr = Search {
        s,
        a,
        b,
        order: rows_list(a),
        injective: false,
        steps: 0,
        out: Vec::new(),
        limit: limit + 1,
        overflow: false,
    };
    sr.go(0, &mut Hom::new());
    if sr.overflow || sr.out.len() > limit {
        None
    } else {
        Some(sr.out)
    }
}

/// Is there a bijective homomorphism `a -> b`? `None`: search bound hit.
pub fn isomorphic(s: &Schema, a: &Instance, b: &Instance) -> Option<bool> {
    for o in &s.objects {
        if a.keys(o).len() != b.keys(o).len() {
            return Some(false);
        }
    }
    let mut sr = Search {
        s,
        a,
        b,
        order: rows_list(a),
        injective: true,
        steps: 0,
        out: Vec::new(),
        limit: 1,
        overflow: false,
    };
    sr.go(0, &mut Hom::new());
    if !sr.out.is_empty() {
        Some(true)
    } else if sr.overflow {
        None
    } else {
        Some(false)
    }
}

/// Byte-comparable isomorphism invariant. Two instances are isomorphic iff
/// their forms are equal (when both are `Some`).
pub fn canonical_iso_form(s: &Schema, i: &Instance) -> Option<Vec<u8>> {
    // Colour refinement with content-derived (hence iso-invariant) colours.
    let rows = rows_list(i);
    let dig = |t: &str| crate::morphism::doc_hex("oracle.iso-colour", &J::s(t));
    let mut color: BTreeMap<(String, String), String> = rows
        .iter()
        .map(|(o, k)| {
            let r = i.row(o, k).cloned().unwrap_or_default();
            ((o.clone(), k.clone()), dig(&format!("{o}|{:?}", r.attrs)))
        })
        .collect();
    for _ in 0..rows.len() {
        let mut next = BTreeMap::new();
        for (o, k) in &rows {
            let r = i.row(o, k).cloned().unwrap_or_default();
            let mut sig = color[&(o.clone(), k.clone())].clone();
            for (n, tk) in &r.arrows {
                let t = &s.arrows[&(o.clone(), n.clone())];
                sig.push_str(&format!(";{n}>{}", color[&(t.clone(), tk.clone())]));
            }
            next.insert((o.clone(), k.clone()), dig(&sig));
        }
        color = next;
    }
    let mut classes: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (o, k) in &rows {
        classes
            .entry((o.clone(), color[&(o.clone(), k.clone())].clone()))
            .or_default()
            .push(k.clone());
    }
    let mut perms: u64 = 1;
    for c in classes.values() {
        for n in 1..=c.len() as u64 {
            perms = perms.saturating_mul(n);
        }
    }
    if perms > 40_000 {
        return None;
    }
    let groups: Vec<(String, Vec<String>)> =
        classes.into_iter().map(|((o, _), v)| (o, v)).collect();
    let mut best: Option<Vec<u8>> = None;
    permute(&groups, 0, &mut Vec::new(), &mut |order: &[(
        String,
        String,
    )]| {
        let mut counter: BTreeMap<&str, usize> = BTreeMap::new();
        let mut label: BTreeMap<(String, String), String> = BTreeMap::new();
        for (o, k) in order {
            let n = counter.entry(o.as_str()).or_insert(0);
            label.insert((o.clone(), k.clone()), format!("e{n}"));
            *n += 1;
        }
        let ser = relabel(s, i, &label);
        if best.as_ref().map(|b| ser < *b).unwrap_or(true) {
            best = Some(ser);
        }
    });
    best
}

type OrderFn<'a> = dyn FnMut(&[(String, String)]) + 'a;

fn permute(
    groups: &[(String, Vec<String>)],
    gi: usize,
    acc: &mut Vec<(String, String)>,
    f: &mut OrderFn<'_>,
) {
    if gi == groups.len() {
        f(acc);
        return;
    }
    let (o, g) = &groups[gi];
    let mut idx: Vec<usize> = (0..g.len()).collect();
    heap(g.len(), &mut idx, &mut |p: &[usize]| {
        let base = acc.len();
        for &n in p {
            acc.push((o.clone(), g[n].clone()));
        }
        permute(groups, gi + 1, acc, f);
        acc.truncate(base);
    });
}

fn heap(k: usize, a: &mut Vec<usize>, f: &mut dyn FnMut(&[usize])) {
    if k <= 1 {
        f(a);
        return;
    }
    for n in 0..k {
        heap(k - 1, a, f);
        if k.is_multiple_of(2) {
            a.swap(n, k - 1);
        } else {
            a.swap(0, k - 1);
        }
    }
}

fn relabel(s: &Schema, i: &Instance, label: &BTreeMap<(String, String), String>) -> Vec<u8> {
    let mut out = Instance::default();
    for (o, m) in &i.rows {
        for (k, r) in m {
            let nk = label[&(o.clone(), k.clone())].clone();
            let mut row = r.clone();
            for (n, tk) in row.arrows.iter_mut() {
                let t = &s.arrows[&(o.clone(), n.clone())];
                *tk = label[&(t.clone(), tk.clone())].clone();
            }
            out.rows.entry(o.clone()).or_default().insert(nk, row);
        }
    }
    canon(&enc_instance(&out))
}
