// Copyright © 2026 Jalapeno Labs

// Core
import { expect, test } from '@playwright/test'

// Misc
import { COOKIE_POLICY_KEY, LegalDocuments } from '../src/legal.generated'
import { UrlTree } from '../src/urls'
import { answerCookieBanner, strings } from './support/app'

test('a visitor reads the legal documents, and the cookie banner asks once', async ({ page }) => {
  await page.goto(UrlTree.legal)

  await expect(page.getByRole('heading', { level: 1, name: strings.legal.directory.title })).toBeVisible()
  await answerCookieBanner(page)

  // A short address lands on the document's full one.
  await page.goto('/tos')
  await expect(page).toHaveURL(/\/legal\/terms-and-conditions$/)
  await expect(page.getByRole('heading', { level: 1, name: 'Terms and Conditions' })).toBeVisible()

  // The badges move between documents.
  const cookiePolicy = LegalDocuments.find((document) => document.key === COOKIE_POLICY_KEY)
  expect(cookiePolicy).toBeDefined()
  await page
    .getByRole('navigation', { name: strings.legal.navigation })
    .getByRole('link', { name: cookiePolicy?.title })
    .click()
  await expect(page.getByRole('heading', { level: 1, name: cookiePolicy?.title })).toBeVisible()

  // The decision persists: a reload does not ask again.
  await page.reload()
  await expect(page.getByRole('region', { name: strings.legal.cookies.region })).toBeHidden()

  // And the footer reopens the preferences whenever the visitor wants them.
  await page.getByRole('button', { name: strings.legal.footer.cookiePreferences }).click()
  await expect(page.getByRole('dialog', { name: strings.legal.cookies.preferencesTitle })).toBeVisible()
})

test('sign-up stays closed until the person agrees to the terms', async ({ page }) => {
  await page.goto(UrlTree.signUp)
  await answerCookieBanner(page)

  await page.getByLabel(strings.common.email, { exact: true }).fill('agreement@example.com')
  await page.getByLabel(strings.common.password, { exact: true }).fill('e2e-password-9d41')
  const createAccount = page.getByRole('button', { name: strings.auth.signUp.action })
  await expect(createAccount).toBeDisabled()

  await page.getByRole('switch').check()
  await expect(createAccount).toBeEnabled()
})
