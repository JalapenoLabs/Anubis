// Copyright © 2026 Jalapeno Labs

import type { LegalCatalogDocument } from '../api/types'

// Misc
import { formatLegalDate } from './formatLegalDate'
import { defaultLegalHref, followLink } from './navigation'

/** The directory's own strings; English by default, as every package component's are. */
export type LegalDirectoryLabels = {
  /** The small line above the title. */
  eyebrow: string
  title: string
  /** The one line under the title. */
  intro: string
  /** Each entry's date line, given the formatted date. */
  lastUpdated: (date: string) => string
}

type Props = {
  /** Every published document, in catalog order: `LegalDocuments` from `legal.generated.ts`. */
  documents: readonly LegalCatalogDocument[]
  labels?: Partial<LegalDirectoryLabels>
  /** Where a document is read. Defaults to `/legal/<slug>`. */
  hrefFor?: (document: LegalCatalogDocument) => string
  /** Sends the browser to an internal address; pass the router's navigation. */
  onNavigate?: (href: string) => void
  /** Formats a version as a date. Defaults to `formatLegalDate`. */
  formatDate?: (version: string) => string
  className?: string
}

const DEFAULT_LABELS: LegalDirectoryLabels = {
  eyebrow: 'Legal',
  title: 'Policies',
  intro: 'The agreements and notices that govern your use of our services.',
  lastUpdated: (date) => `Last updated ${date}`,
}

/**
 * The `/legal` page: every document's title, when it last changed, and what it is.
 *
 * The same column as a document page, so moving between the two never shifts
 * the text sideways.
 */
export function LegalDirectory(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const hrefFor = props.hrefFor ?? defaultLegalHref
  const formatDate = props.formatDate ?? formatLegalDate

  return <section className={`mx-auto w-full max-w-3xl px-6 py-12 ${props.className ?? ''}`}>
    <p className='compact text-xs font-semibold uppercase tracking-widest text-primary'>{
      labels.eyebrow
    }</p>
    <h1 className='text-4xl font-bold'>{
      labels.title
    }</h1>
    <p className='relaxed mt-3 text-lg opacity-70'>{
      labels.intro
    }</p>

    <ul className='mt-8'>
      { props.documents.map((document) => {
        const href = hrefFor(document)

        return <li key={document.key} className='relaxed'>
          <a
            href={href}
            className='font-semibold text-primary underline'
            onClick={(event) => followLink(event, href, props.onNavigate)}
          >{
              document.title
            }</a>
          <p className='text-sm opacity-60'>
            <time dateTime={document.version}>{
              labels.lastUpdated(formatDate(document.version))
            }</time>
          </p>
          <p className='opacity-80'>{
            document.summary
          }</p>
        </li>
      })}
    </ul>
  </section>
}
