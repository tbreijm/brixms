//! Native calendar [`Date`]: a pure, validated proleptic-Gregorian date.
//!
//! Beta 1 contract F5 / D-CMP-1. The value is `year 1..=9999`, `month 1..=12`,
//! `day` valid for that month and year (Gregorian leap rule, so `1900-02-29`
//! is rejected and `2000-02-29` is accepted). The only textual form is the
//! canonical ISO form `YYYY-MM-DD` (exactly ten ASCII bytes, zero padded).
//!
//! Ordering is chronological, and because the canonical text is fixed width
//! and zero padded, chronological order equals lexical order of the canonical
//! text. The canonical encoding of a `Date` *value* is exactly one
//! [`CanonWriter::write_str`] of that ten-byte text ([`Date::write_canon`]).

use core::fmt;
use core::str::FromStr;

use crate::CanonWriter;

/// Failure to construct or parse a scalar. Shared by `Date` and by the world
/// contract's `ScalarError` (F0), which mirrors this enum on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScalarError {
    /// Text is not a valid calendar date (bad shape, month, day or year).
    InvalidDate,
    /// Text does not belong to the requested sort.
    InvalidSort,
    /// Text is a recognisable value but not in canonical form.
    NonCanonical,
    /// Input exceeds the maximum length of the sort.
    TooLong,
}

impl fmt::Display for ScalarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ScalarError::InvalidDate => "invalid date",
            ScalarError::InvalidSort => "text does not belong to the sort",
            ScalarError::NonCanonical => "non-canonical scalar text",
            ScalarError::TooLong => "scalar text too long",
        })
    }
}

impl std::error::Error for ScalarError {}

/// A validated Gregorian date. Field order makes the derived `Ord`
/// chronological.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

/// Canonical text length: `YYYY-MM-DD`.
const ISO_LEN: usize = 10;

/// Gregorian leap-year rule.
pub fn is_leap_year(year: u16) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

/// Days in `month` (1..=12) of `year`; `0` for an invalid month.
pub fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

impl Date {
    /// Smallest representable date, `0001-01-01`.
    pub const MIN: Date = Date {
        year: 1,
        month: 1,
        day: 1,
    };
    /// Largest representable date, `9999-12-31`.
    pub const MAX: Date = Date {
        year: 9999,
        month: 12,
        day: 31,
    };

    /// Construct from components, validating the calendar.
    pub fn from_ymd(year: u16, month: u8, day: u8) -> Result<Self, ScalarError> {
        if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
            return Err(ScalarError::InvalidDate);
        }
        if day == 0 || day > days_in_month(year, month) {
            return Err(ScalarError::InvalidDate);
        }
        Ok(Date { year, month, day })
    }

    pub fn year(&self) -> u16 {
        self.year
    }

    pub fn month(&self) -> u8 {
        self.month
    }

    pub fn day(&self) -> u8 {
        self.day
    }

    /// Parse the canonical ISO form `YYYY-MM-DD` only.
    ///
    /// * more than ten bytes: [`ScalarError::TooLong`];
    /// * fewer than ten bytes made only of ASCII digits and `-` (for example
    ///   `2024-2-29`): [`ScalarError::NonCanonical`];
    /// * anything else that is not four digits, `-`, two digits, `-`, two
    ///   digits, or names a nonexistent date (`1900-02-29`, year `0000`):
    ///   [`ScalarError::InvalidDate`].
    pub fn parse_iso(s: &str) -> Result<Self, ScalarError> {
        let b = s.as_bytes();
        if b.len() > ISO_LEN {
            return Err(ScalarError::TooLong);
        }
        if b.len() < ISO_LEN {
            let shortened = !b.is_empty() && b.iter().all(|c| c.is_ascii_digit() || *c == b'-');
            return Err(if shortened {
                ScalarError::NonCanonical
            } else {
                ScalarError::InvalidDate
            });
        }
        let digit = |i: usize| -> Result<u16, ScalarError> {
            let c = b[i];
            if c.is_ascii_digit() {
                Ok(u16::from(c - b'0'))
            } else {
                Err(ScalarError::InvalidDate)
            }
        };
        if b[4] != b'-' || b[7] != b'-' {
            return Err(ScalarError::InvalidDate);
        }
        let year = digit(0)? * 1000 + digit(1)? * 100 + digit(2)? * 10 + digit(3)?;
        let month = digit(5)? * 10 + digit(6)?;
        let day = digit(8)? * 10 + digit(9)?;
        // month and day are at most 99, so the narrowing casts are lossless.
        Date::from_ymd(year, month as u8, day as u8)
    }

    /// Canonical ISO text `YYYY-MM-DD`.
    pub fn as_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Canonical encoding of a `Date` value: one `write_str` of the ISO text.
    pub fn write_canon(&self, w: &mut CanonWriter) {
        w.write_str(&self.as_iso());
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl FromStr for Date {
    type Err = ScalarError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Date::parse_iso(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Date {
        Date::parse_iso(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn leap_years() {
        for y in [4, 400, 1600, 2000, 2024, 2400, 9996] {
            assert!(is_leap_year(y), "{y}");
            assert!(Date::from_ymd(y, 2, 29).is_ok(), "{y}");
        }
        for y in [1, 100, 200, 300, 1900, 2023, 2100, 2200, 9999] {
            assert!(!is_leap_year(y), "{y}");
            assert_eq!(
                Date::from_ymd(y, 2, 29),
                Err(ScalarError::InvalidDate),
                "{y}"
            );
        }
        assert_eq!(Date::parse_iso("1900-02-29"), Err(ScalarError::InvalidDate));
        assert_eq!(ok("2000-02-29").as_iso(), "2000-02-29");
        assert_eq!(ok("2024-02-29").as_iso(), "2024-02-29");
    }

    #[test]
    fn month_lengths() {
        for (m, d) in [
            (1, 31),
            (3, 31),
            (4, 30),
            (6, 30),
            (9, 30),
            (11, 30),
            (12, 31),
        ] {
            assert!(Date::from_ymd(2023, m, d).is_ok());
            assert!(Date::from_ymd(2023, m, d + 1).is_err());
        }
        assert!(Date::from_ymd(2023, 2, 28).is_ok());
        assert!(Date::from_ymd(2023, 2, 29).is_err());
        assert!(Date::from_ymd(2023, 0, 1).is_err());
        assert!(Date::from_ymd(2023, 13, 1).is_err());
        assert!(Date::from_ymd(2023, 1, 0).is_err());
    }

    #[test]
    fn boundaries() {
        assert_eq!(ok("0001-01-01"), Date::MIN);
        assert_eq!(ok("9999-12-31"), Date::MAX);
        assert_eq!(Date::MIN.as_iso(), "0001-01-01");
        assert_eq!(Date::MAX.as_iso(), "9999-12-31");
        assert_eq!(Date::parse_iso("0000-01-01"), Err(ScalarError::InvalidDate));
        assert_eq!(Date::from_ymd(0, 1, 1), Err(ScalarError::InvalidDate));
        assert_eq!(Date::from_ymd(10000, 1, 1), Err(ScalarError::InvalidDate));
        assert_eq!(Date::parse_iso("10000-01-01"), Err(ScalarError::TooLong));
    }

    #[test]
    fn malformed_input() {
        for s in [
            "",
            "2024",
            "20240229",
            "2024/02/29",
            "2024-02-2x",
            "abcd-ef-gh",
            "2024-02-29 ",
            " 2024-02-29",
            "２０２４-02-29",
            "2024-13-01",
            "2024-00-10",
            "2024-04-31",
            "2024_02_29",
            "-024-02-29",
        ] {
            assert!(Date::parse_iso(s).is_err(), "{s:?} must be rejected");
        }
        assert_eq!(Date::parse_iso("2024-2-29"), Err(ScalarError::NonCanonical));
        assert_eq!(Date::parse_iso("24-02-29"), Err(ScalarError::NonCanonical));
        assert_eq!(Date::parse_iso("2024-02-290"), Err(ScalarError::TooLong));
        assert_eq!(Date::parse_iso("+2024-02-29"), Err(ScalarError::TooLong));
        assert_eq!(Date::parse_iso("2024-02-2a"), Err(ScalarError::InvalidDate));
    }

    #[test]
    fn round_trip_every_day_of_selected_years() {
        for year in [1u16, 1900, 2000, 2023, 2024, 9999] {
            for month in 1..=12u8 {
                for day in 1..=days_in_month(year, month) {
                    let d = Date::from_ymd(year, month, day).unwrap();
                    let text = d.as_iso();
                    assert_eq!(text.len(), 10);
                    assert_eq!(text, d.to_string());
                    assert_eq!(Date::parse_iso(&text), Ok(d));
                    assert_eq!(text.parse::<Date>(), Ok(d));
                    assert_eq!((d.year(), d.month(), d.day()), (year, month, day));
                }
            }
        }
    }

    #[test]
    fn ordering_is_chronological_and_lexical() {
        let mut all = Vec::new();
        for year in [1u16, 99, 100, 1899, 1900, 1999, 2000, 2024, 9998, 9999] {
            for month in 1..=12u8 {
                for day in [1u8, 9, 10, days_in_month(year, month)] {
                    all.push(Date::from_ymd(year, month, day).unwrap());
                }
            }
        }
        all.sort();
        all.dedup();
        for pair in all.windows(2) {
            assert!(pair[0] < pair[1]);
            assert!(pair[0].as_iso() < pair[1].as_iso(), "{pair:?}");
            let mut a = CanonWriter::new();
            let mut b = CanonWriter::new();
            pair[0].write_canon(&mut a);
            pair[1].write_canon(&mut b);
            assert!(a.finish() < b.finish());
        }
        assert!(ok("2024-02-29") < ok("2024-03-01"));
        assert!(ok("0999-12-31") < ok("1000-01-01"));
    }

    #[test]
    fn canonical_encoding_is_one_write_str() {
        let d = ok("2024-02-29");
        let mut a = CanonWriter::new();
        d.write_canon(&mut a);
        let mut b = CanonWriter::new();
        b.write_str("2024-02-29");
        assert_eq!(a.finish(), b.finish());
        // Frozen layout: canon uint length 10, then the ten ASCII bytes.
        let mut len = CanonWriter::new();
        len.write_uint(10);
        let mut expected = len.finish();
        expected.extend_from_slice(b"2024-02-29");
        let mut c = CanonWriter::new();
        d.write_canon(&mut c);
        assert_eq!(c.finish(), expected);
    }

    #[test]
    fn scalar_error_displays() {
        assert_eq!(ScalarError::InvalidDate.to_string(), "invalid date");
        assert_eq!(ScalarError::TooLong.to_string(), "scalar text too long");
    }
}
