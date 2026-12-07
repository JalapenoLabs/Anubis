// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { maskQuery, routeOf } from './locations'

describe('maskQuery', () => {
  it('should keep the values of the kept parameters and mask the rest, as the server does', () => {
    expect(maskQuery('/settings?tab=security&reset_token=abc&t%61b=x&flag#frag', [ 'tab' ]))
      .toBe('/settings?tab=security&reset_token=[redacted]&t%61b=x&flag')
  })

  it('should leave a path without a query as it is, and drop its fragment', () => {
    expect(maskQuery('/settings', [])).toBe('/settings')
    expect(maskQuery('/settings#token=abc', [])).toBe('/settings')
    expect(maskQuery('/settings?', [])).toBe('/settings')
  })

  it('should mask a name that does not decode rather than throw', () => {
    expect(maskQuery('/x?%E0%A4%A=1', [ 'a' ])).toBe('/x?%E0%A4%A=[redacted]')
  })
})

describe('routeOf', () => {
  const routes = [ '/contests/:slug', '/contests/:slug/entries' ]

  it('should name the pattern a path matches, segment by segment', () => {
    expect(routeOf('/contests/spring-open', routes)).toBe('/contests/:slug')
    expect(routeOf('/contests/spring-open/entries', routes)).toBe('/contests/:slug/entries')
  })

  it('should name nothing when no pattern matches', () => {
    expect(routeOf('/contests', routes)).toBeUndefined()
    expect(routeOf('/teams/spring-open', routes)).toBeUndefined()
  })
})
