# Legal documents and consent

An application publishes legal documents (terms, a privacy notice, a cookie policy, and whatever else it needs), asks people to agree to them, and must be able to prove later that they did. The framework owns everything but the words: the catalog in configuration, the records of who agreed to which version and when, the gate that holds a signed-in person at the door until they agree to a new version, the cookie consent banner, and the page layout the documents are read in. An application writes each document's text and nothing else.

The design follows one argument. People who later say "I never agreed to that" lose when the record shows an explicit, timestamped, versioned act, and win when it shows a pre-ticked box or a sentence in a footer. So every agreement is a separate row naming one document and one version, written when the person acted, with the address and browser the request came from, and nothing in the framework ever updates or deletes one.

## The module

- `config/legal.yml`, compiled to a typed `DocumentSet` and validated at boot exactly as `billing.yml` is, and optional exactly as `billing.yml` is: an application without the file has no documents, no gate, and no banner.
- `anubis legal generate-ts`, rendering the catalog into `legal.generated.ts` for the frontend, drift-gated in CI like the other generators.
- Two append-only tables, `legal_document_acceptances` and `cookie_consents`, and a projection on `users` the gate reads for free.
- The gate: `403` with the code `legal_acceptance_required` on every session-authenticated route until the person has accepted the current version of every document that requires acceptance.
- Two session endpoints under `/account/legal`, acceptance carried by `POST /auth/register`, and the pending documents on `GET /auth/me`.
- Permanent redirects from short and misspelled addresses, `robots.txt`, and `sitemap.xml`, served by the SPA layer.
- React components in `@jalapenolabs/anubis`: the document page, the directory, the footer links, the cookie banner and its preferences, the sign-up switch, and the acceptance modal.

## config/legal.yml

```yaml
documents:
  - key: terms_and_conditions
    title: Terms and Conditions
    slug: terms-and-conditions
    aliases: [tos, terms, terms-of-service, terms-of-use, terms-and-condition]
    summary: The agreement that governs your access to and use of our services.
    version: 2026-12-07T21:05:00Z
    requires_acceptance: true
  - key: privacy_notice
    title: Privacy Notice
    slug: privacy-notice
    aliases: [privacy, privacy-policy, privacy-policies, privacy-statement]
    summary: How and why we collect, use, and share your personal information.
    version: 2026-12-07T21:05:00Z
    requires_acceptance: true
  - key: cookie_policy
    title: Cookie Policy
    slug: cookie-policy
    aliases: [cookies, cookie, cookie-policies, cookies-policy]
    summary: How we use cookies and similar technologies, and how you can control them.
    version: 2026-12-07T21:05:00Z

cookies:
  policy: cookie_policy
  categories: [functional, analytics, marketing]
```

File order is presentation order: the badge navigation, the directory and the footer list the documents as the file does.

**A document's version is the instant it was published**, an RFC 3339 timestamp in UTC. It is what an acceptance records and what the gate compares, so publishing a new text means two edits: the page that renders it, and this `version`. Versions are compared as instants, never as strings, so `2026-12-07T21:05:00Z` and `2026-12-07T21:05:00.000Z` are the same version.

**`requires_acceptance`** puts a document behind the gate and the sign-up switch. The terms and the privacy notice carry it; the cookie policy does not, because the banner is how it is agreed to, and a policy that only describes conduct (an acceptable use policy incorporated into the terms) does not either.

**`cookies`** is optional. `policy` names the document whose version a cookie decision records, and `categories` lists the consent categories the site uses beyond the strictly necessary ones, which are always on and never listed. The names people read are translated in the application, keyed by category, because they are interface copy rather than configuration.

**Keep the brand out of the file.** `anubis new` renames an application's title, not its configuration, so a summary naming the product would still name Anubis after a stamp. Write "our services".

`anubis::legal::DocumentSet::from_yaml` rejects, with a message naming the entry:

- malformed YAML, unknown fields, or an empty document list;
- a key that is not lowercase letters, digits, and underscores, or a key used twice;
- an empty title or summary, a title over 80 characters, or a summary over 100, since the summary is the one line the directory shows;
- a slug or alias that is not lowercase letters, digits, and hyphens, or an address claimed twice across slugs and aliases;
- an alias that falls under one of the framework's reserved prefixes;
- a version that is not an RFC 3339 timestamp;
- a cookie policy naming no document, or a category key that is malformed, repeated, or `necessary`.

## The records

### legal_document_acceptances

| Column | What it holds |
|---|---|
| `user_id` | The person. A deleted account nulls it and leaves the row |
| `email` | Their address when they accepted, copied so the row still reads after the account is gone |
| `document` | The document's key |
| `document_version` | The version accepted |
| `source` | How it was given: `sign_up` with the registration, or `prompt` from the acceptance modal |
| `accepted_at` | When they acted, by the browser's clock |
| `ip_address`, `user_agent` | Where the request came from, as the [audit log](audit.md#where-an-act-came-from) resolves it |
| `created_at` | When the server recorded it, by the database's clock |

One row per document per version, never one row for "the legal stuff": the terms and the privacy notice change on their own schedules, and each acceptance has to say exactly which text it was.

**Both clocks are kept.** `accepted_at` is the moment the person clicked, which is the fact a dispute turns on, but it comes from a browser and proves nothing alone. `created_at` is the database's own clock and is the trustworthy one. Read together they say what happened and bound when.

**The rows outlive the account.** Deleting an account nulls `user_id` and leaves the copied email standing, exactly as the audit log keeps `actor_name`, because the evidence is most needed after the relationship has ended. An application whose privacy notice promises otherwise deletes them in its own account-deletion hook.

**The name leaves `legal_acceptances` to the application.** An application that recorded consent before adopting this module is likely to own a `legal_acceptances` table already, and a framework migration creating one under the same name would stop its boot. Migration `000042` renames a `legal_acceptances` only when it has this table's shape (`email`, `document_version` and `source`, with no `legal_document_acceptances` beside it), along with the index and constraints named after it, so an application's own table of that name is never touched. An application moving its own records onto this module copies them in with a migration of its own, and the evidence an account already gave is never lost to the move.

### cookie_consents

| Column | What it holds |
|---|---|
| `user_id`, `email` | The person, kept the same way |
| `decision` | `accept_all`, `reject_all`, or `custom` |
| `categories` | One boolean per configured category, as a JSON object |
| `policy_version` | The cookie policy version the banner was showing |
| `decided_at` | When they chose, by the browser's clock |
| `ip_address`, `user_agent`, `created_at` | As above |

A visitor chooses before they have an account, so the decision lives in the browser first, with the moment it was made. The first time the browser has a session, it sends that stored decision here, which ties the choice to the account retroactively; every later change while signed in is sent at once. The browser remembers which account it recorded the decision for, so a second person signing in on the same browser has it recorded against theirs too.

### The projection on users

`users.accepted_legal_versions` is a JSON object from document key to the newest version the person accepted. It is written in the same transaction as the acceptance rows and read by the gate. The gate runs on every authenticated request, and the session lookup already loads the user row, so reading the projection costs nothing where a query against `legal_document_acceptances` would cost one per request. The rows remain the evidence; the projection is only the answer to "is anything pending".

## The gate

`anubis::legal::layer(documents)` puts the catalog on every request, and `CurrentUser`, the extractor every authenticated handler and guard takes, refuses an account with a pending document:

```json
{ "message": "Accept the updated terms before you continue.", "code": "legal_acceptance_required" }
```

with `403`, beside the temporary-password check it mirrors. The layer is the switch: an application that does not mount it has no gate. Because the check lives in the extractor, it covers the guards, the realtime stream, a connected client's tool calls, and every application route written after today, with nothing to remember per route.

A document is **pending** for a person when it requires acceptance and the projection holds no version at or after its current one.

Some routes have to stay open to an account the gate holds, or the person could neither agree nor leave. They take `SignedIn`, which reads the session without either check:

- `GET /auth/me`, which is how the browser learns what is pending;
- `POST /auth/logout` and `POST /auth/change-password`;
- `POST /account/legal/acceptances` and `POST /account/legal/cookie-consents`;
- `DELETE /auth/account`, so someone who will not accept new terms can still close their account. It still refuses a temporary password.

The temporary-password gate and this one cannot hold each other: each is lifted by a route the other leaves open.

Accounts created without a sign-up form (a first sign-in with Google, an operator invitation, the seeded initial administrator) have accepted nothing, so their first authenticated request meets the gate, and the modal collects the acceptance before anything else.

## The API

| Route | Takes | Answers |
|---|---|---|
| `GET /auth/me` | | The user, with `pending_legal_documents` |
| `POST /auth/register` | `legal_acceptances` beside the email and password | `201`, or `400` with `legal_acceptance_required` when a required document is missing, `409` with `legal_version_outdated` when a version is not current |
| `POST /account/legal/acceptances` | `{ "acceptances": [...] }` | `200` with the documents still pending |
| `POST /account/legal/cookie-consents` | The stored decision | `201` with the row's id and `created_at` |

An acceptance names one document and the version the person was shown:

```json
{ "document": "terms_and_conditions", "version": "2026-12-07T21:05:00Z", "accepted_at": "2026-12-08T16:41:09.512Z" }
```

A pending document reads:

```json
{ "key": "privacy_notice", "title": "Privacy Notice", "slug": "privacy-notice", "version": "2026-12-07T21:05:00Z" }
```

A cookie decision:

```json
{
  "decision": "custom",
  "categories": { "functional": true, "analytics": true, "marketing": false },
  "policy_version": "2026-12-07T21:05:00Z",
  "decided_at": "2026-12-08T16:40:51.003Z"
}
```

**A version that is not current is refused, never recorded.** A browser that opened before a deploy can still be showing yesterday's text; recording its acceptance against today's version would claim the person agreed to words they never saw. It answers `409` with `legal_version_outdated`, and the browser reloads the catalog.

A document key the catalog does not hold answers `400`. A category the catalog does not list answers `400`; a listed category the browser left out is recorded as `false`.

`POST /auth/register` requires an acceptance of every document that requires one whenever the catalog is mounted, and writes the rows in the transaction that creates the account, so no account exists without its evidence.

## The website

### Pages and addresses

`/legal` lists the documents and `/legal/<slug>` shows one. Every address a reader lands on is the full slug; the short and misspelled ones redirect to it.

With `SPA_DIR` set, `anubis::spa::Assets::legal(&documents, &app_url)` answers them on the server with permanent `308` redirects, so search engines and pasted links see the real address:

- `/legal/<alias>` and `/<alias>` go to `/legal/<slug>`;
- `/<slug>` goes to `/legal/<slug>`;
- `/legals` and `/policies` go to `/legal`.

The application's router repeats the same redirects for development, where Vite serves the browser. An unknown `/legal/<anything>` goes to `/legal`.

The same call serves `robots.txt`, allowing everything and naming the sitemap, and `sitemap.xml`, listing the root, `/legal`, and every document with its version as `lastmod`. A file the build ships under either name wins, so an application with more public pages writes its own.

### The components

Every component takes its strings as `labels` with English defaults and its navigation as `hrefFor` and `onNavigate`, because the package imports neither i18next nor a router, and every link is a real anchor so it can be opened in a new tab.

| Component | What it is |
|---|---|
| `LegalDocumentLayout` | A document page: a "Legal" eyebrow linking to the directory, the title, the "Last updated" line, pill badges linking every document with the current one filled, the application's text as children, and a back-to-top link. One column, `48rem` wide, which is the exception to full-width pages because a legal document is long reading |
| `LegalDirectory` | The `/legal` page: each document's title, last-updated date, and summary |
| `LegalFooterLinks` | Every document by its full title, and a "Cookie preferences" button |
| `CookieConsentProvider` | The decision, stored in `localStorage` with the moment it was made, sent to the server when a session exists, and readable with `useCookieConsent().allows(category)` |
| `CookieBanner` | "Accept all", "Reject all", and "Manage preferences", shown until a decision exists for the current cookie policy |
| `CookiePreferencesModal` | One switch per category, the strictly necessary ones on and fixed |
| `LegalAgreementSwitch` | The sign-up switch, off by default, whose label links open their documents without flipping it |
| `LegalAcceptanceModal` | The gate's modal. It opens whenever the current user has pending documents, offers "Sign out" and "I accept", and cannot be dismissed. Accepting also asks the realtime stream again, which the gate refused while it held the account. Keep it off the `/legal` pages: its links open them, and they must stay readable |

**Nothing non-essential loads before consent.** The banner is only half of cookie consent; the other half is that analytics and advertising scripts load from `useCookieConsent().allows(...)`, so a visitor who rejects them never runs them. When the browser sends Global Privacy Control, marketing starts off.

A `403` with `legal_acceptance_required` can arrive on any request. `legalAcceptanceHook()` is a ky `afterResponse` hook that refreshes the current user when one does, which opens the modal; an application adds it to every ky client it builds.

### The document text

Each document's text is written into the page as markup by hand: sections, headings with ids, lists, tables, and every address and email as a link. The framework never renders Markdown, because the page is the legal record: it must show exactly the text that was reviewed, and no library upgrade should be able to change it.

The words are the application's. The starter ships a placeholder per document; replace each one, and set its `version`, before the application serves anyone.

## Adding it to an existing application

`anubis new` stamps all of this, and `anubis upgrade` never edits files an application already owns, so an application stamped before it arrived adds it by hand:

1. Write `config/legal.yml`, embed it in `backend/src/lib.rs` (`pub const LEGAL_YML: &str = include_str!("../../config/legal.yml");`), and load it in `main.rs` with `DocumentSet::from_yaml(LEGAL_YML).expect(...)`.
2. Mount the routes and the gate: `.nest("/account", anubis::legal::router(pool.clone()))` beside the notification inbox, and `.layer(anubis::legal::layer(documents.clone()))` over the whole router, beside `anubis::guard::layer`.
3. Serve the addresses: `.legal(&documents, &config.app_url)` on `anubis::spa::Assets`.
4. Send acceptances from sign-up: `LegalAgreementSwitch` on the form, `buildLegalAcceptances` when it turns on, and `legalAcceptances` in `register`. Update any test helper that registers accounts, since a sign-up without them is refused.
5. Generate the catalog with `anubis legal generate-ts`, and add the drift check to the application's CI.
6. In the frontend: `CookieConsentProvider` under `AnubisProvider` in `main.tsx`; the banner, the preferences, and the acceptance modal mounted beside the routes; `legalAcceptanceHook()` in the hooks of every ky client; public `/legal` and `/legal/:slug` routes with a page per document; and `LegalFooterLinks` in every layout's footer. The starter's `src/components/legal/` and `src/pages/legal/` are the reference.

Accounts that exist before the gate is switched on have accepted nothing, so each meets the acceptance modal on its next request.

## The catalog in the frontend

```sh
anubis legal generate-ts --file config/legal.yml --out frontend/src/legal.generated.ts
```

The fifth generator, beside roles, plans, and the two clients, under the same discipline: deterministic output in house style, committed by the application, regenerated in CI and compared with `git diff --exit-code`. It emits `LegalDocumentKey`, `LegalDocument`, the `LegalDocuments` table, `CookieCategoryKey`, the `CookieCategories` list, `COOKIE_POLICY_KEY`, and `findLegalDocument`, which matches a slug or an alias.

## Testing

- `anubis/tests/legal_flow.rs` holds the backend: registration with and without acceptances, the gate across a guard and an application route, the routes that stay open, accepting, a stale version, a new version gating again, cookie consent with its origin, and an account created without a form meeting the gate.
- The package's component tests cover the banner's storage and consent checks, the modal, the sign-up switch's links, and the document layout's navigation.
- The starter's tests cover sign-up with the switch and the alias redirects.

## What this deliberately leaves out

- **The documents' words.** They are the application's, and a lawyer's.
- **Translated documents.** The page chrome is translated; a document's text is one language, because a translated legal text is a separate document that needs its own review.
- **A consent log for visitors who never sign up.** Their decision lives in their browser. Recording anonymous decisions server-side means a visitor identifier and a table of strangers, which is a privacy cost the framework does not impose by default.
- **Acceptance at checkout and affiliate enrollment.** Those flows belong to the application; `requires_acceptance` and the acceptance rows serve them when it builds them.
