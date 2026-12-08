// Copyright © 2026 Jalapeno Labs

import type { LegalCatalogDocument } from '../api/types'

// Misc
import { useOptionalCookieConsent } from './CookieConsentProvider'
import { defaultLegalHref, followLink } from './navigation'

/** The footer group's own strings; English by default. */
export type LegalFooterLinksLabels = {
  /** The group's heading, and the navigation's accessible name. */
  heading: string
  /** The button that reopens the cookie preferences. */
  cookiePreferences: string
}

type Props = {
  /** Every published document, in catalog order: `LegalDocuments` from `legal.generated.ts`. */
  documents: readonly LegalCatalogDocument[]
  labels?: Partial<LegalFooterLinksLabels>
  /** Where a document is read. Defaults to `/legal/<slug>`. */
  hrefFor?: (document: LegalCatalogDocument) => string
  /** Sends the browser to an internal address; pass the router's navigation. */
  onNavigate?: (href: string) => void
  className?: string
}

const DEFAULT_LABELS: LegalFooterLinksLabels = {
  heading: 'Legal',
  cookiePreferences: 'Cookie preferences',
}

/**
 * The footer's legal group: every document by its full title, and the cookie
 * preferences.
 *
 * Belongs in the global footer of every page, signed in or out, so a person
 * can always reach the terms they agreed to and change a cookie decision.
 * The preferences button appears only under a `CookieConsentProvider` that
 * asks for consent.
 */
export function LegalFooterLinks(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const hrefFor = props.hrefFor ?? defaultLegalHref
  const consent = useOptionalCookieConsent()

  return <nav aria-label={labels.heading} className={props.className}>
    <p className='compact text-sm font-semibold'>{
      labels.heading
    }</p>
    <ul className='flex flex-col gap-1 text-sm'>
      { props.documents.map((document) => {
        const href = hrefFor(document)

        return <li key={document.key}>
          <a
            href={href}
            className='opacity-70 hover:opacity-100 hover:underline'
            onClick={(event) => followLink(event, href, props.onNavigate)}
          >{
              document.title
            }</a>
        </li>
      })}
      { consent?.isEnabled
        ? <li>
          <button
            type='button'
            className='opacity-70 hover:opacity-100 hover:underline'
            onClick={consent.openPreferences}
          >{
              labels.cookiePreferences
            }</button>
        </li>
        : null
      }
    </ul>
  </nav>
}
