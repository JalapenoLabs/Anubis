//! Subscription billing: plans in configuration, money at Stripe.
//!
//! Billing attaches to the **organization**, which is the tenant that owns
//! teams and pays for them (see `docs/tenancy.md`). An organization holds at
//! most one live **plan subscription**, which buys a plan defined in the
//! application's `config/billing.yml` rather than in a database table, and any
//! number of live **subject subscriptions**, each paying for one of the
//! application's own records (a [`Subject`]). Every subscription carries its
//! line items, one per Stripe price, so an add-on is an item beside the thing
//! it adds to.
//!
//! # The pieces
//!
//! - [`PlanSet`] is the compiled `config/billing.yml`: the plans, their Stripe
//!   prices, and the limits each grants. It is validated at boot exactly as
//!   [`crate::roles::RoleSet`] is, so a bad edit fails the build rather than a
//!   customer's checkout.
//! - [`stripe::Client`] is the small REST client the framework talks to Stripe
//!   with: create a customer, open a checkout session, open a portal session,
//!   and read subscriptions back.
//! - [`Subscription`] is the row mirroring Stripe's own record, which the
//!   application authorizes and renders from, and [`SubscriptionItem`] is one
//!   of its line items.
//! - [`Subscriptions`] is what an application calls to start, change, and
//!   cancel the subscriptions it sells per record, adding or removing an
//!   add-on mid-period on Stripe's proration.
//! - [`StripeBillingEvent`] is one thing Stripe said, stored before anything is
//!   made of it, and [`Reconciler`] is the only thing that writes the
//!   projection from it.
//! - [`Limits`] is what makes a plan's limits mean something: it resolves the
//!   plan an organization is on and answers whether one more record fits.
//! - [`Wallets`] spends an organization's prepaid credit from the
//!   application's own metering; the [`wallet`] module holds the balance, the
//!   append-only ledger it is the sum of, top-ups, auto-recharge, and refunds.
//!
//! [`router`] serves the organization-scoped endpoints an application mounts
//! under `/billing`; [`webhook_router`] serves the receiver Stripe posts to,
//! mounted under `/webhooks`.
//!
//! # The lifecycle
//!
//! A purchase is a redirect to Stripe Checkout, so nothing about it comes back
//! through the browser that can be trusted. What is trusted is Stripe's own
//! events, and the loop is three steps:
//!
//! 1. [`webhook_router`] verifies the signature, stores the event, and queues
//!    [`ProcessStripeEvent`]. Nothing is decided inside the request.
//! 2. A worker runs the job through [`Reconciler::process`], which reads the
//!    subscription back from Stripe and writes the projection.
//! 3. [`Reconciler::reconcile`] repairs an organization whose events were
//!    missed, and is exposed as an endpoint for the day one is.
//!
//! Registering the three jobs is the whole of the wiring, beside the
//! framework's webhook deliverer:
//!
//! ```ignore
//! let reconciler = anubis::billing::Reconciler::new(pool.clone(), plans.clone(), &credentials);
//! let seats = reconciler.clone();
//! let recharger = reconciler.clone();
//! let worker = anubis::jobs::Worker::builder(pool)
//!     .register(move |job: anubis::billing::ProcessStripeEvent| {
//!         let reconciler = reconciler.clone();
//!         async move { reconciler.process(job).await }
//!     })
//!     .register(move |job: anubis::billing::SyncSeats| {
//!         let seats = seats.clone();
//!         async move { seats.sync_seats(job).await }
//!     })
//!     .register(move |job: anubis::billing::RechargeWallet| {
//!         let recharger = recharger.clone();
//!         async move { recharger.recharge_wallet(job).await }
//!     })
//!     .build();
//! ```
//!
//! # Limits
//!
//! A plan's limits are configuration until something checks them. [`Limits`]
//! is that check, and the split is Bullet Train's: a hard limit refuses the
//! creation with `409`, a soft limit lets it through and leaves the screen to
//! report it. [`SEATS`] is the one limit the framework enforces itself, at
//! invitation creation, because memberships are its own table; every other
//! limit names something only the application can count, so the application
//! calls [`Limits::check`] at its own creation choke points.
//!
//! # Per-seat pricing
//!
//! A price marked `per_seat` in `billing.yml` is bought with the
//! organization's current seat count, and [`SyncSeats`] keeps that quantity
//! current: every membership change queues one, and it tells Stripe the new
//! number on Stripe's default proration terms.
//!
//! # The free plan is the absence of a row
//!
//! Exactly one plan in `billing.yml` sells no prices, leaving aside the paid
//! plan, and that is the free plan. An organization paying for nothing is on
//! it. Nothing is written at signup, nothing is backfilled when a plan is
//! renamed, and a cancellation lands back where a new organization starts.
//! Plan resolution is therefore total: every organization is always on a plan.
//! A live plan subscription decides it; without one, an organization paying
//! for anything else, a subscription for one of its records or credit in its
//! wallet, is on the plan `paid_plan` names, when the file names one. See
//! [`limits`].
//!
//! # Stripe is the system of record for money
//!
//! The application never computes what a customer owes, never stores a card,
//! and never renders a plan-change screen: Stripe Checkout takes every
//! purchase, the Stripe Billing customer portal takes every change to a plan
//! subscription, and [`Subscriptions`] makes the changes an application makes
//! to the records it sells. What this framework keeps is the projection it has
//! to authorize from, written only from what Stripe reports, and the wallet's
//! ledger, whose credits are only ever the amounts Stripe says it received and
//! whose debits are the application's own spends and Stripe's refunds.
//!
//! # Billing disabled
//!
//! `STRIPE_SECRET_KEY` is the switch. Unset, which is the development default,
//! the read endpoint keeps answering (every organization is on the free plan,
//! which is true), the write endpoints answer `503` naming the variable, and
//! the receiver refuses events rather than believing unsigned ones.
//! `STRIPE_WEBHOOK_SECRET` is the second switch, and the receiver needs it for
//! the same reason: an event nobody signed is an event anybody could send. A
//! production deployment missing either is warned at startup by
//! [`crate::telemetry::init`].
//!
//! Limits are the exception: they are a product decision rather than a Stripe
//! one, so the free plan's limits hold whether or not Stripe is configured.

pub mod currency;
mod event;
pub mod lifecycle;
pub mod limits;
mod model;
pub mod plans;
mod routes;
pub mod stripe;
pub mod subscriptions;
mod typescript;
pub mod wallet;
mod webhook;

#[doc(inline)]
pub use crate::roles::BILLING_ROLE;
#[doc(inline)]
pub use event::StripeBillingEvent;
#[doc(inline)]
pub use lifecycle::{HANDLED_EVENTS, ProcessStripeEvent, QUEUE, Reconciler, SyncSeats};
#[doc(inline)]
pub use limits::{Limits, PlanSource, SEATS};
#[doc(inline)]
pub use model::{
    Subject, Subscription, SubscriptionItem, SubscriptionStatus, SubscriptionWithItems,
};
#[doc(inline)]
pub use plans::{Enforcement, Interval, Limit, Plan, PlanSet, Price, WalletTerms};
#[doc(inline)]
pub use routes::router;
#[doc(inline)]
pub use stripe::LineItem;
#[doc(inline)]
pub use subscriptions::{Cancellation, ItemChange, NewSubscription, Subscriptions};
#[doc(inline)]
pub use wallet::{EntryKind, RechargeWallet, Spend, Spent, Wallet, WalletEntry, Wallets};
#[doc(inline)]
pub use webhook::{WEBHOOK_PATH, WEBHOOK_SECRET_VAR, router as webhook_router};
