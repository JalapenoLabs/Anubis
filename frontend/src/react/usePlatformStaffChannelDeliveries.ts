// Copyright © 2026 Jalapeno Labs

import type { AnubisPlatformApi } from '../api/createAnubisPlatformApi'
import type { StaffChannelDeliveriesPage } from '../api/types'

// Core
import useSWR from 'swr'

/** Deliveries per page, matching the framework's own list default. */
export const STAFF_CHANNEL_DELIVERIES_PAGE_SIZE = 25

/**
 * One page of a staff channel's delivery log, newest first.
 *
 * Read once per page; a delivery settles on the worker's schedule, not the
 * screen's, so `refresh` is what an operator presses to read the latest.
 */
export function usePlatformStaffChannelDeliveries(
  api: AnubisPlatformApi,
  channelId: string,
  page = 1,
) {
  const { data, error, isLoading, isValidating, mutate } = useSWR<StaffChannelDeliveriesPage>(
    [ 'anubis/platform-staff-channel-deliveries', channelId, page ],
    () => api.listStaffChannelDeliveries(channelId, page, STAFF_CHANNEL_DELIVERIES_PAGE_SIZE),
  )

  return {
    page: data,
    error,
    isLoading,
    isRefreshing: isValidating,
    refresh: mutate,
  } as const
}

export type PlatformStaffChannelDeliveriesResult = ReturnType<
  typeof usePlatformStaffChannelDeliveries
>
