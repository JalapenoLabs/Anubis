// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it } from 'vitest'

// Misc
import { PLATFORM_CREDENTIAL_SUBJECT } from '@jalapenolabs/anubis'
import { platformRolesAllow } from './operator'

describe('platformRolesAllow', () => {
  it('should allow what the operator role is granted in roles.yml', () => {
    expect(platformRolesAllow([ 'operator' ], 'read', PLATFORM_CREDENTIAL_SUBJECT)).toBe(true)
    expect(platformRolesAllow([ 'operator' ], 'destroy', PLATFORM_CREDENTIAL_SUBJECT)).toBe(true)
  })

  it('should refuse an account with no platform role', () => {
    expect(platformRolesAllow([], 'read', PLATFORM_CREDENTIAL_SUBJECT)).toBe(false)
  })

  it('should refuse a tenancy role and a role roles.yml does not define', () => {
    expect(platformRolesAllow([ 'admin', 'retired' ], 'read', PLATFORM_CREDENTIAL_SUBJECT)).toBe(false)
  })
})
