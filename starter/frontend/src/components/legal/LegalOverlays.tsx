// Copyright © 2026 Jalapeno Labs

// Core
import { useNavigate } from 'react-router'

// UI
import { CookieBanner, CookiePreferencesModal, LegalAcceptanceModal } from '@jalapenolabs/anubis'

// Misc
import { COOKIE_POLICY_KEY, LegalDocuments } from '../../legal.generated'
import { UrlTree, getLegalDocumentUrl } from '../../urls'
import { useLegalLabels } from './useLegalLabels'

/**
 * What floats over every page: the cookie banner and its preferences, and the
 * modal that holds the app until new legal documents are accepted.
 *
 * Mounted once beside the routes, so it appears on every page, the public and
 * the auth pages included, without any page asking for it.
 */
export function LegalOverlays() {
  const navigate = useNavigate()
  const labels = useLegalLabels()
  const cookiePolicy = LegalDocuments.find((document) => document.key === COOKIE_POLICY_KEY)

  return <>
    { cookiePolicy
      ? <CookieBanner
        labels={labels.banner}
        policyHref={getLegalDocumentUrl(cookiePolicy.slug)}
        onNavigate={(href) => navigate(href)}
      />
      : null
    }
    <CookiePreferencesModal
      labels={labels.preferences}
      categories={labels.categories}
    />
    <LegalAcceptanceModal
      labels={labels.acceptance}
      hrefFor={(document) => getLegalDocumentUrl(document.slug)}
      onSignedOut={() => navigate(UrlTree.signIn)}
    />
  </>
}
