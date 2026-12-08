// Copyright © 2026 Jalapeno Labs

import type { LegalDocumentKey } from '../../legal.generated'
import type { ComponentType } from 'react'

// Core
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import { Navigate, useNavigate, useParams } from 'react-router'

// UI
import { LegalDocumentLayout } from '@jalapenolabs/anubis'
import { PublicLayout } from '../../components/PublicLayout'
import { CookiePolicy } from './documents/CookiePolicy'
import { PrivacyNotice } from './documents/PrivacyNotice'
import { TermsAndConditions } from './documents/TermsAndConditions'

// Misc
import { useLegalLabels } from '../../components/legal/useLegalLabels'
import { LegalDocuments, findLegalDocument } from '../../legal.generated'
import { UrlTree, getLegalDocumentUrl } from '../../urls'

/**
 * Each document's text, by its key in `config/legal.yml`.
 *
 * Typed against the generated catalog, so a document added to the file and
 * not written here fails to compile rather than rendering an empty page.
 */
const DOCUMENT_BODIES = {
  terms_and_conditions: TermsAndConditions,
  privacy_notice: PrivacyNotice,
  cookie_policy: CookiePolicy,
} as const satisfies Record<LegalDocumentKey, ComponentType>

/**
 * `/legal/:slug`: one document, public to everyone.
 *
 * An alias redirects to the document's real address, and an address that
 * names no document goes to the directory. The server answers both with a 308
 * in production; this covers development, where Vite serves the page.
 */
export function LegalDocumentPage() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const labels = useLegalLabels()
  const params = useParams()
  const legalDocument = findLegalDocument(params.slug ?? '')

  // The tab names the document while it is open, and goes back on leaving.
  useEffect(() => {
    const previous = document.title
    if (legalDocument) {
      document.title = `${legalDocument.title} | ${t('app.title')}`
    }
    return () => {
      document.title = previous
    }
  }, [ legalDocument, t ])

  if (!legalDocument) {
    console.debug('No legal document is published at this address; showing the directory', params.slug)
    return <Navigate to={UrlTree.legal} replace />
  }
  if (legalDocument.slug !== params.slug) {
    return <Navigate to={getLegalDocumentUrl(legalDocument.slug)} replace />
  }

  const Body = DOCUMENT_BODIES[legalDocument.key]

  return <PublicLayout>
    <LegalDocumentLayout
      documents={LegalDocuments}
      documentKey={legalDocument.key}
      labels={labels.layout}
      formatDate={labels.formatDate}
      hrefFor={(entry) => getLegalDocumentUrl(entry.slug)}
      directoryHref={UrlTree.legal}
      onNavigate={(href) => navigate(href)}
    >
      <Body />
    </LegalDocumentLayout>
  </PublicLayout>
}
