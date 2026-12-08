// Copyright © 2026 Jalapeno Labs

// Core
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'

// UI
import { LegalFooterLinks } from '@jalapenolabs/anubis'

// Misc
import { LegalDocuments } from '../legal.generated'
import { getLegalDocumentUrl } from '../urls'
import { useLegalLabels } from './legal/useLegalLabels'

/**
 * The footer every page carries, signed in or out.
 *
 * It always links every legal document and the cookie preferences, so a person
 * can reach the terms they agreed to, and change a cookie decision, from
 * anywhere in the application.
 */
export function SiteFooter() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const labels = useLegalLabels()

  return <footer className='border-t border-default-200'>
    {/* The same inner padding as the page column above it, which narrows on a
        phone, so the footer's text shares the page's left edge. */}
    <div className='container mx-auto flex max-w-5xl flex-wrap items-start justify-between gap-6 p-4 sm:p-6'>
      <p className='text-sm opacity-60'>{
        t('legal.footer.copyright', { year: new Date().getFullYear(), app: t('app.title') })
      }</p>
      <LegalFooterLinks
        documents={LegalDocuments}
        labels={labels.footer}
        hrefFor={(document) => getLegalDocumentUrl(document.slug)}
        onNavigate={(href) => navigate(href)}
      />
    </div>
  </footer>
}
