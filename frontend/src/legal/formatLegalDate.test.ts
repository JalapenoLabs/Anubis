// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { formatLegalDate } from './formatLegalDate'

describe('formatLegalDate', () => {
  it('should read as the house format, with an English ordinal day', () => {
    expect(formatLegalDate('2026-12-07T21:05:00Z')).toBe('December 7th 2026')
    expect(formatLegalDate('2026-01-01T00:00:00Z')).toBe('January 1st 2026')
    expect(formatLegalDate('2026-03-02T00:00:00Z')).toBe('March 2nd 2026')
    expect(formatLegalDate('2026-03-03T00:00:00Z')).toBe('March 3rd 2026')
    expect(formatLegalDate('2026-03-11T00:00:00Z')).toBe('March 11th 2026')
    expect(formatLegalDate('2026-03-12T00:00:00Z')).toBe('March 12th 2026')
    expect(formatLegalDate('2026-03-13T00:00:00Z')).toBe('March 13th 2026')
    expect(formatLegalDate('2026-03-21T00:00:00Z')).toBe('March 21st 2026')
    expect(formatLegalDate('2026-03-22T00:00:00Z')).toBe('March 22nd 2026')
  })

  it('should read the instant in UTC, so midnight never becomes the day before', () => {
    expect(formatLegalDate('2026-12-07T00:00:00Z')).toBe('December 7th 2026')
    expect(formatLegalDate('2026-12-07T23:59:59Z')).toBe('December 7th 2026')
  })

  it('should give another language its own long date', () => {
    expect(formatLegalDate('2026-12-07T00:00:00Z', 'de')).toBe('7. Dezember 2026')
  })

  it('should hand back a version that is not a date rather than an invalid one', () => {
    expect(formatLegalDate('not a date')).toBe('not a date')
  })
})
