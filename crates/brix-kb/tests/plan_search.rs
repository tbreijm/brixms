//! The planner's schedule search against a plain enumeration of every ordered
//! partition: the shortcuts it takes must never change the plan it finds.
use brix_kb::world::categorical::plot::{
    diff_steps, lower2, schedule, GroundTarget, Reach, Schedule, SimError, Simulator, StepGraph,
    Trial, EXHAUSTIVE_STEPS, MAX_LARGE_TRIALS, MAX_SEARCH_STEPS,
};
use brix_kb::world::transition_contract::{Limit, Meter, MeterLimits};
use brix_kb::world::transition_preview::proof_publication::v2::StepDto;
use brix_kb::world::transition_preview::{Relation, RowId, Rows, Schema};
use std::collections::BTreeMap;

fn meter(work: u64) -> Meter {
    Meter::new(MeterLimits {
        work,
        bytes: u64::MAX,
        firings: u64::MAX,
        unions: u64::MAX,
        rows: u64::MAX,
        nulls: u64::MAX,
        depth: u32::MAX,
        matches: u64::MAX,
        attempts: u64::MAX,
    })
}

/// `adds` rows to add and `deletes` rows to delete. The first `linked` added
/// rows each reference the row added before them, so structure orders them.
fn graph(adds: usize, deletes: usize, linked: usize) -> StepGraph {
    let relation = |arrows: &[(&str, &str)]| Relation {
        key_field: "id".into(),
        attributes: BTreeMap::new(),
        arrows: arrows
            .iter()
            .map(|(a, t)| ((*a).into(), (*t).into()))
            .collect(),
    };
    let schema = Schema {
        relations: BTreeMap::from([
            ("item".into(), relation(&[])),
            ("link".into(), relation(&[("to", "item")])),
        ]),
        equations: Vec::new(),
        gates: BTreeMap::new(),
    };
    let id = |relation: &str, key: String| RowId {
        relation: relation.into(),
        key,
    };
    let now: Rows = (0..deletes)
        .map(|i| (id("item", format!("old{i}")), BTreeMap::new()))
        .collect();
    let rows: Rows = (0..adds)
        .map(|i| {
            if i % 2 == 1 && i <= linked {
                let to = BTreeMap::from([("to".to_owned(), format!("new{}", i - 1))]);
                (id("link", format!("new{i}")), to)
            } else {
                (id("item", format!("new{i}")), BTreeMap::new())
            }
        })
        .collect();
    let target = GroundTarget {
        rows,
        producers: BTreeMap::new(),
    };
    diff_steps(&schema, &now, &target, &mut meter(u64::MAX))
        .unwrap()
        .unwrap()
}

/// A repeatable yes or no that is no in about `one_in` of cases.
fn chance(seed: u64, parts: &[u64], one_in: u64) -> bool {
    let mut h = seed ^ 0x9e37_79b9_7f4a_7c15;
    for part in parts {
        h = (h ^ part).wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
    }
    one_in != 0 && h.is_multiple_of(one_in)
}

/// Every kind of rule a policy can hold, drawn from a seed. Each entry of
/// `odds` is how rarely that kind refuses; zero never does.
#[derive(Clone, Copy)]
struct Rules {
    seed: u64,
    never: u64,
    parent: u64,
    prefix: u64,
    rows: u64,
    order: u64,
}

impl Rules {
    fn judge(&self, done: u64, unit: &[usize]) -> Verdict {
        let s = self.seed;
        let mut after = done;
        for (at, step) in unit.iter().enumerate() {
            let step = *step as u64;
            if chance(s, &[1, step], self.never) {
                return Err((format!("never {step}"), Some(Reach::Never(at))));
            }
            // Refused until some other step has been published.
            if chance(s, &[2, step], self.parent) && done & (1 << (step * 7 % 5)) == 0 {
                return Err((format!("parent {step}"), Some(Reach::Parent(at))));
            }
            after |= 1 << step;
            if chance(s, &[3, step, after], self.prefix) {
                return Err((format!("prefix {step}"), Some(Reach::Prefix(at))));
            }
        }
        if chance(s, &[4, done, after], self.rows) {
            return Err(("rows".into(), Some(Reach::FinalRows)));
        }
        let mut parts = vec![5, done];
        parts.extend(unit.iter().map(|i| *i as u64));
        if chance(s, &parts, self.order) {
            return Err(("order".into(), None));
        }
        Ok(after)
    }
}

type Verdict = Result<u64, (String, Option<Reach>)>;

struct Sim<'a> {
    judge: &'a dyn Fn(u64, &[usize]) -> Verdict,
    steps: Vec<Vec<StepDto>>,
    /// Withhold the reach, so nothing can be learned from a refusal.
    silent: bool,
    trials: &'a mut u64,
}

impl Simulator for Sim<'_> {
    type Node = u64;
    fn root(&mut self) -> u64 {
        0
    }
    fn trial(&mut self, done: &u64, unit: &[StepDto], _: bool) -> Result<Trial<u64>, SimError> {
        *self.trials += 1;
        let at = |s: &StepDto| self.steps.iter().position(|k| k[0] == *s).unwrap();
        let unit: Vec<usize> = unit.iter().map(at).collect();
        Ok(match (self.judge)(*done, &unit) {
            Ok(after) => Trial::Accept(Some(after)),
            Err((reason, reach)) => Trial::Reject {
                reason,
                reach: reach.filter(|_| !self.silent),
            },
        })
    }
}

fn run(
    g: &StepGraph,
    judge: &dyn Fn(u64, &[usize]) -> Verdict,
    silent: bool,
    work: u64,
) -> (Schedule, u64) {
    let mut trials = 0;
    let mut sim = Sim {
        judge,
        steps: g.steps.iter().map(lower2).collect(),
        silent,
        trials: &mut trials,
    };
    let found = schedule(g, &mut sim, &mut meter(work));
    (found, trials)
}

/// The definition: try every ordered partition, fewest units first, then by
/// step order, a shorter equal prefix first.
fn enumerate(g: &StepGraph, rules: Rules) -> Option<Vec<Vec<usize>>> {
    let n = g.steps.len();
    let at = |id| g.steps.iter().position(|s| s.id == id).unwrap();
    let mut before = vec![0u64; n];
    for e in g.edges.iter().filter(|e| e.kind.requires()) {
        before[at(e.to)] |= 1 << at(e.from);
    }
    struct All<'a> {
        n: usize,
        before: &'a [u64],
        rules: Rules,
    }
    impl All<'_> {
        fn units(&self, done: u64, left: usize, unit: &mut Vec<usize>) -> Option<Vec<Vec<usize>>> {
            let after = unit.iter().fold(done, |m, i| m | 1 << i);
            let full = (1 << self.n) - 1;
            if !unit.is_empty()
                && (left == 1) == (after == full)
                && self.rules.judge(done, unit).is_ok()
            {
                if left == 1 {
                    return Some(vec![unit.clone()]);
                }
                if let Some(mut rest) = self.units(after, left - 1, &mut Vec::new()) {
                    rest.insert(0, unit.clone());
                    return Some(rest);
                }
            }
            for i in 0..self.n {
                if after & (1 << i) != 0 || self.before[i] & !after != 0 {
                    continue;
                }
                unit.push(i);
                let found = self.units(done, left, unit);
                unit.pop();
                if found.is_some() {
                    return found;
                }
            }
            None
        }
    }
    let all = All {
        n,
        before: &before,
        rules,
    };
    (1..=n).find_map(|k| all.units(0, k, &mut Vec::new()))
}

#[test]
fn shortcuts_never_change_the_plan() {
    let (mut found, mut blocked, mut several, mut many) = (0, 0, 0, 0);
    let (mut told, mut withheld) = (0, 0);
    for seed in 0..1_500u64 {
        // One kind of rule at a time, then all of them together, then the two
        // that together need the most units.
        let odds = |kind: u64, one_in: u64| {
            let on = match seed % 8 {
                5 => true,
                6 | 7 => kind == 1 || kind == 3,
                only => only == kind,
            };
            if on {
                one_in
            } else {
                0
            }
        };
        let rules = Rules {
            seed,
            never: odds(0, 40),
            parent: odds(1, 2),
            prefix: odds(2, 3),
            rows: odds(3, 2),
            order: odds(4, 2),
        };
        let g = graph(2 + (seed % 2) as usize, 2, (seed % 4) as usize);
        let expected = enumerate(&g, rules);
        for silent in [false, true] {
            let (answer, trials) = run(&g, &|done, unit| rules.judge(done, unit), silent, u64::MAX);
            *(if silent { &mut withheld } else { &mut told }) += trials;
            match (&expected, answer) {
                (Some(units), Schedule::Found(got)) => assert_eq!(&got, units, "seed {seed}"),
                (None, Schedule::Exhausted { witnesses }) => {
                    assert!(!witnesses.is_empty(), "seed {seed}: a block must say why")
                }
                (want, got) => panic!("seed {seed}: expected {want:?}, got {got:?}"),
            }
        }
        match expected {
            Some(units) => {
                found += 1;
                several += u32::from(units.len() > 1);
                many += u32::from(units.len() > 2);
            }
            None => blocked += 1,
        }
    }
    // The comparison means little unless it covers every kind of answer.
    let counts = [found, blocked, several, many];
    assert!(counts.iter().all(|n| *n > 100), "{counts:?}");
    assert!(told < withheld, "{told} {withheld}");
}

/// A motif with `uses` uses: every use is added again on the new motif and
/// deleted from the old one, and the motif and its directive may only go once
/// no use is left in the published parent.
fn motif(uses: usize) -> (StepGraph, impl Fn(u64, &[usize]) -> Verdict) {
    let g = graph(uses, uses + 2, 0);
    let n = g.steps.len();
    let old_uses = ((1u64 << uses) - 1) << uses;
    let judge = move |done: u64, unit: &[usize]| {
        for (at, step) in unit.iter().enumerate() {
            if *step >= n - 2 && done & old_uses != old_uses {
                return Err(("still used".to_owned(), Some(Reach::Parent(at))));
            }
        }
        Ok(unit.iter().fold(done, |m, i| m | 1 << i))
    };
    (g, judge)
}

#[test]
fn replacing_a_motif_takes_a_handful_of_trials() {
    for uses in [1, 2, 4, 8, 31] {
        let (g, judge) = motif(uses);
        let n = g.steps.len();
        let (answer, trials) = run(&g, &judge, false, u64::MAX);
        let units = vec![(0..n - 2).collect::<Vec<_>>(), vec![n - 2, n - 1]];
        assert_eq!(answer, Schedule::Found(units), "{uses} uses");
        assert_eq!(trials, 4 * uses as u64 + 1, "{uses} uses");
    }
}

#[test]
fn a_change_the_policy_never_permits_is_found_at_once() {
    let g = graph(32, 32, 0);
    let judge = |done: u64, unit: &[usize]| match unit.iter().position(|i| *i == 40) {
        Some(at) => Err(("denied".to_owned(), Some(Reach::Never(at)))),
        None => Ok(unit.iter().fold(done, |m, i| m | 1 << i)),
    };
    let (answer, trials) = run(&g, &judge, false, u64::MAX);
    let witnesses = vec!["denied".to_owned()];
    assert_eq!((answer, trials), (Schedule::Exhausted { witnesses }, 1));
}

/// A diff the search cannot settle is reported as unfinished, never as
/// impossible, and one it does not accept is named.
#[test]
fn a_large_search_that_gives_up_says_so() {
    // The last step is refused at every parent.
    let stuck = |last: usize| {
        move |done: u64, unit: &[usize]| match unit.iter().position(|i| *i == last) {
            Some(at) => Err(("stuck".to_owned(), Some(Reach::Parent(at)))),
            None => Ok(unit.iter().fold(done, |m, i| m | 1 << i)),
        }
    };
    let small = graph(5, EXHAUSTIVE_STEPS - 5, 0);
    let (answer, _) = run(&small, &stuck(EXHAUSTIVE_STEPS - 1), false, u64::MAX);
    let witnesses = vec!["stuck".to_owned()];
    assert_eq!(answer, Schedule::Exhausted { witnesses });

    let large = graph(12, 12, 0);
    let (answer, trials) = run(&large, &stuck(23), false, u64::MAX);
    assert_eq!(trials, MAX_LARGE_TRIALS);
    assert!(
        matches!(
            answer,
            Schedule::Interrupted {
                limit: Limit::Attempts,
                ..
            }
        ),
        "{answer:?}"
    );
    // The meter still bounds a search that only skips.
    let (answer, _) = run(&small, &stuck(EXHAUSTIVE_STEPS - 1), false, 500);
    assert!(
        matches!(
            answer,
            Schedule::Interrupted {
                limit: Limit::Work,
                ..
            }
        ),
        "{answer:?}"
    );

    let (answer, trials) = run(&graph(MAX_SEARCH_STEPS, 1, 0), &stuck(0), false, u64::MAX);
    assert_eq!(trials, 0);
    assert!(
        matches!(&answer, Schedule::Unsupported(why) if why.contains("allows 64")),
        "{answer:?}"
    );
}
