//! The billing module: plans, credits and Stripe. Off unless an admin switches it on or `MODULES`
//! names it; while off, every limit check answers "no limit" and nothing is charged. README.md
//! beside this file says how to turn it on.
mod plans;
pub use plans::*;

pub mod checkout;
pub mod handlers;
pub mod redirect;
pub mod requests;
pub mod resources;
pub mod stripe;
pub mod stripe_check;
pub mod x_credit_sweep;
