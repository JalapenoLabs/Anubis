// Copyright © 2026 Jalapeno Labs

import type { StaffChannelDeliveryStatus, StaffChannelKind } from '@jalapenolabs/anubis'

// Utility
import { z } from 'zod'

/** The services a staff channel may be on; mirrors `anubis::staff_channels::Kind`. */
export const STAFF_CHANNEL_KINDS = [ 'slack', 'discord' ] as const satisfies readonly StaffChannelKind[]

/** What each service's webhook address looks like, shown before anything is typed. */
export const addressPlaceholders = {
  slack: 'https://hooks.slack.com/services/…',
  discord: 'https://discord.com/api/webhooks/…',
} as const satisfies Record<StaffChannelKind, string>

/**
 * A channel as its form holds it.
 *
 * Deliberately not a full address check: the server owns the rule (each
 * service's exact shape in production) and answers with the reason. This only
 * stops the obvious.
 */
export const staffChannelSchema = z.object({
  name: z.string().trim().min(1).max(100),
  kind: z.enum(STAFF_CHANNEL_KINDS),
  address: z.string().trim().regex(/^https?:\/\/\S+$/),
  eventTypes: z.array(z.string()),
})

export type StaffChannelFormValues = z.infer<typeof staffChannelSchema>

/** The HeroUI chip colour each delivery status renders in. */
export const deliveryStatusColor = {
  pending: 'default',
  failed: 'warning',
  sent: 'success',
  folded: 'success',
  dead: 'danger',
  skipped: 'default',
} as const satisfies Record<StaffChannelDeliveryStatus, string>
