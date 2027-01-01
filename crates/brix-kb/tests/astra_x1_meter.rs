#![allow(clippy::needless_borrow)] // the autoref probe needs the extra borrow
use brix_kb::world::transition_contract::{Limit, Meter, MeterLimits};
use std::marker::PhantomData;

#[test]
fn one_run_has_one_move_only_meter() {
    // Stable method resolution lets the same runtime test compile before and
    // after removing Clone. Check the probe itself on two known types first.
    struct Probe<T>(PhantomData<T>);
    trait CloneProbe {
        fn implements_clone(self) -> bool;
    }
    impl<T: Clone> CloneProbe for &&Probe<T> {
        fn implements_clone(self) -> bool {
            true
        }
    }
    impl<T> CloneProbe for &Probe<T> {
        fn implements_clone(self) -> bool {
            false
        }
    }
    struct MoveOnly;
    assert!((&&Probe::<String>(PhantomData)).implements_clone());
    assert!(!(&&Probe::<MoveOnly>(PhantomData)).implements_clone());
    assert!(
        !(&&Probe::<Meter>(PhantomData)).implements_clone(),
        "Meter implements Clone; the remaining allowance can be copied"
    );
}

#[test]
fn failed_or_overflowing_charges_preserve_all_counters() {
    let cap = MeterLimits {
        work: u64::MAX,
        bytes: 1,
        depth: 1,
        ..MeterLimits::default()
    };
    let mut meter = Meter::new(cap);
    meter.charge(Limit::Work, u64::MAX).unwrap();
    meter.charge(Limit::Bytes, 1).unwrap();
    meter.enter().unwrap();
    let at_cap = *meter.used();
    assert_eq!(meter.charge(Limit::Work, 1), Err(Limit::Work));
    assert_eq!(meter.charge(Limit::Bytes, 1), Err(Limit::Bytes));
    assert_eq!(meter.enter(), Err(Limit::Depth));
    assert_eq!(meter.used(), &at_cap);
    meter.leave();
    meter.enter().unwrap();
    assert_eq!(meter.used().depth, 1);
}
