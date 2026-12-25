//! The gateway's catalogue, read by lookup key.
//!
//! Prices are not the app's to decide: the owner's table says what a plan should cost, and
//! the gateway is asked what it actually sells. A plan is offered only when the returned
//! price is active, in the configured currency, and exactly at the owner's amount; anything
//! else reads "not offered yet", so a changed price can never pass silently. The checkout is
//! built from the returned identifiers (a plan's price id, the top-up's product), never from
//! values in the settings file.

use serde::{Deserialize, Serialize};

/// The lookup key of the top-up product's price. The plans' keys are the account's plan keys,
/// which this crate is not allowed to know (ruling R6), so the caller passes them.
pub const TOP_UP_LOOKUP_KEY: &str = "credit_top_up";

/// One price as the gateway reports it. Every field the offer check reads is optional in the
/// response and defaulted here, so a newer shape degrades to "not offered", never to a guess.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Price {
    pub id: String,
    #[serde(default)]
    pub lookup_key: Option<String>,
    #[serde(default)]
    pub unit_amount: Option<i64>,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub product: Option<String>,
}

/// Why a plan or a top-up is not offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotOffered {
    /// The gateway returned no price for this lookup key.
    NoPrice,
    /// The price exists but is switched off.
    Inactive,
    /// The price's amount is not the owner's table amount.
    AmountDiffers,
    /// The price is in another currency than the configured one.
    CurrencyDiffers,
    /// The catalogue could not be read at all.
    Unreachable,
}

/// What the offer check needs to know about a plan: its gateway lookup key and the amount the
/// owner set for it. Kept local so this crate depends on nothing of the Buddy's account types
/// (controller ruling R6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanPricing<'a> {
    pub lookup_key: &'a str,
    pub owner_amount_cents: i64,
}

/// The plan and top-up catalogue the app asked for, or the fact that it could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Catalogue {
    Read(Vec<Price>),
    Unreadable,
}

/// Whether a plan is sold, and at what amount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offer {
    Offered { price_id: String, amount_cents: i64 },
    NotOffered(NotOffered),
}

impl Serialize for Offer {
    /// `{ "state": "offered", "price_id", "amount_cents" }` or
    /// `{ "state": "not_offered", "reason" }`, the shape the interface reads.
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        match self {
            Offer::Offered { price_id, amount_cents } => {
                let mut state = serializer.serialize_struct("Offer", 3)?;
                state.serialize_field("state", "offered")?;
                state.serialize_field("price_id", price_id)?;
                state.serialize_field("amount_cents", amount_cents)?;
                state.end()
            }
            Offer::NotOffered(reason) => {
                let mut state = serializer.serialize_struct("Offer", 2)?;
                state.serialize_field("state", "not_offered")?;
                state.serialize_field("reason", reason)?;
                state.end()
            }
        }
    }
}

/// The line a checkout is created for: a plan's price id, a top-up's product and amount, or
/// a paid skill whose amount the server owns. The optional skill `price_cents` is only a
/// consistency check; omitting it still charges the server's published price.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutLine {
    Price { id: String },
    Amount { product: String, amount_cents: i64 },
    Skill { price_cents: Option<i64> },
}

impl Catalogue {
    pub fn read(prices: Vec<Price>) -> Catalogue {
        Catalogue::Read(prices)
    }

    pub fn unreadable() -> Catalogue {
        Catalogue::Unreadable
    }

    /// A failed reading offers nothing: the interface says "not offered yet" rather than show
    /// an amount the gateway did not give.
    pub fn offer(&self, plan: PlanPricing<'_>, currency: &str) -> Offer {
        match self {
            Catalogue::Read(prices) => offer_for_plan(plan, prices, currency),
            Catalogue::Unreadable => Offer::NotOffered(NotOffered::Unreachable),
        }
    }

    pub fn top_up_product(&self, currency: &str) -> Option<String> {
        match self {
            Catalogue::Read(prices) => top_up_product(prices, currency),
            Catalogue::Unreadable => None,
        }
    }
}

/// A plan is offered only at the owner's amount, in the configured currency, from an active
/// price. Any mismatch is named, never rounded or guessed.
pub fn offer_for_plan(plan: PlanPricing<'_>, prices: &[Price], currency: &str) -> Offer {
    let mut inactive = false;
    let mut found: Option<&Price> = None;
    for price in prices {
        if price.lookup_key.as_deref() != Some(plan.lookup_key) {
            continue;
        }
        if !price.active {
            inactive = true;
            continue;
        }
        found = Some(price);
        break;
    }
    let Some(price) = found else {
        return Offer::NotOffered(if inactive { NotOffered::Inactive } else { NotOffered::NoPrice });
    };
    // A tiered or custom-amount price has no single amount to show or compare.
    let Some(amount) = price.unit_amount else {
        return Offer::NotOffered(NotOffered::NoPrice);
    };
    if !price.currency.eq_ignore_ascii_case(currency) {
        return Offer::NotOffered(NotOffered::CurrencyDiffers);
    }
    if amount != plan.owner_amount_cents {
        return Offer::NotOffered(NotOffered::AmountDiffers);
    }
    Offer::Offered { price_id: price.id.clone(), amount_cents: amount }
}

/// The product a free-amount top-up is sold as, from the top-up price: active, in the
/// configured currency, and naming a product.
pub fn top_up_product(prices: &[Price], currency: &str) -> Option<String> {
    prices
        .iter()
        .filter(|price| price.lookup_key.as_deref() == Some(TOP_UP_LOOKUP_KEY))
        .find(|price| price.active && price.currency.eq_ignore_ascii_case(currency))
        .and_then(|price| price.product.clone())
        .filter(|product| !product.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn price(id: &str, lookup_key: &str, unit_amount: i64, currency: &str, active: bool) -> Price {
        Price {
            id: id.into(),
            lookup_key: Some(lookup_key.into()),
            unit_amount: Some(unit_amount),
            currency: currency.into(),
            active,
            product: Some("prod_1".into()),
        }
    }

    fn plan() -> PlanPricing<'static> {
        PlanPricing { lookup_key: "cloud_pass_1m", owner_amount_cents: 500 }
    }

    // SC-16: a price that is not the owner's is not offered, and neither is a switched-off
    // one, a missing one, or one in another currency.
    #[test]
    fn a_plan_is_offered_only_at_the_owner_price() {
        let owner = plan();
        assert_eq!(
            offer_for_plan(owner, &[price("price_ok", "cloud_pass_1m", 500, "usd", true)], "usd"),
            Offer::Offered { price_id: "price_ok".into(), amount_cents: 500 }
        );
        assert_eq!(
            offer_for_plan(owner, &[price("price_600", "cloud_pass_1m", 600, "usd", true)], "usd"),
            Offer::NotOffered(NotOffered::AmountDiffers)
        );
        assert_eq!(offer_for_plan(owner, &[price("price_off", "cloud_pass_1m", 500, "usd", false)], "usd"), Offer::NotOffered(NotOffered::Inactive));
        assert_eq!(offer_for_plan(owner, &[price("price_other", "cloud_pass_3m", 500, "usd", true)], "usd"), Offer::NotOffered(NotOffered::NoPrice));
        assert_eq!(
            offer_for_plan(owner, &[price("price_eur", "cloud_pass_1m", 500, "eur", true)], "usd"),
            Offer::NotOffered(NotOffered::CurrencyDiffers)
        );
        let mut tiered = price("price_tier", "cloud_pass_1m", 500, "usd", true);
        tiered.unit_amount = None;
        assert_eq!(offer_for_plan(owner, &[tiered], "usd"), Offer::NotOffered(NotOffered::NoPrice), "no amount is not an amount");
    }

    #[test]
    fn the_wire_state_names_offered_or_the_reason() {
        let offered = serde_json::to_value(Offer::Offered { price_id: "price_1".into(), amount_cents: 500 }).unwrap();
        assert_eq!(offered, serde_json::json!({"state":"offered","price_id":"price_1","amount_cents":500}));
        let missing = serde_json::to_value(Offer::NotOffered(NotOffered::NoPrice)).unwrap();
        assert_eq!(missing, serde_json::json!({"state":"not_offered","reason":"no_price"}));
    }

    #[test]
    fn an_active_price_wins_over_an_inactive_one_with_the_same_key() {
        let prices = [price("old", "cloud_pass_1m", 500, "usd", false), price("new", "cloud_pass_1m", 500, "usd", true)];
        assert_eq!(offer_for_plan(plan(), &prices, "usd"), Offer::Offered { price_id: "new".into(), amount_cents: 500 });
    }

    #[test]
    fn the_top_up_comes_from_its_lookup_key_in_the_configured_currency() {
        let prices = [price("price_pass", "cloud_pass_1m", 500, "usd", true), price("price_top", TOP_UP_LOOKUP_KEY, 0, "usd", true)];
        assert_eq!(top_up_product(&prices, "usd"), Some("prod_1".into()));
        assert_eq!(top_up_product(&prices, "eur"), None, "a price in another currency is not ours");
        assert_eq!(top_up_product(&[price("price_off", TOP_UP_LOOKUP_KEY, 0, "usd", false)], "usd"), None);
        let mut no_product = price("price_top", TOP_UP_LOOKUP_KEY, 0, "usd", true);
        no_product.product = None;
        assert_eq!(top_up_product(&[no_product], "usd"), None);
    }
}
