//! The time-pass plans for cloud models, as the product owner defined them.
//!
//! These values label the offer in the interface. The amount actually charged is decided by
//! the payment gateway on its hosted checkout page, and the access period by the server when
//! it fulfils a confirmed payment, so a mismatch here cannot over- or under-charge anyone.
//! How a "month" is counted and whether a new pass extends an active one are open owner
//! decisions (superrepo docs/golden-retriever/requirements.md, OQ-3 and OQ-4).

use crate::money::Cents;
use serde::{Deserialize, Serialize};

/// The stable identifier a plan is requested by. It travels to the payment gateway, so it
/// never changes once released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlanKey {
    #[serde(rename = "cloud_pass_1m")]
    CloudPass1M,
    #[serde(rename = "cloud_pass_3m")]
    CloudPass3M,
    #[serde(rename = "cloud_pass_9m")]
    CloudPass9M,
}

impl PlanKey {
    pub fn as_str(self) -> &'static str {
        match self {
            PlanKey::CloudPass1M => "cloud_pass_1m",
            PlanKey::CloudPass3M => "cloud_pass_3m",
            PlanKey::CloudPass9M => "cloud_pass_9m",
        }
    }

    pub fn parse(text: &str) -> Option<PlanKey> {
        CLOUD_PASS_PLANS.iter().map(|p| p.key).find(|k| k.as_str() == text)
    }

    pub fn plan(self) -> &'static CloudPassPlan {
        CLOUD_PASS_PLANS.iter().find(|p| p.key == self).expect("every key has a plan")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CloudPassPlan {
    pub key: PlanKey,
    pub months: u32,
    pub price: Cents,
}

/// $5 for one month, $10 for three months, $20 for nine months (requirements FR-PAY-1).
pub const CLOUD_PASS_PLANS: [CloudPassPlan; 3] = [
    CloudPassPlan { key: PlanKey::CloudPass1M, months: 1, price: Cents(500) },
    CloudPassPlan { key: PlanKey::CloudPass3M, months: 3, price: Cents(1000) },
    CloudPassPlan { key: PlanKey::CloudPass9M, months: 9, price: Cents(2000) },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_match_the_owner_table() {
        let table: Vec<(u32, i64)> = CLOUD_PASS_PLANS.iter().map(|p| (p.months, p.price.0)).collect();
        assert_eq!(table, vec![(1, 500), (3, 1000), (9, 2000)]);
    }

    #[test]
    fn keys_round_trip_and_unknown_keys_are_refused() {
        for plan in CLOUD_PASS_PLANS {
            assert_eq!(PlanKey::parse(plan.key.as_str()), Some(plan.key));
            assert_eq!(serde_json::to_string(&plan.key).unwrap(), format!("\"{}\"", plan.key.as_str()));
            assert_eq!(plan.key.plan(), &plan);
        }
        assert_eq!(PlanKey::parse("cloud_pass_12m"), None);
        assert_eq!(PlanKey::parse(""), None);
    }
}
