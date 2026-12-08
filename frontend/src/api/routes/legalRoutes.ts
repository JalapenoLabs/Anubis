// Copyright © 2026 Jalapeno Labs

import type {
  CookieConsentRecord,
  LegalAcceptance,
  PendingLegalDocument,
  RecordedCookieConsent,
} from '../types'
import type { KyInstance } from 'ky'

type WirePending = {
  pending_legal_documents: readonly PendingLegalDocument[]
}

type WireConsent = {
  consent: {
    id: string
    created_at: string
  }
}

/**
 * The signed-in account's legal acceptances and cookie consent.
 *
 * Both routes stay open while the legal gate holds the account, because they
 * are how it gets out: they are the account's own, so nothing takes an id.
 */
export function createLegalRoutes(client: KyInstance) {
  /**
   * Records the account's acceptance of the versions it was shown.
   *
   * Answers what is still pending, which is empty once the gate is lifted.
   * A version that is no longer in force is refused with
   * `LEGAL_VERSION_OUTDATED` and nothing is recorded.
   */
  async function acceptLegalDocuments(
    acceptances: readonly LegalAcceptance[],
  ): Promise<readonly PendingLegalDocument[]> {
    const response = await client
      .post('account/legal/acceptances', {
        json: {
          acceptances: acceptances.map((acceptance) => ({
            document: acceptance.document,
            version: acceptance.version,
            accepted_at: acceptance.acceptedAt,
          })),
        },
      })
      .json<WirePending>()
    return response.pending_legal_documents
  }

  /** Ties a cookie consent decision the browser holds to the account. */
  async function recordCookieConsent(record: CookieConsentRecord): Promise<RecordedCookieConsent> {
    const response = await client
      .post('account/legal/cookie-consents', {
        json: {
          decision: record.decision,
          categories: record.categories,
          policy_version: record.policyVersion,
          decided_at: record.decidedAt,
        },
      })
      .json<WireConsent>()
    return {
      id: response.consent.id,
      createdAt: response.consent.created_at,
    }
  }

  return {
    acceptLegalDocuments,
    recordCookieConsent,
  } as const
}
