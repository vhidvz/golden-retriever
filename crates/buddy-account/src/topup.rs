//! Credit top-ups: an amount the person chooses, read the way they typed it.

use crate::money::Cents;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The range a top-up must fall in. The payment gateway enforces its own limits too; these
/// exist so the person hears "too small" before a browser opens, not after.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopUpLimits {
    pub min: Cents,
    pub max: Cents,
}

impl Default for TopUpLimits {
    /// Provisional ruling until the owner sets them (requirements OQ-5): card fees make
    /// anything under $5 poor value, and a single top-up above $500 is more likely a typo.
    fn default() -> Self {
        TopUpLimits { min: Cents(500), max: Cents(50_000) }
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum TopUpError {
    #[error("the amount is empty")]
    Empty,
    #[error("the amount is not a number")]
    NotANumber,
    #[error("the amount has more than two decimals")]
    TooPrecise,
    #[error("the amount is below the minimum")]
    BelowMinimum { min: Cents },
    #[error("the amount is above the maximum")]
    AboveMaximum { max: Cents },
}

/// Reads a dollar amount as a person types it: Latin, Persian (`۰`–`۹`) or Arabic-Indic
/// (`٠`–`٩`) digits, mixed freely; `.` or the Arabic decimal separator `٫` as the decimal
/// mark; `,`, `٬`, `،` and spaces as ignored grouping before it; an optional leading `$`.
/// A `/`, which some Persian layouts type for the decimal mark, is refused rather than
/// guessed, as are negative amounts and more than two decimals.
pub fn parse_amount(text: &str) -> Result<Cents, TopUpError> {
    let mut digits = String::new();
    let mut seen_point = false;
    let mut decimals = 0usize;
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix('$').unwrap_or(trimmed).trim_start();
    if trimmed.is_empty() {
        return Err(TopUpError::Empty);
    }
    for c in trimmed.chars() {
        let d = match c {
            '0'..='9' => Some(c as u32 - '0' as u32),
            '۰'..='۹' => Some(c as u32 - '۰' as u32),
            '٠'..='٩' => Some(c as u32 - '٠' as u32),
            _ => None,
        };
        match (d, c) {
            (Some(d), _) => {
                if seen_point {
                    decimals += 1;
                }
                digits.push(char::from_digit(d, 10).expect("a single digit"));
            }
            (None, '.' | '٫') if !seen_point => seen_point = true,
            (None, ',' | '٬' | '،' | ' ' | '\u{202F}' | '\u{00A0}') if !seen_point => {}
            _ => return Err(TopUpError::NotANumber),
        }
    }
    if digits.is_empty() {
        return Err(TopUpError::NotANumber);
    }
    if decimals > 2 {
        return Err(TopUpError::TooPrecise);
    }
    // Pad to exactly two decimals: "12" → "1200", "12.5" → "1250".
    for _ in decimals..2 {
        digits.push('0');
    }
    let cents: i64 = digits.parse().map_err(|_| TopUpError::NotANumber)?;
    Ok(Cents(cents))
}

impl TopUpLimits {
    pub fn check(&self, amount: Cents) -> Result<Cents, TopUpError> {
        if amount < self.min {
            Err(TopUpError::BelowMinimum { min: self.min })
        } else if amount > self.max {
            Err(TopUpError::AboveMaximum { max: self.max })
        } else {
            Ok(amount)
        }
    }

    /// Parse and check in one step: what the interface calls on every keystroke.
    pub fn read(&self, text: &str) -> Result<Cents, TopUpError> {
        self.check(parse_amount(text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_amounts() {
        assert_eq!(parse_amount("12"), Ok(Cents(1200)));
        assert_eq!(parse_amount("12.5"), Ok(Cents(1250)));
        assert_eq!(parse_amount(" $12.05 "), Ok(Cents(1205)));
        assert_eq!(parse_amount("1,250.00"), Ok(Cents(125_000)));
        assert_eq!(parse_amount("0.5"), Ok(Cents(50)));
    }

    #[test]
    fn persian_and_arabic_indic_digits_and_separators() {
        assert_eq!(parse_amount("۱۲"), Ok(Cents(1200)));
        assert_eq!(parse_amount("۱۲٫۵"), Ok(Cents(1250)));
        assert_eq!(parse_amount("۱٬۲۵۰"), Ok(Cents(125_000)));
        assert_eq!(parse_amount("٢٠"), Ok(Cents(2000)));
        assert_eq!(parse_amount("1۲.5"), Ok(Cents(1250)), "mixed digit sets from a mixed keyboard");
    }

    #[test]
    fn garbage_is_refused_not_guessed() {
        assert_eq!(parse_amount(""), Err(TopUpError::Empty));
        assert_eq!(parse_amount("  "), Err(TopUpError::Empty));
        assert_eq!(parse_amount("$"), Err(TopUpError::Empty));
        assert_eq!(parse_amount("abc"), Err(TopUpError::NotANumber));
        assert_eq!(parse_amount("-5"), Err(TopUpError::NotANumber));
        assert_eq!(parse_amount("1.2.3"), Err(TopUpError::NotANumber));
        assert_eq!(parse_amount("12/5"), Err(TopUpError::NotANumber));
        assert_eq!(parse_amount("1.234"), Err(TopUpError::TooPrecise));
        assert_eq!(parse_amount("."), Err(TopUpError::NotANumber));
        assert_eq!(parse_amount("1.2,5"), Err(TopUpError::NotANumber), "no grouping after the decimal mark");
        assert_eq!(parse_amount("99999999999999999999"), Err(TopUpError::NotANumber));
    }

    #[test]
    fn limits_both_directions() {
        let limits = TopUpLimits::default();
        assert_eq!(limits.read("4.99"), Err(TopUpError::BelowMinimum { min: Cents(500) }));
        assert_eq!(limits.read("5"), Ok(Cents(500)));
        assert_eq!(limits.read("500"), Ok(Cents(50_000)));
        assert_eq!(limits.read("500.01"), Err(TopUpError::AboveMaximum { max: Cents(50_000) }));
    }
}
