//! Whether a route can be used right now, and if not, what would make it usable.
//!
//! This is advice for the interface, not enforcement. The gateway checks the real
//! entitlement on every request; a stale local view can only make the app *more* cautious
//! (it blocks when the last known state is inactive) and never unlocks anything, because
//! an unknown entitlement lets the request through for the gateway to decide.

use buddy_account::{CreditState, Entitlements, TimePassState};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Local,
    TimePass,
    Metered,
}

/// The model gateway as the app last saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayState {
    /// No base URL configured: the infrastructure is ready, the connection is not.
    NotConfigured,
    /// A configuration exists but is invalid (placeholder host, cleartext, bad contract).
    Invalid,
    /// Valid configuration, not contacted yet.
    Configured,
    Reachable,
    Unreachable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    Running,
    NotRunning,
}

/// How the account stands for the paid routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    /// No session: the person signs in before a paid route can work.
    SignedOut,
    SignedIn,
    /// A session is held, but the last refresh could not reach the identity service (SC-62).
    /// The session is kept; the route reads "can't reach sign-in" and may be retried.
    Unreachable,
}

pub struct AccessInputs<'a> {
    pub local: LocalState,
    pub gateway: GatewayState,
    pub sign_in: SignInState,
    pub entitlements: &'a Entitlements,
    /// Monotonic seconds, the same clock the entitlements were stamped with.
    pub monotonic_now: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocker {
    LocalRuntimeNotRunning,
    GatewayNotConfigured,
    GatewayInvalid,
    GatewayUnreachable,
    NotSignedIn,
    /// The identity service could not be reached to refresh the session (SC-62). The session
    /// is kept, and trying again later may succeed.
    SignInUnreachable,
    TimePassRequired,
    /// The pass's usage allowance is used up until it resets on the server's clock (D-016).
    AllowanceExhausted,
    CreditsRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "blocker", rename_all = "snake_case")]
pub enum Availability {
    Ready,
    Blocked(Blocker),
}

pub fn availability(route: Route, i: &AccessInputs<'_>) -> Availability {
    use Availability::{Blocked, Ready};
    match route {
        // Deliberately reads nothing but the runtime.
        Route::Local => match i.local {
            LocalState::Running => Ready,
            LocalState::NotRunning => Blocked(Blocker::LocalRuntimeNotRunning),
        },
        Route::TimePass | Route::Metered => {
            match i.gateway {
                GatewayState::NotConfigured => return Blocked(Blocker::GatewayNotConfigured),
                GatewayState::Invalid => return Blocked(Blocker::GatewayInvalid),
                GatewayState::Unreachable => return Blocked(Blocker::GatewayUnreachable),
                GatewayState::Configured | GatewayState::Reachable => {}
            }
            match i.sign_in {
                SignInState::SignedOut => return Blocked(Blocker::NotSignedIn),
                // SC-62: the session is kept, but the identity service could not be reached
                // to refresh it; the route is blocked until a later attempt reaches it.
                SignInState::Unreachable => return Blocked(Blocker::SignInUnreachable),
                SignInState::SignedIn => {}
            }
            if route == Route::TimePass {
                // The pass state first: an inactive or run-out pass has its own, more
                // actionable reason than the allowance behind it.
                match i.entitlements.time_pass {
                    TimePassState::Inactive { .. } => return Blocked(Blocker::TimePassRequired),
                    TimePassState::Active { .. } if i.entitlements.pass_seconds_left(i.monotonic_now).is_none() => {
                        return Blocked(Blocker::TimePassRequired);
                    }
                    TimePassState::Unknown | TimePassState::Active { .. } => {}
                }
                // Then the allowance, when the snapshot has one, judged on the server's clock
                // so a snapshot taken before the reset stops blocking at the reset. A missing
                // allowance never blocks.
                if i.entitlements.pass_allowance_exhausted(i.monotonic_now) {
                    return Blocked(Blocker::AllowanceExhausted);
                }
                Ready
            } else {
                match i.entitlements.credits {
                    CreditState::Unknown => Ready,
                    CreditState::Balance { remaining } if remaining.is_positive() => Ready,
                    CreditState::Balance { .. } => Blocked(Blocker::CreditsRequired),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_account::{MicroUsd, PassAllowance};

    fn inputs(e: &Entitlements, gateway: GatewayState, sign_in: SignInState, local: LocalState) -> AccessInputs<'_> {
        AccessInputs { local, gateway, sign_in, entitlements: e, monotonic_now: 100.0 }
    }

    fn entitlements(pass: TimePassState, credits: CreditState) -> Entitlements {
        Entitlements { time_pass: pass, credits, allowance: None, server_time: 1_000, received_at: 100.0 }
    }

    #[test]
    fn local_is_free_whatever_the_account_says() {
        let worst = [
            entitlements(TimePassState::Inactive { expired_at: Some(1) }, CreditState::Balance { remaining: MicroUsd(-1_000_000) }),
            entitlements(TimePassState::Unknown, CreditState::Unknown),
        ];
        for e in &worst {
            for gateway in [GatewayState::NotConfigured, GatewayState::Invalid, GatewayState::Unreachable, GatewayState::Reachable] {
                for sign_in in [SignInState::SignedOut, SignInState::SignedIn, SignInState::Unreachable] {
                    assert_eq!(availability(Route::Local, &inputs(e, gateway, sign_in, LocalState::Running)), Availability::Ready);
                }
            }
        }
        let e = Entitlements::unknown();
        assert_eq!(
            availability(Route::Local, &inputs(&e, GatewayState::Reachable, SignInState::SignedIn, LocalState::NotRunning)),
            Availability::Blocked(Blocker::LocalRuntimeNotRunning)
        );
    }

    #[test]
    fn remote_routes_need_a_gateway_then_a_sign_in() {
        let e = Entitlements::unknown();
        for route in [Route::TimePass, Route::Metered] {
            let b = |g, s| availability(route, &inputs(&e, g, s, LocalState::Running));
            assert_eq!(b(GatewayState::NotConfigured, SignInState::SignedIn), Availability::Blocked(Blocker::GatewayNotConfigured));
            assert_eq!(b(GatewayState::Invalid, SignInState::SignedIn), Availability::Blocked(Blocker::GatewayInvalid));
            assert_eq!(b(GatewayState::Unreachable, SignInState::SignedIn), Availability::Blocked(Blocker::GatewayUnreachable));
            assert_eq!(b(GatewayState::Reachable, SignInState::SignedOut), Availability::Blocked(Blocker::NotSignedIn));
            assert_eq!(b(GatewayState::Configured, SignInState::SignedIn), Availability::Ready, "unknown entitlement: the gateway decides");
        }
    }

    /// SC-62: a session the identity service could not refresh is kept, and the paid routes
    /// read their own blocker ("can't reach sign-in") rather than "not signed in" or "ready".
    #[test]
    fn an_unreachable_sign_in_blocks_the_paid_routes_but_not_the_local_one() {
        let e = Entitlements::unknown();
        for route in [Route::TimePass, Route::Metered] {
            assert_eq!(
                availability(route, &inputs(&e, GatewayState::Reachable, SignInState::Unreachable, LocalState::Running)),
                Availability::Blocked(Blocker::SignInUnreachable)
            );
        }
        assert_eq!(
            availability(Route::Local, &inputs(&e, GatewayState::Reachable, SignInState::Unreachable, LocalState::Running)),
            Availability::Ready,
            "his own life and the local models never wait on sign-in"
        );
    }

    #[test]
    fn the_two_paid_routes_are_independent() {
        let pass_only = entitlements(TimePassState::Active { expires_at: 2_000 }, CreditState::Balance { remaining: MicroUsd(0) });
        let credit_only = entitlements(TimePassState::Inactive { expired_at: None }, CreditState::Balance { remaining: MicroUsd(1) });
        let a = |route, e| availability(route, &inputs(e, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running));
        assert_eq!(a(Route::TimePass, &pass_only), Availability::Ready);
        assert_eq!(a(Route::Metered, &pass_only), Availability::Blocked(Blocker::CreditsRequired), "a pass buys no credit");
        assert_eq!(a(Route::Metered, &credit_only), Availability::Ready);
        assert_eq!(a(Route::TimePass, &credit_only), Availability::Blocked(Blocker::TimePassRequired), "credit buys no pass");
    }

    // SC-13/SC-14: a refund or a lost dispute can debit more than the balance held, so the
    // snapshot can carry a debt. The snapshot as it crosses the IPC boundary keeps the sign
    // (never clamped to zero), a debt is not spendable credit, and it blocks only the metered
    // route: local models stay free, and an active pass still serves the pass route.
    #[test]
    fn a_negative_balance_reads_negative_and_blocks_metered_only() {
        // Parsed as the interface receives it, not compared to a value the test just built:
        // -2_500_000 must survive deserialization as a debt.
        let e: Entitlements = serde_json::from_value(serde_json::json!({
            "time_pass": { "state": "inactive", "expired_at": null },
            "credits": { "state": "balance", "remaining": -2_500_000 },
            "allowance": null,
            "server_time": 1_000,
            "received_at": 100.0,
        }))
        .unwrap();
        assert_eq!(e.credits, CreditState::Balance { remaining: MicroUsd(-2_500_000) }, "the parsed balance keeps its sign");
        assert!(!e.has_spendable_credit(), "a debt is not spendable credit");

        let i = inputs(&e, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(availability(Route::Metered, &i), Availability::Blocked(Blocker::CreditsRequired));
        assert_eq!(availability(Route::Local, &i), Availability::Ready, "local models stay free with a debt");

        // An active pass is unaffected by the debt: the pass route reads the pass, and a pass
        // buys no credit, so it neither blocks nor fixes the metered route.
        let with_pass = Entitlements { time_pass: TimePassState::Active { expires_at: 2_000 }, ..e };
        let i = inputs(&with_pass, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(availability(Route::TimePass, &i), Availability::Ready, "a debt does not block the pass route");
        assert_eq!(availability(Route::Metered, &i), Availability::Blocked(Blocker::CreditsRequired));
    }

    // SC-65: a route whose sales are switched off (its plans read "not offered yet") changes
    // nothing for the other routes. Availability reads the entitlement and the runtime, never
    // the payment catalogue, so the metered route keeps its credit and the local route its
    // runtime. This is a guard on the boundary: no sales switch may leak into another route.
    #[test]
    fn the_other_routes_stay_available() {
        // The state a sales switch leaves behind: no active pass, but credit and a runtime.
        let e = entitlements(TimePassState::Inactive { expired_at: None }, CreditState::Balance { remaining: MicroUsd(1_000) });
        let i = inputs(&e, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(availability(Route::Metered, &i), Availability::Ready, "a pass with no sellable plan never blocks metered models");
        assert_eq!(availability(Route::Local, &i), Availability::Ready, "local models stay free whatever a route's sales say");
    }

    #[test]
    fn an_exhausted_allowance_blocks_the_pass_route_until_reset_on_the_server_clock() {
        let mut e = entitlements(TimePassState::Active { expires_at: 2_000_000 }, CreditState::Unknown);
        e.allowance = Some(PassAllowance { limit: MicroUsd(2_000_000), used: MicroUsd(2_000_000), resets_at: 1_050 });
        let a = |i: &AccessInputs<'_>| availability(Route::TimePass, i);
        let mut i = inputs(&e, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(a(&i), Availability::Blocked(Blocker::AllowanceExhausted));
        assert_eq!(availability(Route::Metered, &i), Availability::Ready, "an exhausted allowance never spends credit");

        // The snapshot says server_time 1_000 at monotonic 100; the reset is at 1_050.
        i.monotonic_now = 149.0;
        assert_eq!(a(&i), Availability::Blocked(Blocker::AllowanceExhausted), "still before the reset on the server clock");
        i.monotonic_now = 150.0;
        assert_eq!(a(&i), Availability::Ready, "at the reset instant the allowance is no longer exhausted");
        i.monotonic_now = 600.0;
        assert_eq!(a(&i), Availability::Ready, "and it stays ready after the reset");

        let partly = Entitlements { allowance: Some(PassAllowance { limit: MicroUsd(2_000_000), used: MicroUsd(1_999_999), resets_at: 1_050 }), ..e };
        let i = inputs(&partly, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(a(&i), Availability::Ready, "a partly used allowance never blocks");

        // An Active snapshot that has run out keeps its own reason even while the allowance
        // is also exhausted (Minor 3).
        let expired = Entitlements { time_pass: TimePassState::Active { expires_at: 1_000 }, ..e };
        let i = inputs(&expired, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(a(&i), Availability::Blocked(Blocker::TimePassRequired), "an expired pass outranks the allowance");

        // An unknown pass state still goes on to a known exhausted allowance.
        let unknown = Entitlements { time_pass: TimePassState::Unknown, ..e };
        let i = inputs(&unknown, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(a(&i), Availability::Blocked(Blocker::AllowanceExhausted), "a known exhausted allowance still blocks");
    }

    #[test]
    fn a_pass_that_ran_out_since_the_snapshot_blocks() {
        let e = entitlements(TimePassState::Active { expires_at: 1_050 }, CreditState::Unknown);
        let mut i = inputs(&e, GatewayState::Reachable, SignInState::SignedIn, LocalState::Running);
        assert_eq!(availability(Route::TimePass, &i), Availability::Ready);
        i.monotonic_now = 100.0 + 60.0;
        assert_eq!(availability(Route::TimePass, &i), Availability::Blocked(Blocker::TimePassRequired));
    }
}
