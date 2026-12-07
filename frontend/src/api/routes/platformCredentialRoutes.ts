// Copyright © 2026 Jalapeno Labs

import type {
  PlatformCredential,
  PlatformCredentialChange,
  PlatformCredentialCheck,
  PlatformCredentialsOverview,
  PlatformCredentialValue,
} from '../types'
import type { KyInstance } from 'ky'

type WireCredential = {
  name: string
  group: string
  label: string
  kind: PlatformCredential['kind']
  checkable: boolean
  status: PlatformCredential['status']
  value: string | null
  expires_at: string | null
  expiry_source: PlatformCredential['expirySource']
  checked_at: string | null
  verified_at: string | null
  refused_at: string | null
  refusal: string | null
  value_set_at: string | null
  value_set_by: string | null
}

type WireChange = {
  credential: WireCredential
  check: PlatformCredentialCheck | null
}

function toCredential(wire: WireCredential): PlatformCredential {
  return {
    name: wire.name,
    group: wire.group,
    label: wire.label,
    kind: wire.kind,
    checkable: wire.checkable,
    status: wire.status,
    value: wire.value,
    expiresAt: wire.expires_at,
    expirySource: wire.expiry_source,
    checkedAt: wire.checked_at,
    verifiedAt: wire.verified_at,
    refusedAt: wire.refused_at,
    refusal: wire.refusal,
    valueSetAt: wire.value_set_at,
    valueSetBy: wire.value_set_by,
  }
}

function toChange(wire: WireChange): PlatformCredentialChange {
  return {
    credential: toCredential(wire.credential),
    check: wire.check,
  }
}

/**
 * The deployment's credentials, for its operators, mounted under `/platform`.
 *
 * Every route but the public settings needs a platform role granting
 * `Platform::Credential`; anyone else is answered `404`. A secret's value is
 * sent once and never handed back: these routes replace a value, never read it.
 */
export function createPlatformCredentialRoutes(client: KyInstance) {
  async function listPlatformCredentials(): Promise<PlatformCredentialsOverview> {
    const response = await client
      .get('platform/credentials')
      .json<{ credentials: WireCredential[], problems: string[] }>()

    return {
      credentials: response.credentials.map(toCredential),
      problems: response.problems,
    }
  }

  /** Stores a value, and checks it when the credential declares a check. */
  async function setPlatformCredential(
    name: string,
    body: PlatformCredentialValue,
  ): Promise<PlatformCredentialChange> {
    const response = await client
      .put(`platform/credentials/${encodeURIComponent(name)}`, {
        json: {
          value: body.value,
          expires_at: body.expiresAt ?? null,
        },
      })
      .json<WireChange>()
    return toChange(response)
  }

  /** Replaces only the expiry; `null` clears it. */
  async function setPlatformCredentialExpiry(
    name: string,
    expiresAt: string | null,
  ): Promise<PlatformCredentialChange> {
    const response = await client
      .put(`platform/credentials/${encodeURIComponent(name)}/expiry`, {
        json: { expires_at: expiresAt },
      })
      .json<WireChange>()
    return toChange(response)
  }

  /** Asks the provider now. */
  async function verifyPlatformCredential(name: string): Promise<PlatformCredentialChange> {
    const response = await client
      .post(`platform/credentials/${encodeURIComponent(name)}/verify`)
      .json<WireChange>()
    return toChange(response)
  }

  /** Clears the value. */
  async function clearPlatformCredential(name: string): Promise<PlatformCredentialChange> {
    const response = await client
      .delete(`platform/credentials/${encodeURIComponent(name)}`)
      .json<WireChange>()
    return toChange(response)
  }

  /** The public settings, by name, which any browser may read. */
  async function getPublicSettings(): Promise<Record<string, string>> {
    const response = await client
      .get('platform/public-settings')
      .json<{ settings: Record<string, string> }>()
    return response.settings
  }

  return {
    listPlatformCredentials,
    setPlatformCredential,
    setPlatformCredentialExpiry,
    verifyPlatformCredential,
    clearPlatformCredential,
    getPublicSettings,
  } as const
}
