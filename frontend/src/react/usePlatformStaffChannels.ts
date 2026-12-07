// Copyright © 2026 Jalapeno Labs

import type { AnubisPlatformApi } from '../api/createAnubisPlatformApi'
import type {
  NewStaffChannel,
  StaffChannel,
  StaffChannelChanges,
  StaffChannelDelivery,
  StaffChannelEvent,
} from '../api/types'

// Core
import { useCallback } from 'react'
import useSWR from 'swr'

const STAFF_CHANNELS_KEY = 'anubis/platform-staff-channels'
const STAFF_CHANNEL_EVENTS_KEY = 'anubis/platform-staff-channel-events'

const NO_CHANNELS: StaffChannel[] = []
const NO_EVENTS: StaffChannelEvent[] = []

/**
 * The deployment's staff channels, the events they may choose from, and what
 * an operator does to one.
 *
 * Every action changes the server first and refetches after, so the list
 * never shows a channel as added, changed, or removed before it is. Takes the
 * operator client rather than reading the provider's, because the general
 * client carries no operator routes.
 */
export function usePlatformStaffChannels(api: AnubisPlatformApi) {
  const channels = useSWR<StaffChannel[]>(
    STAFF_CHANNELS_KEY,
    () => api.listStaffChannels(),
  )
  const events = useSWR<StaffChannelEvent[]>(
    STAFF_CHANNEL_EVENTS_KEY,
    () => api.listStaffChannelEvents(),
  )
  const mutateChannels = channels.mutate

  const refresh = useCallback(async () => {
    await Promise.all([ mutateChannels(), events.mutate() ])
  }, [ mutateChannels, events ])

  const create = useCallback(async (channel: NewStaffChannel): Promise<StaffChannel> => {
    const created = await api.createStaffChannel(channel)
    await mutateChannels()
    return created
  }, [ api, mutateChannels ])

  const update = useCallback(async (
    channelId: string,
    changes: StaffChannelChanges,
  ): Promise<StaffChannel> => {
    const updated = await api.updateStaffChannel(channelId, changes)
    await mutateChannels()
    return updated
  }, [ api, mutateChannels ])

  const remove = useCallback(async (channelId: string): Promise<void> => {
    await api.deleteStaffChannel(channelId)
    await mutateChannels()
  }, [ api, mutateChannels ])

  const sendTest = useCallback(
    (channelId: string): Promise<StaffChannelDelivery> => api.sendStaffChannelTest(channelId),
    [ api ],
  )

  return {
    channels: channels.data ?? NO_CHANNELS,
    events: events.data ?? NO_EVENTS,
    isLoading: channels.isLoading || events.isLoading,
    error: channels.error ?? events.error,
    refresh,
    create,
    update,
    remove,
    sendTest,
  } as const
}

export type PlatformStaffChannelsResult = ReturnType<typeof usePlatformStaffChannels>
