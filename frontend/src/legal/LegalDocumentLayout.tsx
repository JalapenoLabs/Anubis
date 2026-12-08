// Copyright © 2026 Jalapeno Labs

import type { LegalCatalogDocument } from '../api/types'
import type { MouseEvent, ReactNode } from 'react'

// Core
import { useRef } from 'react'

// User interface
import { button } from '@heroui/react'

// Misc
import { formatLegalDate } from './formatLegalDate'
import { DEFAULT_LEGAL_DIRECTORY_HREF, defaultLegalHref, followLink } from './navigation'

/**
 * The page's own strings.
 *
 * The package never imports i18next, so the defaults are English and a
 * translated shell passes its own. `lastUpdated` is a function so a language
 * can put the date where its grammar wants it.
 */
export type LegalDocumentLayoutLabels = {
  /** The small line above the title, linking back to the directory. */
  eyebrow: string
  /** The accessible name of the navigation between documents. */
  navigation: string
  /** The subtitle under the title, given the formatted date. */
  lastUpdated: (date: string) => string
  /** The button at the end of the document. */
  backToTop: string
}

type Props = {
  /** Every published document, in catalog order: `LegalDocuments` from `legal.generated.ts`. */
  documents: readonly LegalCatalogDocument[]
  /** The key of the document this page shows. */
  documentKey: string
  /** The document's text, written as semantic markup. */
  children: ReactNode
  labels?: Partial<LegalDocumentLayoutLabels>
  /** Where a document is read. Defaults to `/legal/<slug>`. */
  hrefFor?: (document: LegalCatalogDocument) => string
  /** Where the directory is read. Defaults to `/legal`. */
  directoryHref?: string
  /** Sends the browser to an internal address; pass the router's navigation. */
  onNavigate?: (href: string) => void
  /** Formats a version as a date. Defaults to `formatLegalDate`. */
  formatDate?: (version: string) => string
  className?: string
}

const DEFAULT_LABELS: LegalDocumentLayoutLabels = {
  eyebrow: 'Legal',
  navigation: 'Legal documents',
  lastUpdated: (date) => `Last updated ${date}`,
  backToTop: 'Back to top',
}

/** The id the back-to-top link targets, so it works without JavaScript too. */
const TITLE_ID = 'legal-document-title'

/**
 * Styles for the document the application writes as children.
 *
 * The text is markup the application owns, so the page styles it from the
 * outside rather than asking every heading and paragraph for classes.
 */
const DOCUMENT_STYLES = [
  'leading-relaxed',
  '[&_h2]:mt-10 [&_h2]:mb-4 [&_h2]:text-2xl [&_h2]:font-semibold [&_h2]:scroll-mt-24',
  '[&_h3]:mt-8 [&_h3]:mb-3 [&_h3]:text-xl [&_h3]:font-semibold [&_h3]:scroll-mt-24',
  '[&_h4]:mt-6 [&_h4]:mb-2 [&_h4]:font-semibold',
  '[&_p]:mb-4',
  '[&_ul]:mb-4 [&_ul]:list-disc [&_ul]:pl-6',
  '[&_ol]:mb-4 [&_ol]:list-decimal [&_ol]:pl-6',
  '[&_li]:mb-2',
  '[&_a]:font-medium [&_a]:text-primary [&_a]:underline',
  '[&_address]:mb-4 [&_address]:not-italic',
  '[&_table]:mb-4 [&_table]:w-full [&_table]:border-collapse [&_table]:text-sm',
  '[&_th]:border-b [&_th]:border-default-200 [&_th]:p-2 [&_th]:text-left',
  '[&_td]:border-b [&_td]:border-default-100 [&_td]:p-2 [&_td]:align-top',
].join(' ')

/**
 * A legal document's page: eyebrow, title, last-updated line, the badges
 * between documents, the text, and a way back to the top.
 *
 * One centred column about 48rem wide, because a legal document is long
 * reading and a line much longer than eighty characters is hard to follow.
 * The application's global header and footer go around it.
 *
 * ```tsx
 * <LegalDocumentLayout
 *   documents={LegalDocuments}
 *   documentKey='terms_and_conditions'
 *   onNavigate={(href) => navigate(href)}
 * >
 *   <section>
 *     <h2 id='agreement'>Agreement to our legal terms</h2>
 *     <p>...</p>
 *   </section>
 * </LegalDocumentLayout>
 * ```
 */
export function LegalDocumentLayout(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const hrefFor = props.hrefFor ?? defaultLegalHref
  const formatDate = props.formatDate ?? formatLegalDate
  const directoryHref = props.directoryHref ?? DEFAULT_LEGAL_DIRECTORY_HREF
  const titleRef = useRef<HTMLHeadingElement>(null)

  const current = props.documents.find((document) => document.key === props.documentKey)
  if (!current) {
    console.warn('LegalDocumentLayout was given a document key the catalog does not hold', props.documentKey)
  }

  function onBackToTop(event: MouseEvent<HTMLAnchorElement>) {
    if (!titleRef.current) {
      return
    }
    event.preventDefault()
    const prefersReducedMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    titleRef.current.scrollIntoView({
      behavior: prefersReducedMotion
        ? 'auto'
        : 'smooth',
      block: 'start',
    })
    titleRef.current.focus({ preventScroll: true })
  }

  return <article className={`mx-auto w-full max-w-3xl px-6 py-12 ${props.className ?? ''}`}>
    <a
      href={directoryHref}
      className='compact inline-block text-xs font-semibold uppercase tracking-widest text-primary'
      onClick={(event) => followLink(event, directoryHref, props.onNavigate)}
    >{
        labels.eyebrow
      }</a>
    <h1
      id={TITLE_ID}
      ref={titleRef}
      tabIndex={-1}
      className='text-4xl font-bold outline-none'
    >{
        current?.title ?? props.documentKey
      }</h1>
    { current
      ? <p className='relaxed mt-1 text-sm opacity-60'>
        <time dateTime={current.version}>{
          labels.lastUpdated(formatDate(current.version))
        }</time>
      </p>
      : null
    }

    <nav aria-label={labels.navigation} className='relaxed mt-6'>
      <ul className='flex flex-wrap gap-2'>
        { props.documents.map((document) => {
          const href = hrefFor(document)
          const isCurrent = document.key === props.documentKey
          const style = isCurrent
            ? 'border-primary bg-primary text-primary-foreground'
            : 'border-default-200 hover:border-primary hover:text-primary'

          return <li key={document.key}>
            <a
              href={href}
              aria-current={isCurrent
                ? 'page'
                : undefined}
              className={`inline-block rounded-full border px-3.5 py-1.5 text-sm transition-colors ${style}`}
              onClick={(event) => followLink(event, href, props.onNavigate)}
            >{
                document.title
              }</a>
          </li>
        })}
      </ul>
    </nav>

    <div className={`relaxed mt-10 ${DOCUMENT_STYLES}`}>{
      props.children
    }</div>

    <div className='mt-16 flex justify-center'>
      {/* A real anchor, styled as the theme's primary button, so the link works without JavaScript */}
      <a
        href={`#${TITLE_ID}`}
        className={button({ color: 'primary' })}
        onClick={onBackToTop}
      >
        <ChevronsUpIcon />
        <span>{
          labels.backToTop
        }</span>
        <ChevronsUpIcon />
      </a>
    </div>
  </article>
}

/** Two stacked chevrons pointing up. The package depends on no icon set. */
function ChevronsUpIcon() {
  return <svg
    aria-hidden='true'
    viewBox='0 0 24 24'
    width='16'
    height='16'
    fill='none'
    stroke='currentColor'
    strokeWidth='2'
    strokeLinecap='round'
    strokeLinejoin='round'
  >
    <path d='m17 11-5-5-5 5' />
    <path d='m17 18-5-5-5 5' />
  </svg>
}
