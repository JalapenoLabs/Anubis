// Copyright © 2026 Jalapeno Labs

import type {
  NewStaffChannel,
  StaffChannel,
  StaffChannelChanges,
  StaffChannelDeliveriesPage,
  StaffChannelDelivery,
  StaffChannelEvent,
} from '../types'
import type { KyInstance } from 'ky'

type WireChannel = {
  id: string
  name: string
  kind: StaffChannel['kind']
  address: string
  event_types: string[]
  active: boolean
  pause_reason: string | null
  created_at: string
  updated_at: string
}

type WireEvent = {
  event_type: string
  label: string
  description: string
}

type WireDelivery = {
  id: string
  event_type: string
  label: string
  title: string
  status: StaffChannelDelivery['status']
  attempts: number
  response_status: number | null
  last_error: string | null
  sent_at: string | null
  created_at: string
}

type WireDeliveriesPage = {
  deliveries: WireDelivery[]
  pagination: {
    page: number
    limit: number
    total_items: number
    total_pages: number
  }
}

function toChannel(wire: WireChannel): StaffChannel {
  return {
    id: wire.id,
    name: wire.name,
    kind: wire.kind,
    address: wire.address,
    eventTypes: wire.event_types,
    active: wire.active,
    pauseReason: wire.pause_reason,
    createdAt: wire.created_at,
    updatedAt: wire.updated_at,
  }
}

function toDelivery(wire: WireDelivery): StaffChannelDelivery {
  return {
    id: wire.id,
    eventType: wire.event_type,
    label: wire.label,
    title: wire.title,
    status: wire.status,
    attempts: wire.attempts,
    responseStatus: wire.response_status,
    lastError: wire.last_error,
    sentAt: wire.sent_at,
    createdAt: wire.created_at,
  }
}

/**
 * The deployment's staff channels, for its operators, mounted under `/platform`.
 *
 * Every route needs a platform role granting `Platform::StaffChannel`; anyone
 * else is answered `404`. A channel's address is sent once and only ever
 * shown again with its token hidden.
 */
export function createPlatformStaffChannelRoutes(client: KyInstance) {
  async function listStaffChannels(): Promise<StaffChannel[]> {
    const response = await client
      .get('platform/staff-channels')
      .json<{ staff_channels: WireChannel[] }>()
    return response.staff_channels.map(toChannel)
  }

  /** The events a channel may subscribe to, the framework's first. */
  async function listStaffChannelEvents(): Promise<StaffChannelEvent[]> {
    const response = await client
      .get('platform/staff-channel-events')
      .json<{ events: WireEvent[] }>()
    return response.events.map((event) => ({
      eventType: event.event_type,
      label: event.label,
      description: event.description,
    }))
  }

  async function getStaffChannel(channelId: string): Promise<StaffChannel> {
    const response = await client
      .get(`platform/staff-channels/${encodeURIComponent(channelId)}`)
      .json<{ staff_channel: WireChannel }>()
    return toChannel(response.staff_channel)
  }

  async function createStaffChannel(body: NewStaffChannel): Promise<StaffChannel> {
    const response = await client
      .post('platform/staff-channels', {
        json: {
          name: body.name,
          kind: body.kind,
          address: body.address,
          event_types: body.eventTypes,
        },
      })
      .json<{ staff_channel: WireChannel }>()
    return toChannel(response.staff_channel)
  }

  async function updateStaffChannel(
    channelId: string,
    changes: StaffChannelChanges,
  ): Promise<StaffChannel> {
    const response = await client
      .patch(`platform/staff-channels/${encodeURIComponent(channelId)}`, {
        json: {
          name: changes.name,
          address: changes.address,
          event_types: changes.eventTypes,
          active: changes.active,
        },
      })
      .json<{ staff_channel: WireChannel }>()
    return toChannel(response.staff_channel)
  }

  /** Removes the channel, its delivery log, and its sealed address. */
  async function deleteStaffChannel(channelId: string): Promise<void> {
    await client.delete(`platform/staff-channels/${encodeURIComponent(channelId)}`)
  }

  /** Queues a test message, answering its delivery as the log will show it. */
  async function sendStaffChannelTest(channelId: string): Promise<StaffChannelDelivery> {
    const response = await client
      .post(`platform/staff-channels/${encodeURIComponent(channelId)}/test`)
      .json<{ delivery: WireDelivery }>()
    return toDelivery(response.delivery)
  }

  async function listStaffChannelDeliveries(
    channelId: string,
    page = 1,
    limit = 25,
  ): Promise<StaffChannelDeliveriesPage> {
    const response = await client
      .get(`platform/staff-channels/${encodeURIComponent(channelId)}/deliveries`, {
        searchParams: {
          page,
          limit,
        },
      })
      .json<WireDeliveriesPage>()
    return {
      deliveries: response.deliveries.map(toDelivery),
      page: response.pagination.page,
      limit: response.pagination.limit,
      totalItems: response.pagination.total_items,
      totalPages: response.pagination.total_pages,
    }
  }

  return {
    listStaffChannels,
    listStaffChannelEvents,
    getStaffChannel,
    createStaffChannel,
    updateStaffChannel,
    deleteStaffChannel,
    sendStaffChannelTest,
    listStaffChannelDeliveries,
  } as const
}
