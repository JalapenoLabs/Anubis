// Copyright © 2026 Jalapeno Labs

import type { AfterResponseState } from 'ky'

// Core
import { describe, expect, it, vi } from 'vitest'

// Misc
import { legalAcceptanceHook } from './legalAcceptanceHook'

function stateFor(status: number, body: unknown): AfterResponseState {
  return {
    request: new Request('http://localhost/account/notifications'),
    options: {} as AfterResponseState['options'],
    response: new Response(JSON.stringify(body), {
      status,
      headers: { 'content-type': 'application/json' },
    }) as AfterResponseState['response'],
    retryCount: 0,
  }
}

describe('legalAcceptanceHook', () => {
  it('should refresh the current user when the legal gate answers', async () => {
    const onRequired = vi.fn()
    const state = stateFor(403, { message: 'Accept the updated terms.', code: 'legal_acceptance_required' })

    await legalAcceptanceHook(onRequired)(state)

    expect(onRequired).toHaveBeenCalledTimes(1)
    expect(await state.response.json()).toMatchObject({ code: 'legal_acceptance_required' })
  })

  it('should leave every other refusal alone', async () => {
    const onRequired = vi.fn()

    await legalAcceptanceHook(onRequired)(stateFor(403, { message: 'No.', code: 'password_change_required' }))
    await legalAcceptanceHook(onRequired)(stateFor(403, { message: 'No.' }))
    await legalAcceptanceHook(onRequired)(stateFor(200, { code: 'legal_acceptance_required' }))

    expect(onRequired).not.toHaveBeenCalled()
  })
})
