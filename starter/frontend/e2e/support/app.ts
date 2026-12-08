// Copyright © 2026 Jalapeno Labs

import type { Page, Response } from '@playwright/test'

// Core
import { expect } from '@playwright/test'
import { randomUUID } from 'node:crypto'

// Misc
import { UrlTree } from '../../src/urls'
// Node runs these specs as real ES modules, where a JSON import carries an
// attribute. The application's own imports go through Vite, which does not.
import enUS from '../../src/locales/en-US.json' with { type: 'json' }
import creativeConceptsEnUS from '../../src/locales/models/creativeConcepts.en-US.json' with { type: 'json' }
import tangibleThingsEnUS from '../../src/locales/models/tangibleThings.en-US.json' with { type: 'json' }

/**
 * Every string the application renders, merged the way `i18n.ts` merges them.
 *
 * Specs address the interface by its accessible role and its visible text, and
 * that text is translated, so the locale files are where the text has to come
 * from. Reading it here means a renamed button breaks the spec at the locale
 * key rather than silently failing to find a stale literal.
 */
export const strings = {
  ...enUS,
  ...creativeConceptsEnUS,
  ...tangibleThingsEnUS,
}

/** The password every account this suite creates signs in with. */
const PASSWORD = 'e2e-password-9d41'

export type Account = {
  email: string
  password: string
}

/**
 * An address no other run will use.
 *
 * The suite drives the development database rather than a database of its own,
 * so runs accumulate rather than reset, and the only thing keeping them out of
 * each other's way is that no two ever claim the same account. This mirrors the
 * `it-<uuid>@example.com` convention the Rust narratives use.
 */
export function uniqueEmail(purpose: string): string {
  return `e2e-${purpose}-${randomUUID()}@example.com`
}

/**
 * Registers a fresh account and leaves the browser on the dashboard.
 *
 * Registration signs the new user straight in, so this is also how a spec that
 * needs a session gets one. It also waits for the realtime stream the
 * notification bell opens, so every spec proves the browser's stream connects:
 * the session cookie, the client's request, and the dev server's proxy, which
 * no component test exercises.
 */
export async function signUp(page: Page, purpose: string): Promise<Account> {
  const account: Account = {
    email: uniqueEmail(purpose),
    password: PASSWORD,
  }

  await page.goto(UrlTree.signUp)
  await answerCookieBanner(page)
  await fillCredentials(page, account)
  // The terms and the privacy notice are agreed to the way a person does it.
  await page.getByRole('switch').check()
  const registration = page.waitForResponse(byPath('/auth/register'))
  // Registered before the click, because the bell mounts with the dashboard
  // and opens its stream as soon as the signed-in user is known.
  const stream = page.waitForResponse(byPath('/realtime'))
  await page.getByRole('button', { name: strings.auth.signUp.action }).click()
  expectAuthAccepted(await registration)
  await expectDashboard(page)
  await expectEventStream(await stream)

  return account
}

/**
 * Answers the cookie banner the way a visitor would, so it covers nothing a
 * spec goes on to press.
 *
 * Every spec starts in a fresh browser, so the banner asks every time.
 * Rejecting is the answer that loads nothing optional, and it persists for
 * the rest of the spec.
 */
export async function answerCookieBanner(page: Page): Promise<void> {
  const banner = page.getByRole('region', { name: strings.legal.cookies.region })
  await expect(banner).toBeVisible()
  await banner.getByRole('button', { name: strings.legal.cookies.rejectAll }).click()
  await expect(banner).toBeHidden()
}

/**
 * Fails with what came back when the realtime stream did not open.
 *
 * A stream that never opens costs nothing visible on any page, since every
 * view still loads over REST, which is exactly why it has to be asserted.
 */
async function expectEventStream(response: Response): Promise<void> {
  const contentType = await response.headerValue('content-type')
  expect(
    { status: response.status(), contentType },
    'the realtime stream must open as an event stream',
  ).toEqual({ status: 200, contentType: 'text/event-stream' })
}

/** Signs `account` in from the sign-in page the browser is already on. */
export async function signIn(page: Page, account: Account): Promise<void> {
  await fillCredentials(page, account)
  const login = page.waitForResponse(byPath('/auth/login'))
  // Exactly, because the page also offers "Sign in with a passkey".
  await page.getByRole('button', { name: strings.auth.signIn.action, exact: true }).click()
  expectAuthAccepted(await login)
}

/** Matches the response to `path`, whatever origin the run is driving. */
function byPath(path: string) {
  return (response: Response) => new URL(response.url()).pathname === path
}

/**
 * Fails with the reason when the backend refuses an auth request.
 *
 * Every spec starts by signing up and one of them signs back in, so a refusal
 * leaves the browser on the form it submitted and every assertion after it
 * times out against a screen that was never going to render. Read on its own,
 * that failure says only that a heading is missing, which is the least useful
 * true thing the suite could report.
 *
 * The rate limiter is the refusal that actually happens. The suite registers
 * an account per spec, the limiter budgets registrations per client address,
 * and a stack that enforces it therefore runs out partway through a few
 * consecutive runs, which reads as a spec that passed twice and then failed
 * for no reason.
 */
function expectAuthAccepted(response: Response): void {
  if (response.ok()) {
    return
  }

  const { pathname } = new URL(response.url())
  if (response.status() === 429) {
    throw new Error(
      `${pathname} answered 429 Too Many Requests.\n`
      + 'This suite spends auth budgets no person reaches: it registers an account per spec, and\n'
      + 'the limiter counts registrations per client address, so a stack that enforces it runs out\n'
      + 'after a few consecutive runs.\n'
      + 'Start the backend with RATE_LIMIT_DISABLED=true, which is what `yarn e2e` and CI do.',
    )
  }

  throw new Error(`${pathname} answered ${response.status()}, so the account never signed in.`)
}

/**
 * Fills the email and password pair the auth pages share.
 *
 * Both names are matched exactly: "Email" is a prefix of the button offering an
 * emailed code, and an accessible name matches on substring by default.
 */
async function fillCredentials(page: Page, account: Account): Promise<void> {
  await page.getByLabel(strings.common.email, { exact: true }).fill(account.email)
  await page.getByLabel(strings.common.password, { exact: true }).fill(account.password)
}

/** Waits for the signed-in dashboard, which is where a new session lands. */
export async function expectDashboard(page: Page): Promise<void> {
  await expect(page.getByRole('heading', { name: strings.dashboard.welcomeTitle }))
    .toBeVisible()
}

/**
 * The form carrying `submitLabel`, of the several a page can render.
 *
 * A show page holds its own edit form and its children's create form, and every
 * one of them labels a field "Name". Forms have no accessible name to address
 * them by, so the submit button names the form: it is the one control on it
 * that says what the form is for.
 */
export function formWithSubmit(page: Page, submitLabel: string) {
  return page.locator('form').filter({
    has: page.getByRole('button', { name: submitLabel }),
  })
}
