// Copyright © 2026 Jalapeno Labs

import type { MouseEvent } from 'react'

/**
 * Follows a link through the application's router when it can, and lets the
 * browser follow it otherwise.
 *
 * Every legal link is a real anchor, so it can be opened in a new tab; a plain
 * click is handed to `onNavigate` instead, which keeps it inside the
 * single-page application. A click with a modifier key, or a page with no
 * router to hand it to, is the browser's.
 */
export function followLink(
  event: MouseEvent<HTMLAnchorElement>,
  href: string,
  onNavigate?: (href: string) => void,
) {
  if (!onNavigate || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
    return
  }
  event.preventDefault()
  onNavigate(href)
}

/** Where a document is read, when the application does not say otherwise. */
export function defaultLegalHref(document: { slug: string }): string {
  return `/legal/${document.slug}`
}

/** Where the directory of documents is read, when the application does not say otherwise. */
export const DEFAULT_LEGAL_DIRECTORY_HREF = '/legal'
