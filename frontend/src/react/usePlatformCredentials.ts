// Copyright © 2026 Jalapeno Labs

import type { AnubisPlatformApi } from '../api/createAnubisPlatformApi'
import type {
  PlatformCredentialChange,
  PlatformCredentialsOverview,
  PlatformCredentialValue,
} from '../api/types'

// Core
import { useCallback } from 'react'
import useSWR from 'swr'

const PLATFORM_CREDENTIALS_KEY = 'anubis/platform-credentials'

const EMPTY_OVERVIEW: PlatformCredentialsOverview = {
  credentials: [],
  problems: [],
}

/**
 * The deployment's credentials, and the four things an operator does to one.
 *
 * Every action changes the server first and refetches after, so the list never
 * shows a value as stored, checked, or cleared before it is. Each answers with
 * the credential as it now stands and what a check said, which is what a
 * screen confirms with. Takes the operator client rather than reading the
 * provider's, because the general client carries no operator routes.
 */
export function usePlatformCredentials(api: AnubisPlatformApi) {
  const { data, error, isLoading, mutate } = useSWR<PlatformCredentialsOverview>(
    PLATFORM_CREDENTIALS_KEY,
    () => api.listPlatformCredentials(),
  )

  const refresh = useCallback(async () => {
    await mutate()
  }, [ mutate ])

  const set = useCallback(async (
    name: string,
    value: PlatformCredentialValue,
  ): Promise<PlatformCredentialChange> => {
    const change = await api.setPlatformCredential(name, value)
    await mutate()
    return change
  }, [ api, mutate ])

  const setExpiry = useCallback(async (
    name: string,
    expiresAt: string | null,
  ): Promise<PlatformCredentialChange> => {
    const change = await api.setPlatformCredentialExpiry(name, expiresAt)
    await mutate()
    return change
  }, [ api, mutate ])

  const verify = useCallback(async (name: string): Promise<PlatformCredentialChange> => {
    const change = await api.verifyPlatformCredential(name)
    await mutate()
    return change
  }, [ api, mutate ])

  const clear = useCallback(async (name: string): Promise<PlatformCredentialChange> => {
    const change = await api.clearPlatformCredential(name)
    await mutate()
    return change
  }, [ api, mutate ])

  return {
    overview: data ?? EMPTY_OVERVIEW,
    isLoading,
    error,
    refresh,
    set,
    setExpiry,
    verify,
    clear,
  } as const
}

export type PlatformCredentialsResult = ReturnType<typeof usePlatformCredentials>
