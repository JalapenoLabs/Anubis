// Copyright © 2026 Jalapeno Labs

import type { ListQuery, Pagination } from '../index'

// Misc
import { developersClient, toSearchParams } from '../index'

/** Where a delivery stands; mirrors `anubis::webhooks::DeliveryStatus`. */
export type WebhookDeliveryStatus = 'pending' | 'delivered' | 'failed' | 'dead'

/** What a delivery's body is; mirrors `anubis::webhooks::Format`. */
export type WebhookFormat = 'json' | 'discord' | 'slack'

/**
 * A team's subscription. Its sealed credential is never part of this shape:
 * for a Discord or Slack endpoint, `url` shows the address with its secret
 * last segment hidden.
 */
export type WebhookEndpoint = {
  id: string
  team_id: string
  url: string
  description: string | null
  event_types: string[]
  active: boolean
  format: WebhookFormat
  /** The one record the endpoint hears about, set together with its id. */
  resource_kind: string | null
  resource_id: string | null
  created_at: string
  updated_at: string
}

/** An event the application declares beyond its models' lifecycle events. */
export type WebhookEventType = {
  event_type: string
  label: string
  description: string
}

/** One event's journey to one endpoint, with its attempt history. */
export type WebhookDelivery = {
  id: string
  webhook_endpoint_id: string
  event_type: string
  payload: unknown
  status: WebhookDeliveryStatus
  attempts: number
  response_status: number | null
  last_error: string | null
  delivered_at: string | null
  created_at: string
  updated_at: string
}

type ListEventsResponse = {
  webhook_events: WebhookEventType[]
  lifecycle_actions: string[]
  formats: WebhookFormat[]
}

/** The events this application declares, which any team member may read. */
export function listWebhookEvents(teamId: string) {
  return developersClient
    .get(`teams/${teamId}/webhook-events`)
    .json<ListEventsResponse>()
}

type ListEndpointsResponse = {
  webhook_endpoints: WebhookEndpoint[]
}

export function listWebhookEndpoints(teamId: string) {
  return developersClient
    .get(`teams/${teamId}/webhook-endpoints`)
    .json<ListEndpointsResponse>()
}

type CreateEndpointRequest = {
  url: string
  description?: string
  event_types: string[]
  /** Signed JSON when absent. Fixed once the endpoint exists. */
  format?: WebhookFormat
}

type CreateEndpointResponse = {
  webhook_endpoint: WebhookEndpoint
  /**
   * A JSON endpoint's signing secret, returned exactly once; only its sealed
   * form is stored. Null for Discord and Slack, which are posted unsigned.
   */
  secret: string | null
}

export function createWebhookEndpoint(teamId: string, body: CreateEndpointRequest) {
  return developersClient
    .post(`teams/${teamId}/webhook-endpoints`, { json: body })
    .json<CreateEndpointResponse>()
}

type UpdateEndpointRequest = {
  url?: string
  /** Blank clears the description; absent leaves it alone. */
  description?: string
  event_types?: string[]
  active?: boolean
}

type EndpointResponse = {
  webhook_endpoint: WebhookEndpoint
}

export function updateWebhookEndpoint(
  teamId: string,
  endpointId: string,
  body: UpdateEndpointRequest,
) {
  return developersClient
    .patch(`teams/${teamId}/webhook-endpoints/${endpointId}`, { json: body })
    .json<EndpointResponse>()
}

export function deleteWebhookEndpoint(teamId: string, endpointId: string) {
  return developersClient.delete(`teams/${teamId}/webhook-endpoints/${endpointId}`)
}

type DeliveryResponse = {
  webhook_delivery: WebhookDelivery
}

/** Queues a test event to one endpoint, which then reads in its delivery log. */
export function sendWebhookTest(teamId: string, endpointId: string) {
  return developersClient
    .post(`teams/${teamId}/webhook-endpoints/${endpointId}/test`)
    .json<DeliveryResponse>()
}

type ListDeliveriesResponse = {
  webhook_deliveries: WebhookDelivery[]
  pagination: Pagination
}

export function listWebhookDeliveries(
  teamId: string,
  endpointId: string,
  query: ListQuery = {},
) {
  return developersClient
    .get(`teams/${teamId}/webhook-endpoints/${endpointId}/deliveries`, {
      searchParams: toSearchParams(query),
    })
    .json<ListDeliveriesResponse>()
}

/** Queues a fresh attempt, leaving the original delivery's history intact. */
export function redeliverWebhookDelivery(
  teamId: string,
  endpointId: string,
  deliveryId: string,
) {
  return developersClient
    .post(
      `teams/${teamId}/webhook-endpoints/${endpointId}/deliveries/${deliveryId}/redeliver`,
    )
    .json<DeliveryResponse>()
}
