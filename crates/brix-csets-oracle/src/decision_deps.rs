//! Independent, deliberately small model for decision read footprints.
//!
//! The I0 world profile presently records a conservative whole-base read set.
//! This model does not inspect a production world or call its extractor: the
//! fixture supplies its independently enumerated input relations and keys.

use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ReadMode {
    Positive,
    Negative,
    Aggregate,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadExtent {
    pub relation: String,
    pub mode: ReadMode,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadRow {
    pub relation: String,
    /// Full storage key bytes, represented as lowercase hexadecimal.
    pub key_hex: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadFootprint {
    pub scans: Vec<ReadExtent>,
    pub rows: Vec<ReadRow>,
}

/// Enumerate the expected footprint from fixture-owned relation/key data.
/// Empty relations still produce all scan extents, preserving negative and
/// aggregate reads whose answer depends on emptiness. The modes are a
/// conservative fixture declaration, not inferred from production output.
pub fn whole_base(relations: &BTreeMap<String, Vec<Vec<u8>>>, modes: &[ReadMode]) -> ReadFootprint {
    let mut expected = ReadFootprint::default();
    for (relation, keys) in relations {
        for mode in modes {
            expected.scans.push(ReadExtent {
                relation: relation.clone(),
                mode: *mode,
            });
        }
        for key in keys {
            let key_hex = key.iter().map(|b| format!("{b:02x}")).collect();
            expected.rows.push(ReadRow {
                relation: relation.clone(),
                key_hex,
            });
        }
    }
    expected.scans.sort();
    expected.rows.sort();
    expected
}
