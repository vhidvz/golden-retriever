//! Money as integers. Floating point never holds an amount the person pays or owns.

use serde::{Deserialize, Serialize};
use std::fmt;

/// An amount in US cents: prices and top-ups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cents(pub i64);

impl Cents {
    pub fn to_micro_usd(self) -> MicroUsd {
        MicroUsd(self.0.saturating_mul(10_000))
    }
}

impl fmt::Display for Cents {
    /// `1234` → `12.34`; the currency sign is the interface's job.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        write!(f, "{sign}{}.{:02}", abs / 100, abs % 100)
    }
}

/// An amount in millionths of a US dollar: metered usage and credit balances, where a single
/// request can cost a fraction of a cent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MicroUsd(pub i64);

impl MicroUsd {
    pub const ZERO: MicroUsd = MicroUsd(0);

    /// Converts a dollar amount a remote service reported as a JSON number.
    ///
    /// Rounds to the nearest micro-dollar. Refuses NaN, infinities and magnitudes beyond
    /// what an `i64` of micro-dollars holds, rather than saturating to a wrong balance.
    pub fn from_usd(value: f64) -> Option<MicroUsd> {
        if !value.is_finite() {
            return None;
        }
        let scaled = (value * 1_000_000.0).round();
        // 9.2e12 dollars is far beyond any real balance; anything larger is a protocol error.
        if scaled.abs() >= 9.0e18 {
            return None;
        }
        Some(MicroUsd(scaled as i64))
    }

    pub fn is_positive(self) -> bool {
        self.0 > 0
    }

    /// Whole cents, rounded down: what the interface shows as the spendable balance.
    pub fn floor_cents(self) -> Cents {
        Cents(self.0.div_euclid(10_000))
    }
}

impl fmt::Display for MicroUsd {
    /// Up to six decimals, trailing zeros trimmed but at least two kept: `1_500_000` → `1.50`,
    /// `1_234` → `0.001234`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let abs = self.0.unsigned_abs();
        let mut frac = format!("{:06}", abs % 1_000_000);
        while frac.len() > 2 && frac.ends_with('0') {
            frac.pop();
        }
        write!(f, "{sign}{}.{frac}", abs / 1_000_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cents_display_keeps_two_decimals_and_the_sign() {
        assert_eq!(Cents(500).to_string(), "5.00");
        assert_eq!(Cents(1234).to_string(), "12.34");
        assert_eq!(Cents(7).to_string(), "0.07");
        assert_eq!(Cents(-250).to_string(), "-2.50");
    }

    #[test]
    fn micro_usd_from_reported_numbers_rounds_and_refuses_garbage() {
        assert_eq!(MicroUsd::from_usd(0.000_001_4), Some(MicroUsd(1)));
        assert_eq!(MicroUsd::from_usd(12.5), Some(MicroUsd(12_500_000)));
        assert_eq!(MicroUsd::from_usd(-0.25), Some(MicroUsd(-250_000)));
        // 0.1 + 0.2 is not 0.3 in binary; rounding must still land on the right micro-dollar.
        assert_eq!(MicroUsd::from_usd(0.1 + 0.2), Some(MicroUsd(300_000)));
        assert_eq!(MicroUsd::from_usd(f64::NAN), None);
        assert_eq!(MicroUsd::from_usd(f64::INFINITY), None);
        assert_eq!(MicroUsd::from_usd(1e20), None);
    }

    #[test]
    fn micro_usd_display_and_floor() {
        assert_eq!(MicroUsd(1_500_000).to_string(), "1.50");
        assert_eq!(MicroUsd(1_234).to_string(), "0.001234");
        assert_eq!(MicroUsd(-10_000).to_string(), "-0.01");
        assert_eq!(MicroUsd(1_999_999).floor_cents(), Cents(199));
        assert_eq!(MicroUsd(-1).floor_cents(), Cents(-1), "a debt is never rounded away");
        assert_eq!(Cents(500).to_micro_usd(), MicroUsd(5_000_000));
    }
}
