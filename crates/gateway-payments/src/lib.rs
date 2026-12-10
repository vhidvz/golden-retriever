//! The payment gateway client.
//!
//! Payments go through one configurable gateway that speaks the Stripe-compatible Checkout
//! Sessions contract: the app asks it to create a hosted checkout for a plan or a top-up,
//! opens the returned page in the person's browser, and reads the session back to learn how
//! it ended. The gateway holds the secret keys, receives and verifies the payment events,
//! and fulfils a confirmed payment exactly once. The full contract is in the superrepo at
//! `docs/golden-retriever/contracts/payment-gateway.md`.
//!
//! What this side guarantees:
//!
//! - every purchase attempt has one idempotency key, reused for every retry of its creation,
//!   so a lost response never produces a second checkout ([`attempt`]);
//! - a browser redirect proves nothing: an attempt is "confirmed" only when the session read
//!   back from the gateway says it is paid, and access itself changes only when the server's
//!   entitlement view does;
//! - prices come from the gateway by lookup key, and a plan is offered only at the owner's
//!   amount ([`prices`]);
//! - nothing here knows about Buddy, accounts or the interface, and no secret key is ever
//!   held by the app.

pub mod attempt;
mod client;
mod config;
mod error;
mod form;
pub mod prices;
mod session;

pub use attempt::safe_checkout_url;
pub use attempt::{AttemptState, Purchase, PurchaseAttempt};
pub use client::PaymentGateway;
pub use config::{ConfigError, PaymentGatewayConfig, PaymentSettings, TESTED_API_VERSION};
pub use error::{PaymentError, PaymentErrorKind};
pub use prices::{Catalogue, CheckoutLine, NotOffered, Offer, PlanPricing, Price, TOP_UP_LOOKUP_KEY, offer_for_plan, top_up_product};
pub use session::{CheckoutSession, PaymentIntentRef, PaymentStatus, SessionStatus};
