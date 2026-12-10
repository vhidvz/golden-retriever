//! The app's last-known view of what a person has paid for.
//!
//! Every value carries the server time it was true at. Remaining time is counted on the
//! server's clock, carried forward by the local monotonic difference, so a wrong or changed
//! system clock neither shortens nor stretches what the interface shows. Nothing here unlocks
//! access: the model gateway checks the real entitlement on every request.

use crate::money::MicroUsd;
use serde::{Deserialize, Serialize};

/// The time pass, as last reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TimePassState {
    /// Never fetched, or the last fetch failed: say "unknown", never "none".
    Unknown,
    /// The account has never had a pass, or the last one has expired.
    Inactive { expired_at: Option<i64> },
    /// Valid until this server time (Unix seconds).
    Active { expires_at: i64 },
}

/// The credit balance, as last reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CreditState {
    Unknown,
    /// Purchased minus used. May be negative: a request already in flight can overdraw.
    Balance {
        remaining: MicroUsd,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entitlements {
    pub time_pass: TimePassState,
    pub credits: CreditState,
    /// Server time (Unix seconds) the values above were true at.
    pub server_time: i64,
    /// Local monotonic seconds when they were received (any fixed origin, never wall time).
    pub received_at: f64,
}

impl Entitlements {
    /// Nothing known yet.
    pub fn unknown() -> Self {
        Entitlements { time_pass: TimePassState::Unknown, credits: CreditState::Unknown, server_time: 0, received_at: 0.0 }
    }

    /// The server's clock now, estimated from when the snapshot arrived.
    pub fn server_now(&self, monotonic_now: f64) -> i64 {
        let elapsed = (monotonic_now - self.received_at).max(0.0);
        self.server_time + elapsed as i64
    }

    /// Seconds left on the pass, or `None` when there is no active pass or it is unknown.
    pub fn pass_seconds_left(&self, monotonic_now: f64) -> Option<i64> {
        match self.time_pass {
            TimePassState::Active { expires_at } => {
                let left = expires_at - self.server_now(monotonic_now);
                (left > 0).then_some(left)
            }
            _ => None,
        }
    }

    /// How old the snapshot is. The interface labels a view older than a few minutes as such.
    pub fn age_secs(&self, monotonic_now: f64) -> f64 {
        (monotonic_now - self.received_at).max(0.0)
    }

    pub fn has_spendable_credit(&self) -> bool {
        matches!(self.credits, CreditState::Balance { remaining } if remaining.is_positive())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(pass: TimePassState) -> Entitlements {
        Entitlements { time_pass: pass, credits: CreditState::Unknown, server_time: 1_000_000, received_at: 50.0 }
    }

    #[test]
    fn remaining_time_runs_on_the_server_clock() {
        let e = snapshot(TimePassState::Active { expires_at: 1_000_000 + 3_600 });
        assert_eq!(e.pass_seconds_left(50.0), Some(3_600));
        assert_eq!(e.pass_seconds_left(50.0 + 600.0), Some(3_000));
        assert_eq!(e.pass_seconds_left(50.0 + 3_600.0), None, "expired exactly now is expired");
        assert_eq!(e.pass_seconds_left(50.0 + 9_999.0), None);
    }

    #[test]
    fn a_monotonic_reading_before_receipt_never_adds_time() {
        let e = snapshot(TimePassState::Active { expires_at: 1_000_000 + 60 });
        assert_eq!(e.pass_seconds_left(10.0), Some(60));
        assert_eq!(e.age_secs(10.0), 0.0);
    }

    #[test]
    fn unknown_and_inactive_never_read_as_active() {
        assert_eq!(snapshot(TimePassState::Unknown).pass_seconds_left(50.0), None);
        assert_eq!(snapshot(TimePassState::Inactive { expired_at: Some(1) }).pass_seconds_left(50.0), None);
        assert_eq!(Entitlements::unknown().pass_seconds_left(0.0), None);
    }

    #[test]
    fn spendable_credit_needs_a_known_positive_balance() {
        let mut e = Entitlements::unknown();
        assert!(!e.has_spendable_credit());
        e.credits = CreditState::Balance { remaining: MicroUsd(0) };
        assert!(!e.has_spendable_credit());
        e.credits = CreditState::Balance { remaining: MicroUsd(-5) };
        assert!(!e.has_spendable_credit());
        e.credits = CreditState::Balance { remaining: MicroUsd(1) };
        assert!(e.has_spendable_credit());
    }

    #[test]
    fn serialises_with_a_state_tag_for_the_interface() {
        let json = serde_json::to_value(TimePassState::Active { expires_at: 5 }).unwrap();
        assert_eq!(json, serde_json::json!({ "state": "active", "expires_at": 5 }));
    }
}
