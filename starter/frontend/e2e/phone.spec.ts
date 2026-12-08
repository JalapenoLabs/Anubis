// Copyright © 2026 Jalapeno Labs

import type { Page } from '@playwright/test'

// Core
import { expect, test } from '@playwright/test'

// Misc
import { signUp, strings } from './support/app'
import { UrlTree } from '../src/urls'

type Memberships = {
  organizations: {
    id: string
    teams: { id: string }[]
  }[]
}

/**
 * How wide the page laid itself out, in CSS pixels.
 *
 * On a phone, content wider than the screen widens the layout viewport itself
 * rather than adding a scrollbar, so `innerWidth` growing past the device's
 * width is the tell as much as `scrollWidth` is. Either one past the screen
 * means the page can be dragged sideways.
 */
function laidOutWidth(page: Page): Promise<number> {
  return page.evaluate(() => Math.max(window.innerWidth, document.documentElement.scrollWidth))
}

/**
 * The phone project runs this file alone (see playwright.config.ts): the
 * collapsed navigation, and the screens a new account reaches, at a phone's
 * width.
 */
test('the page links collapse into a menu, and following one closes it', async ({ page }) => {
  await signUp(page, 'phone-menu')

  // The bar's own copies are hidden below lg, so the only way to a page is the menu.
  await expect(page.getByRole('link', { name: strings.creativeConcepts.navLink })).toHaveCount(0)

  await page.getByRole('button', { name: strings.common.openNavigation }).click()
  await page.getByRole('link', { name: strings.creativeConcepts.navLink }).click()

  await expect(page.getByRole('heading', { name: strings.creativeConcepts.title })).toBeVisible()
  await expect(page.getByRole('button', { name: strings.common.openNavigation })).toBeVisible()
})

test('a new account\'s screens fit a phone', async ({ page }) => {
  await signUp(page, 'phone-width')
  const screenWidth = page.viewportSize()?.width ?? 0

  const memberships = await page.evaluate(
    () => fetch('/tenancy/memberships').then((response) => response.json()),
  ) as Memberships
  const organization = memberships.organizations[0]
  const teamId = organization.teams[0].id

  const paths = [
    UrlTree.root,
    UrlTree.creativeConcepts,
    UrlTree.settingsProfile,
    UrlTree.settingsSecurity,
    UrlTree.teamSettings.replace(':teamId', teamId),
    UrlTree.teamDevelopers.replace(':teamId', teamId),
    UrlTree.organizationSettings.replace(':organizationId', organization.id),
  ]
  for (const path of paths) {
    await page.goto(path)
    await expect(page.getByRole('main')).toBeVisible()
    expect(await laidOutWidth(page), path).toBeLessThanOrEqual(screenWidth)
  }

  // A menu sizes itself to its longest entry, and the signed-in address is
  // the longest one a new account has.
  await page.goto(UrlTree.root)
  await page.getByRole('button', { name: strings.common.accountMenu }).click()
  await expect(page.getByRole('menu')).toBeVisible()
  expect(await laidOutWidth(page), 'the account menu').toBeLessThanOrEqual(screenWidth)
})
