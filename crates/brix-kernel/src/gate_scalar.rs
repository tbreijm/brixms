//! Ground scalar comparisons and their canonical kernel identities.

use core::cmp::Ordering;

use brix_canon::{CanonWriter, Date, ScalarError};
use brix_semantic::PropositionId;

use crate::{ObjectTerm, Prop};

/// Gate scalar sort. The discriminants are the F4 canonical ordinals.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScalarSort {
    Int = 0,
    Str = 1,
    Bool = 2,
    Date = 3,
}

/// Ground value supplied to a scalar proof leaf.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scalar {
    Int(i64),
    Str(String),
    Bool(bool),
    Date(Date),
}

impl Scalar {
    pub fn sort(&self) -> ScalarSort {
        match self {
            Scalar::Int(_) => ScalarSort::Int,
            Scalar::Str(_) => ScalarSort::Str,
            Scalar::Bool(_) => ScalarSort::Bool,
            Scalar::Date(_) => ScalarSort::Date,
        }
    }

    fn validate(&self) -> Result<(), ScalarError> {
        if matches!(self, Scalar::Str(value) if value.len() > 4096) {
            return Err(ScalarError::TooLong);
        }
        Ok(())
    }

    pub(crate) fn write_preimage(&self, w: &mut CanonWriter) {
        w.write_uint(self.sort() as u64);
        match self {
            Scalar::Int(value) => w.write_int(*value),
            Scalar::Str(value) => w.write_str(value),
            Scalar::Bool(value) => w.write_bool(*value),
            Scalar::Date(value) => value.write_canon(w),
        }
    }
}

/// Gate scalar operator. The discriminants are the F4 canonical ordinals.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScalarOp {
    Lt = 0,
    Le = 1,
    Gt = 2,
    Ge = 3,
    Eq = 4,
    Ne = 5,
}

impl ScalarOp {
    pub(crate) fn ordinal(self) -> u64 {
        self as u64
    }
}

pub fn scalar_id(scalar: &Scalar) -> Result<PropositionId, ScalarError> {
    scalar.validate()?;
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.kernel.scalar@1");
    scalar.write_preimage(&mut writer);
    Ok(PropositionId::from_canon(&writer.finish()))
}

pub fn cmp_pred(op: ScalarOp, sort: ScalarSort) -> PropositionId {
    let mut writer = CanonWriter::new();
    writer.write_tag("brix.kernel.scalar-cmp@1");
    writer.write_uint(op.ordinal());
    writer.write_uint(sort as u64);
    PropositionId::from_canon(&writer.finish())
}

/// Recompute the proposition of a true comparison from its typed operands.
pub(crate) fn prove_comparison(
    op: ScalarOp,
    lhs: &Scalar,
    rhs: &Scalar,
) -> Result<Option<Prop>, ScalarError> {
    let sort = lhs.sort();
    if rhs.sort() != sort
        || (sort == ScalarSort::Bool && !matches!(op, ScalarOp::Eq | ScalarOp::Ne))
    {
        return Err(ScalarError::InvalidSort);
    }
    lhs.validate()?;
    rhs.validate()?;
    let holds = match (op, lhs.cmp(rhs)) {
        (ScalarOp::Lt, Ordering::Less) | (ScalarOp::Gt, Ordering::Greater) => true,
        (ScalarOp::Le, ordering) => ordering != Ordering::Greater,
        (ScalarOp::Ge, ordering) => ordering != Ordering::Less,
        (ScalarOp::Eq, ordering) => ordering == Ordering::Equal,
        (ScalarOp::Ne, ordering) => ordering != Ordering::Equal,
        _ => false,
    };
    if !holds {
        return Ok(None);
    }
    Ok(Some(Prop::Applied(
        cmp_pred(op, sort),
        vec![
            ObjectTerm::Const(scalar_id(lhs)?),
            ObjectTerm::Const(scalar_id(rhs)?),
        ],
    )))
}
