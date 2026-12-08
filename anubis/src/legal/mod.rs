//! Legal documents, the record of who accepted which version, and cookie consent.
//!
//! An application publishes its terms, privacy notice, cookie policy, and any
//! other documents it needs, and has to be able to prove later that a person
//! agreed to a particular version of each. The framework owns everything but
//! the words: the catalog in `config/legal.yml` ([`DocumentSet`]), the records,
//! the gate that holds a signed-in person at the door until they accept a new
//! version, and the redirects that send short addresses to the real ones. The
//! documents' text is the application's, written into its pages.
//!
//! The catalog is optional exactly as `config/billing.yml` is: an application
//! without the file has no documents, no gate, and no consent banner.
//!
//! See `docs/legal.md` for the whole design: the records, the gate and the
//! routes it leaves open, the wire shapes, and the components the frontend
//! package ships.

pub mod documents;
mod gate;
mod records;
mod routes;
mod typescript;

#[doc(inline)]
pub use documents::{CookieSettings, Document, DocumentSet, LEGAL_PATH};
pub(crate) use gate::refuse_pending_documents;
#[doc(inline)]
pub use gate::{
    Catalog, LEGAL_ACCEPTANCE_REQUIRED, LEGAL_VERSION_OUTDATED, PendingDocument, layer,
};
#[doc(inline)]
pub use records::{
    AcceptanceInput, AcceptanceSource, CookieConsentInput, CookieDecision, RecordedConsent,
};
pub(crate) use records::{record as record_acceptances, require_every_document, validate};
#[doc(inline)]
pub use routes::router;
