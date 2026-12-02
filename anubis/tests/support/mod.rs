//! Shared plumbing for the adversarial and concurrency suites.
//!
//! Three pieces, and the split is the point: [`TestDatabase`] owns a Postgres
//! database of the test's own, [`Harness`] owns the composed application that
//! runs against it, and [`SoftAuthenticator`] is the software passkey the
//! ceremony suite signs with. A suite takes the parts its story needs: the
//! migration race takes a database and no application, and the passkey
//! ceremony takes a database and an authenticator and composes the one router
//! it drives.
//!
//! Older narratives in this directory share one database and stay out of each
//! other's way by generating random emails, which is enough for a linear story
//! about rows it just wrote. These suites count rows, race writers, and assert
//! on totals, so they take a database each. [`TestDatabase`] documents the
//! adoption path for the rest.

// Each suite compiles this module and uses the part its own story needs, so an
// unused helper here is expected rather than dead.
#![allow(
    dead_code,
    unused_imports,
    reason = "shared by several test binaries, each using a subset"
)]

pub mod console;
mod database;
mod harness;
pub mod interaction;
pub mod machines;
pub mod oauth;
mod passkey;
pub mod stream;

pub use database::TestDatabase;
pub use harness::{
    Harness, PASSWORD, invitation_token, register, role_id, send, serve, session_token, sign_in,
};
pub use passkey::SoftAuthenticator;
