// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { maskQuery, routeOf } from './locations'
// The cases the server runs too (anubis::reporting::browser), so the two
// copies cannot drift.
import masking from '../../../anubis/tests/fixtures/reporting/masking.json'

describe('maskQuery', () => {
  it.each(masking.cases)('should agree with the server: $name', (masked) => {
    expect(maskQuery(masked.target, masking.kept)).toBe(masked.masked)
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
