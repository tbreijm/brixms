//! What a stored node needs, read by type.
//!
//! GC also keeps every node whose digest it recognises in the bytes of another. That says
//! nothing about a node that is not there: its digest cannot be told from a program identity
//! or a user's own data. What has to be there follows from the type of the node.

use brix_canon::{CanonReader, Digest, Domain};
use soc_core::store::{decode_raw_node, RawNode, StorageError};

use super::super::network_state::{NetworkStateHeader, OperatorRoots};
use super::super::state_codec::{
    FrontierBucket, StateCodec, StateCodecError, SubRoot, SupportRef, STATE_CODEC_VERSION,
};

/// What a digest names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// Recognised by its digest only. Nothing it seems to lead to has to exist.
    Unknown,
    /// A trie whose values lead nowhere: rows, decisions, the members of a set.
    Rows,
    /// A secondary index. Each value is the root of the set of keys with that field.
    KeySets,
    /// One side of a join. Each value is a [`SubRoot`].
    Nested,
    /// A support index. Each value is a [`SupportRef`].
    Supports,
    /// The candidates of each entity, with their supports.
    Frontier,
    /// A network-state header.
    State,
}

impl Kind {
    pub(super) fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// The nodes that `bytes`, stored under `digest`, cannot do without.
pub(super) fn links(
    kind: Kind,
    digest: &Digest,
    bytes: &[u8],
) -> Result<Vec<(Digest, Kind)>, StorageError> {
    let damaged = || StorageError::CorruptedNode(*digest);
    let mut out = Vec::new();
    match kind {
        Kind::Unknown => {}
        Kind::State => {
            if Digest::of(Domain::State, bytes) != *digest {
                return Err(damaged());
            }
            state_links(bytes, &mut out);
        }
        _ => match decode_raw_node(bytes, digest).map_err(|_| damaged())? {
            RawNode::Children(children) => out.extend(children.into_iter().map(|d| (d, kind))),
            RawNode::Values(values) => {
                for value in values {
                    value_links(kind, value, &mut out).map_err(|_| damaged())?;
                }
            }
        },
    }
    let empty = SubRoot::empty().root;
    out.retain(|(d, _)| *d != empty);
    Ok(out)
}

fn value_links(
    kind: Kind,
    value: &[u8],
    out: &mut Vec<(Digest, Kind)>,
) -> Result<(), StateCodecError> {
    let mut r = CanonReader::new(value);
    match kind {
        Kind::KeySets => {
            if let Ok(root) = <[u8; 32]>::try_from(r.read_bytes()?) {
                out.push((Digest::from_bytes(root), Kind::Rows));
            }
        }
        Kind::Nested => out.push((SubRoot::state_read(&mut r)?.root, Kind::Rows)),
        // An inline support names no node. Its type depends on the operator.
        Kind::Supports => {
            if r.read_uint()? == 1 {
                out.push((SubRoot::state_read(&mut r)?.root, Kind::Rows));
            }
        }
        Kind::Frontier => {
            for candidate in FrontierBucket::state_read(&mut r)?.0.into_values() {
                if let SupportRef::Sub(set) = candidate.supports {
                    out.push((set.root, Kind::Rows));
                }
            }
        }
        Kind::Unknown | Kind::Rows | Kind::State => {}
    }
    Ok(())
}

/// A header of another version is never read again, because an open replays instead.
fn state_links(bytes: &[u8], out: &mut Vec<(Digest, Kind)>) {
    let Ok(header) = NetworkStateHeader::decode(bytes) else {
        return;
    };
    if header.validity.codec_version != STATE_CODEC_VERSION {
        return;
    }
    let mut add = |set: SubRoot, kind| out.push((set.root, kind));
    add(header.decision, Kind::Rows);
    add(header.frontier, Kind::Frontier);
    for set in header.derived.into_values() {
        add(set, Kind::Supports);
    }
    for roots in header.operators.into_values() {
        match roots {
            OperatorRoots::Join { left, right }
            | OperatorRoots::Anti { left, right }
            | OperatorRoots::ParentCount { left, right } => {
                add(left, Kind::Nested);
                add(right, Kind::Nested);
            }
            OperatorRoots::Distinct(supports) => add(supports, Kind::Supports),
            OperatorRoots::Group {
                supports,
                aggregates,
            } => {
                add(supports, Kind::Supports);
                add(aggregates, Kind::Rows);
            }
        }
    }
}
