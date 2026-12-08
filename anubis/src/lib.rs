//! A Rust-first SaaS framework modeled on Bullet Train's developer experience.
//!
//! Anubis provides the plumbing that is the same in every SaaS product: teams-first
//! multi-tenancy, roles and permissions, authentication, a versioned REST API, and a
//! full-stack code generator. Applications are stamped from the starter template with
//! `anubis new` and grown with `anubis scaffold`.
//!
//! This crate is both the framework library and the `anubis` CLI binary. The library
//! surface grows milestone by milestone; the roadmap lives in the repository's
//! `docs/architecture.md`.

pub mod api;
pub mod audit;
pub mod auth;
pub mod billing;
pub mod chat;
pub mod config;
pub mod credentials;
pub mod db;
pub mod eject;
pub mod guard;
pub mod http;
pub mod images;
pub mod jobs;
pub mod legal;
pub mod mail;
pub mod manifest;
pub mod mcp;
pub mod notifications;
pub mod oauth_server;
pub mod platform;
pub mod rate_limit;
pub mod realtime;
mod redis_connection;
pub mod reporting;
pub mod roles;
pub mod scaffold;
pub mod schema;
pub mod server;
pub mod spa;
pub mod staff_channels;
pub mod telemetry;
pub mod tenancy;
pub mod upgrade;
pub mod webhooks;

/// The version of the Anubis framework, matching the crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_semver_shaped() {
        let mut parts = VERSION.split('.');
        let count = parts.clone().count();
        assert_eq!(count, 3, "expected MAJOR.MINOR.PATCH, got {VERSION}");
        assert!(
            parts.all(|part| part.parse::<u64>().is_ok()),
            "expected numeric semver components, got {VERSION}"
        );
    }
}
