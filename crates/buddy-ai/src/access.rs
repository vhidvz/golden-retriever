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

pub struct AccessInputs<'a> {
    pub local: LocalState,
    pub gateway: GatewayState,
    pub signed_in: bool,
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
    TimePassRequired,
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
            if !i.signed_in {
                return Blocked(Blocker::NotSignedIn);
            }
            if route == Route::TimePass {
                match i.entitlements.time_pass {
                    TimePassState::Unknown => Ready,
                    TimePassState::Inactive { .. } => Blocked(Blocker::TimePassRequired),
                    TimePassState::Active { .. } if i.entitlements.pass_seconds_left(i.monotonic_now).is_some() => Ready,
                    TimePassState::Active { .. } => Blocked(Blocker::TimePassRequired),
                }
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
    use buddy_account::MicroUsd;

    fn inputs(e: &Entitlements, gateway: GatewayState, signed_in: bool, local: LocalState) -> AccessInputs<'_> {
        AccessInputs { local, gateway, signed_in, entitlements: e, monotonic_now: 100.0 }
    }

    fn entitlements(pass: TimePassState, credits: CreditState) -> Entitlements {
        Entitlements { time_pass: pass, credits, server_time: 1_000, received_at: 100.0 }
    }

    #[test]
    fn local_is_free_whatever_the_account_says() {
        let worst = [
            entitlements(TimePassState::Inactive { expired_at: Some(1) }, CreditState::Balance { remaining: MicroUsd(-1_000_000) }),
            entitlements(TimePassState::Unknown, CreditState::Unknown),
        ];
        for e in &worst {
            for gateway in [GatewayState::NotConfigured, GatewayState::Invalid, GatewayState::Unreachable, GatewayState::Reachable] {
                for signed_in in [false, true] {
                    assert_eq!(availability(Route::Local, &inputs(e, gateway, signed_in, LocalState::Running)), Availability::Ready);
                }
            }
        }
        let e = Entitlements::unknown();
        assert_eq!(
            availability(Route::Local, &inputs(&e, GatewayState::Reachable, true, LocalState::NotRunning)),
            Availability::Blocked(Blocker::LocalRuntimeNotRunning)
        );
    }

    #[test]
    fn remote_routes_need_a_gateway_then_a_sign_in() {
        let e = Entitlements::unknown();
        for route in [Route::TimePass, Route::Metered] {
            let b = |g, s| availability(route, &inputs(&e, g, s, LocalState::Running));
            assert_eq!(b(GatewayState::NotConfigured, true), Availability::Blocked(Blocker::GatewayNotConfigured));
            assert_eq!(b(GatewayState::Invalid, true), Availability::Blocked(Blocker::GatewayInvalid));
            assert_eq!(b(GatewayState::Unreachable, true), Availability::Blocked(Blocker::GatewayUnreachable));
            assert_eq!(b(GatewayState::Reachable, false), Availability::Blocked(Blocker::NotSignedIn));
            assert_eq!(b(GatewayState::Configured, true), Availability::Ready, "unknown entitlement: the gateway decides");
        }
    }

    #[test]
    fn the_two_paid_routes_are_independent() {
        let pass_only = entitlements(TimePassState::Active { expires_at: 2_000 }, CreditState::Balance { remaining: MicroUsd(0) });
        let credit_only = entitlements(TimePassState::Inactive { expired_at: None }, CreditState::Balance { remaining: MicroUsd(1) });
        let a = |route, e| availability(route, &inputs(e, GatewayState::Reachable, true, LocalState::Running));
        assert_eq!(a(Route::TimePass, &pass_only), Availability::Ready);
        assert_eq!(a(Route::Metered, &pass_only), Availability::Blocked(Blocker::CreditsRequired), "a pass buys no credit");
        assert_eq!(a(Route::Metered, &credit_only), Availability::Ready);
        assert_eq!(a(Route::TimePass, &credit_only), Availability::Blocked(Blocker::TimePassRequired), "credit buys no pass");
    }

    #[test]
    fn a_pass_that_ran_out_since_the_snapshot_blocks() {
        let e = entitlements(TimePassState::Active { expires_at: 1_050 }, CreditState::Unknown);
        let mut i = inputs(&e, GatewayState::Reachable, true, LocalState::Running);
        assert_eq!(availability(Route::TimePass, &i), Availability::Ready);
        i.monotonic_now = 100.0 + 60.0;
        assert_eq!(availability(Route::TimePass, &i), Availability::Blocked(Blocker::TimePassRequired));
    }
}
