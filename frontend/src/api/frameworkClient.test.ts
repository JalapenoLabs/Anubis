// Copyright © 2026 Jalapeno Labs

// Core
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

// Utility
import { TimeoutError } from 'ky'

// Misc
import { CLIENT_TIMEOUT, frameworkClient, untimedUploads } from './frameworkClient'

/** The server's request timeout, which the client must give up before. */
const SERVER_TIMEOUT = 30_000

describe('frameworkClient', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: [ 'setTimeout', 'clearTimeout' ]})
    // A request that is never answered.
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})))
  })

  afterEach(() => {
    vi.useRealTimers()
    vi.unstubAllGlobals()
  })

  it('should outlast the holds a healthy request meets, and give up before the server does', async () => {
    expect(CLIENT_TIMEOUT).toBeLessThan(SERVER_TIMEOUT)
    const { client } = frameworkClient({})

    const failed = client.get('account/slow').json().catch((failure: unknown) => failure)
    // Past ky's own ten seconds, a cold start and an HTTP/2 ping still running.
    await vi.advanceTimersByTimeAsync(12_000)
    await vi.advanceTimersByTimeAsync(CLIENT_TIMEOUT - 12_000)

    expect(await failed).toBeInstanceOf(TimeoutError)
  })

  it('should let an upload wait as long as its bytes take', async () => {
    const { client } = frameworkClient({})
    let settled = false

    void client.post('auth/profile/avatar', { body: new Blob([ 'image' ]) })
      .catch(() => null)
      .finally(() => {
        settled = true
      })
    await vi.advanceTimersByTimeAsync(SERVER_TIMEOUT * 4)

    expect(settled).toBe(false)
  })
})

describe('untimedUploads', () => {
  it('should lift the timeout for a file body alone', () => {
    const upload = { body: new FormData(), timeout: CLIENT_TIMEOUT }
    const json = { json: { name: 'Ada' }, timeout: CLIENT_TIMEOUT }

    untimedUploads(upload)
    untimedUploads(json)

    expect(upload.timeout).toBe(false)
    expect(json.timeout).toBe(CLIENT_TIMEOUT)
  })
})
