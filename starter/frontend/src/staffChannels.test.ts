// Copyright © 2026 Jalapeno Labs

// Utility
import { describe, expect, it } from 'vitest'

// Misc
import { staffChannelSchema } from './staffChannels'

describe('staffChannelSchema', () => {
  it('should accept a channel with no events yet', () => {
    const parsed = staffChannelSchema.safeParse({
      name: ' Critical ',
      kind: 'slack',
      address: 'https://hooks.slack.com/services/T0/B0/generated',
      eventTypes: [],
    })

    expect(parsed.success).toBe(true)
    expect(parsed.data?.name).toBe('Critical')
  })

  it('should refuse a blank name and an address that is not a web address', () => {
    expect(staffChannelSchema.safeParse({
      name: '  ',
      kind: 'discord',
      address: 'https://discord.com/api/webhooks/1/generated',
      eventTypes: [],
    }).success).toBe(false)
    expect(staffChannelSchema.safeParse({
      name: 'Growth',
      kind: 'discord',
      address: 'discord.com/api/webhooks/1/generated',
      eventTypes: [],
    }).success).toBe(false)
  })
})
