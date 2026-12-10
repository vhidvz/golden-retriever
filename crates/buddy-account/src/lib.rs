//! What the app knows about a person's paid access to remote models.
//!
//! Two products exist and stay independent of each other and of local models:
//!
//! - a **time pass** for the cloud models of the local runtime's vendor, bought in fixed
//!   plans ([`plans`]);
//! - **credits** for models of other providers, topped up with an amount the person chooses
//!   ([`topup`]) and drawn down by metered usage.
//!
//! The server is the authority for both. This crate only holds the app's *view* of them
//! ([`entitlements`]), with the time it was true, so the interface can show it honestly. It
//! never grants access: a stale or optimistic view must not be able to unlock anything.
//! Local models are free and never consult this crate.

pub mod entitlements;
pub mod money;
pub mod plans;
pub mod session;
pub mod topup;

pub use entitlements::{CreditState, Entitlements, PassAllowance, TimePassState};
pub use money::{Cents, MicroUsd};
pub use plans::{CLOUD_PASS_PLANS, CloudPassPlan, PlanKey};
pub use session::{AccountSession, SecretToken};
pub use topup::{TopUpError, TopUpLimits, parse_amount};
