// Copyright © 2026 Jalapeno Labs

import type { LegalAcceptance, LegalCatalogDocument } from '../api/types'

/**
 * The acceptances a sign-up sends: every document that requires one, at the
 * version in force, accepted at `acceptedAt`.
 *
 * Call it the moment the person turns `LegalAgreementSwitch` on, not when the
 * form submits, so the record says when they agreed rather than when the
 * request left.
 */
export function buildLegalAcceptances(
  documents: readonly LegalCatalogDocument[],
  acceptedAt: Date = new Date(),
): LegalAcceptance[] {
  const timestamp = acceptedAt.toISOString()
  const acceptances: LegalAcceptance[] = []
  for (const document of documents) {
    if (!document.requiresAcceptance) {
      continue
    }
    acceptances.push({
      document: document.key,
      version: document.version,
      acceptedAt: timestamp,
    })
  }
  return acceptances
}
