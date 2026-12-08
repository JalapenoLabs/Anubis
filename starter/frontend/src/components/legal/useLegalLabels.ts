// Copyright © 2026 Jalapeno Labs

import type {
  CookieBannerLabels,
  CookieCategoryCopy,
  CookiePreferencesLabels,
  LegalAcceptanceModalLabels,
  LegalDirectoryLabels,
  LegalDocumentLayoutLabels,
  LegalFooterLinksLabels,
} from '@jalapenolabs/anubis'

// Core
import { useTranslation } from 'react-i18next'
import { formatLegalDate } from '@jalapenolabs/anubis'

// Misc
import { CookieCategories } from '../../legal.generated'

/**
 * Every legal component's strings, translated.
 *
 * The package's components speak English unless given labels, so the shell
 * builds them here once from the locale files and passes the object each one
 * needs. A category's name and description are looked up by its key, which is
 * how configuration stays out of the locale files.
 */
export function useLegalLabels() {
  const { t, i18n } = useTranslation()
  const app = t('app.title')

  const layout: LegalDocumentLayoutLabels = {
    eyebrow: t('legal.eyebrow'),
    navigation: t('legal.navigation'),
    lastUpdated: (date) => t('legal.lastUpdated', { date }),
    backToTop: t('legal.backToTop'),
  }

  const directory: LegalDirectoryLabels = {
    eyebrow: t('legal.eyebrow'),
    title: t('legal.directory.title'),
    intro: t('legal.directory.intro', { app }),
    lastUpdated: (date) => t('legal.lastUpdated', { date }),
  }

  const footer: LegalFooterLinksLabels = {
    heading: t('legal.footer.heading'),
    cookiePreferences: t('legal.footer.cookiePreferences'),
  }

  const banner: CookieBannerLabels = {
    message: t('legal.cookies.message', { app }),
    policyLink: t('legal.cookies.policyLink'),
    acceptAll: t('legal.cookies.acceptAll'),
    rejectAll: t('legal.cookies.rejectAll'),
    managePreferences: t('legal.cookies.managePreferences'),
    region: t('legal.cookies.region'),
  }

  const preferences: CookiePreferencesLabels = {
    title: t('legal.cookies.preferencesTitle'),
    necessary: {
      name: t('legal.cookies.necessary.name'),
      description: t('legal.cookies.necessary.description'),
    },
    save: t('legal.cookies.save'),
    cancel: t('common.cancel'),
  }

  const categories: Record<string, CookieCategoryCopy> = {}
  for (const category of CookieCategories) {
    categories[category] = {
      name: t(`legal.cookies.categories.${category}.name`),
      description: t(`legal.cookies.categories.${category}.description`),
    }
  }

  const acceptance: LegalAcceptanceModalLabels = {
    title: t('legal.acceptance.title'),
    body: (titles) => {
      const named = titles.map((title) => t('legal.acceptance.documentName', { title }))
      const listed = new Intl.ListFormat(i18n.language, { type: 'conjunction' }).format(named)
      const documents = `${listed.charAt(0).toLocaleUpperCase(i18n.language)}${listed.slice(1)}`
      if (titles.length === 2) {
        return t('legal.acceptance.bodyBoth', { documents })
      }
      return t('legal.acceptance.body', { documents, count: titles.length })
    },
    accept: (count) => {
      if (count === 2) {
        return t('legal.acceptance.acceptBoth')
      }
      return t('legal.acceptance.accept', { count })
    },
    signOut: t('common.signOut'),
    outdated: t('legal.acceptance.outdated'),
    failed: t('legal.acceptance.failed'),
  }

  return {
    formatDate: (version: string) => formatLegalDate(version, i18n.language),
    layout,
    directory,
    footer,
    banner,
    preferences,
    categories,
    acceptance,
  } as const
}
