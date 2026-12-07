//! `anubis secret`: mint the value `ANUBIS_SECRET_KEY` expects, and rotate it.
//!
//! `generate` prints the key alone on stdout, so `ANUBIS_SECRET_KEY="$(anubis
//! secret generate)"` captures it cleanly; the guidance goes to stderr, where
//! a human reads it and a pipe does not. `rotate` seals every stored secret
//! again under the current key, which is the middle step of a rotation; see
//! `docs/credentials.md`.

use std::process::ExitCode;

use anubis::auth::secret_box::SecretKey;
use anubis::config::AppConfig;
use anubis::credentials::reseal_all;
use diesel_async::{AsyncConnection, AsyncPgConnection};

use super::fail;

/// Prints a fresh 32-byte key as base64, plus one line of guidance.
pub(crate) fn generate() -> ExitCode {
    println!("{}", SecretKey::generate().to_base64());
    eprintln!(
        "Set this as ANUBIS_SECRET_KEY, with the key it replaces as ANUBIS_PREVIOUS_SECRET_KEY, \
         then run `anubis secret rotate`. See docs/credentials.md before replacing a live one."
    );
    ExitCode::SUCCESS
}

/// Seals every value the previous key opens again under the current one.
///
/// Reads the same variables the application does, so it runs with the
/// deployment's own environment: `DATABASE_URL`, `ANUBIS_SECRET_KEY` (the new
/// key), and `ANUBIS_PREVIOUS_SECRET_KEY` (the one it replaces). Fails while
/// a value neither key opens is left, listing them, because each of those has
/// to be set again by whoever owns it.
pub(crate) fn rotate() -> ExitCode {
    let config = match AppConfig::from_env() {
        Ok(config) => config,
        Err(error) => return fail(error.message()),
    };
    let Some(database) = config.database.as_ref() else {
        return fail("DATABASE_URL is unset: name the database whose secrets to reseal");
    };
    if !config.secret_key.has_previous() {
        return fail(
            "ANUBIS_PREVIOUS_SECRET_KEY is unset: set it to the key ANUBIS_SECRET_KEY replaced, \
             so what that key sealed can be opened and sealed again",
        );
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&format!("failed to start an async runtime: {error}")),
    };
    let resealed = runtime.block_on(async {
        let mut connection = AsyncPgConnection::establish(database.url())
            .await
            .map_err(|error| format!("failed to reach the database: {error}"))?;
        reseal_all(&mut connection, &config.secret_key)
            .await
            .map_err(|error| format!("failed to reseal: {error}"))
    });
    let resealed = match resealed {
        Ok(resealed) => resealed,
        Err(reason) => return fail(&reason),
    };

    println!(
        "Sealed {} value(s) again under ANUBIS_SECRET_KEY; {} already were.",
        resealed.resealed, resealed.current
    );
    if !resealed.unreadable.is_empty() {
        eprintln!("Neither key opens these, so each has to be set again by whoever owns it:");
        for place in &resealed.unreadable {
            eprintln!("  {place}");
        }
        return ExitCode::FAILURE;
    }

    eprintln!(
        "Nothing is left on the previous key. Remove ANUBIS_PREVIOUS_SECRET_KEY from the \
         environment and redeploy."
    );
    ExitCode::SUCCESS
}
