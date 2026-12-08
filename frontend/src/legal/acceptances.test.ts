// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { buildLegalAcceptances } from './acceptances'
import { DOCUMENTS } from './testing'

describe('buildLegalAcceptances', () => {
  it('should accept every document that requires it, at its version, at one moment', () => {
    const acceptedAt = new Date('2026-12-08T16:41:09.512Z')

    expect(buildLegalAcceptances(DOCUMENTS, acceptedAt)).toEqual([
      {
        document: 'terms_and_conditions',
        version: '2026-12-07T00:00:00Z',
        acceptedAt: '2026-12-08T16:41:09.512Z',
      },
      {
        document: 'privacy_notice',
        version: '2026-12-07T00:00:00Z',
        acceptedAt: '2026-12-08T16:41:09.512Z',
      },
    ])
  })

  it('should leave out documents agreed to some other way, such as the cookie policy', () => {
    const documents = buildLegalAcceptances(DOCUMENTS).map((acceptance) => acceptance.document)

    expect(documents).not.toContain('cookie_policy')
  })
})
