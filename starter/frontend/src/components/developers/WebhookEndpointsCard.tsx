// Copyright © 2026 Jalapeno Labs

import type { WebhookEndpoint, WebhookFormat } from '../../api/routes/webhookRoutes'

// Core
import { useState } from 'react'
import { useForm } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import useSWR from 'swr'
import { getApiErrorMessage } from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Card,
  CardBody,
  Switch,
  Table,
  TableBody,
  TableCell,
  TableColumn,
  TableHeader,
  TableRow,
} from '@heroui/react'
import { ButtonsField, TextAreaField, TextField } from '@jalapenolabs/anubis'
import { WebhookDeliveriesModal } from './WebhookDeliveriesModal'
import { WebhookSecretModal } from './WebhookSecretModal'

// Utility
import { zodResolver } from '@hookform/resolvers/zod'
import { z } from 'zod'

// Misc
import {
  createWebhookEndpoint,
  deleteWebhookEndpoint,
  listWebhookEndpoints,
  listWebhookEvents,
  sendWebhookTest,
  updateWebhookEndpoint,
} from '../../api/routes/webhookRoutes'
import { WEBHOOK_FORMATS, isEventType, parseEventTypes } from '../../webhooks'

const subscribeSchema = z.object({
  // Deliberately not a full URL parser: the server owns the rule (https, and
  // no credentials) and answers with the reason. This only stops the obvious.
  url: z.string().trim().regex(/^https?:\/\/\S+$/),
  description: z.string().trim(),
  // Which event types exist depends on what the application declares, which
  // arrives over the network, so membership is checked in the component.
  eventTypes: z
    .string()
    .trim()
    .refine((value) => parseEventTypes(value).length > 0),
  format: z.enum(WEBHOOK_FORMATS),
})

type SubscribeFormValues = z.infer<typeof subscribeSchema>
const resolver = zodResolver(subscribeSchema)

/** What each format's address looks like, shown before anything is typed. */
const urlPlaceholders = {
  json: 'https://example.com/webhooks/anubis',
  discord: 'https://discord.com/api/webhooks/…',
  slack: 'https://hooks.slack.com/services/…',
} as const satisfies Record<WebhookFormat, string>

type Props = {
  teamId: string
  /** Only a team admin may subscribe endpoints, exactly as the API decides. */
  canManage: boolean
}

/**
 * A team's outgoing webhook subscriptions: subscribe, pause, test, inspect, remove.
 *
 * Deliveries live one click away rather than on this card, because the list a
 * team reads day to day is "where do my events go", and the log is what they
 * open when one of them did not arrive.
 */
export function WebhookEndpointsCard(props: Props) {
  const { t } = useTranslation()

  const endpoints = useSWR(
    [ 'webhook-endpoints', props.teamId ],
    () => listWebhookEndpoints(props.teamId),
  )
  const events = useSWR(
    [ 'webhook-events', props.teamId ],
    () => listWebhookEvents(props.teamId),
    // A failed read is shown with a retry the person presses, never retried
    // behind their back.
    { shouldRetryOnError: false },
  )
  const [ freshSecret, setFreshSecret ] = useState<string | null>(null)
  const [ inspecting, setInspecting ] = useState<WebhookEndpoint | null>(null)
  const [ busyId, setBusyId ] = useState<string | null>(null)

  const form = useForm<SubscribeFormValues>({
    resolver,
    mode: 'onChange',
    defaultValues: {
      url: '',
      description: '',
      eventTypes: '',
      format: 'json',
    },
  })

  const declaredEvents = events.data?.webhook_events.map((event) => event.event_type) ?? []
  // Until the application's events have loaded, nothing typed can be called
  // unknown: the server stays the authority, and answers with the reason.
  const unknownEvents = events.data
    ? parseEventTypes(form.watch('eventTypes'))
      .filter((candidate) => !isEventType(candidate, declaredEvents))
    : []
  const formatLabels = {
    json: t('developers.webhooks.formats.json'),
    discord: t('developers.webhooks.formats.discord'),
    slack: t('developers.webhooks.formats.slack'),
  } as const satisfies Record<WebhookFormat, string>

  const onSubscribe = form.handleSubmit(async (data) => {
    form.clearErrors('root')
    try {
      const created = await createWebhookEndpoint(props.teamId, {
        url: data.url.trim(),
        description: data.description.trim() || undefined,
        event_types: parseEventTypes(data.eventTypes),
        format: data.format,
      })
      form.reset({ url: '', description: '', eventTypes: '', format: data.format })
      setFreshSecret(created.secret)
      await endpoints.mutate()
    }
    catch (error) {
      console.debug('subscribing a webhook endpoint failed', error)
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
  })

  async function onSetActive(endpoint: WebhookEndpoint, active: boolean) {
    setBusyId(endpoint.id)
    form.clearErrors('root')
    try {
      await updateWebhookEndpoint(props.teamId, endpoint.id, { active })
      await endpoints.mutate()
    }
    catch (error) {
      console.debug('pausing or resuming a webhook endpoint failed', error)
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
    finally {
      setBusyId(null)
    }
  }

  async function onSendTest(endpoint: WebhookEndpoint) {
    setBusyId(endpoint.id)
    form.clearErrors('root')
    try {
      await sendWebhookTest(props.teamId, endpoint.id)
      // The test reads in the delivery log like any other event, so that is
      // where the person goes to see whether it arrived.
      setInspecting(endpoint)
    }
    catch (error) {
      console.debug('sending a webhook test failed', error)
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
    finally {
      setBusyId(null)
    }
  }

  async function onDelete(endpoint: WebhookEndpoint) {
    setBusyId(endpoint.id)
    form.clearErrors('root')
    try {
      await deleteWebhookEndpoint(props.teamId, endpoint.id)
      await endpoints.mutate()
    }
    catch (error) {
      console.debug('deleting a webhook endpoint failed', error)
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
    finally {
      setBusyId(null)
    }
  }

  return <Card className='relaxed p-2'>
    <CardBody>
      <h3 className='compact text-xl font-semibold'>{
          t('developers.webhooks.title')
        }</h3>
      <p className='compact opacity-70'>{
          t('developers.webhooks.subtitle')
        }</p>
      {/* `removeWrapper` drops HeroUI's own scroll container along with its
          card chrome, so the table needs one of its own: without it a narrow
          viewport clips the last columns against the card's edge, and the row
          actions in them cannot be reached at all. */}
      <div className='relaxed overflow-x-auto'>
        <Table
          removeWrapper
          aria-label={t('developers.webhooks.title')}
        >
          <TableHeader>
            <TableColumn>{
                t('developers.webhooks.url')
              }</TableColumn>
            <TableColumn>{
                t('developers.webhooks.format')
              }</TableColumn>
            <TableColumn>{
                t('developers.webhooks.events')
              }</TableColumn>
            <TableColumn>{
                t('developers.webhooks.active')
              }</TableColumn>
            <TableColumn>{
                t('common.actions')
              }</TableColumn>
          </TableHeader>
          <TableBody
            items={endpoints.data?.webhook_endpoints ?? []}
            isLoading={endpoints.isLoading}
            emptyContent={t('developers.webhooks.empty')}
          >
            {
              (endpoint: WebhookEndpoint) => (
                <TableRow key={endpoint.id}>
                  <TableCell>
                    <span className='block break-all'>{
                        endpoint.url
                      }</span>
                    { endpoint.description
                      ? <span className='block text-small opacity-70'>{
                          endpoint.description
                        }</span>
                      : null
                    }
                  </TableCell>
                  <TableCell className='whitespace-nowrap'>{
                      formatLabels[endpoint.format]
                    }</TableCell>
                  <TableCell className='opacity-80'>{
                      endpoint.event_types.join(', ')
                    }</TableCell>
                  <TableCell>
                    <Switch
                      size='sm'
                      isSelected={endpoint.active}
                      isDisabled={!props.canManage || busyId === endpoint.id}
                      aria-label={t('developers.webhooks.active')}
                      onValueChange={(active) => onSetActive(endpoint, active)}
                    />
                  </TableCell>
                  <TableCell>
                    <div className='level-left gap-2'>
                      {/* `flat` rather than `light`: a neutral row action with
                          no background and no color is indistinguishable from
                          the cell text beside it. */}
                      <Button
                        size='sm'
                        variant='flat'
                        onPress={() => setInspecting(endpoint)}
                      >
                        <span>{
                            t('developers.webhooks.viewDeliveries')
                          }</span>
                      </Button>
                      <Button
                        size='sm'
                        variant='flat'
                        isDisabled={!props.canManage || Boolean(busyId)}
                        onPress={() => onSendTest(endpoint)}
                      >
                        <span>{
                            t('developers.webhooks.sendTest')
                          }</span>
                      </Button>
                      <Button
                        size='sm'
                        variant='light'
                        color='danger'
                        isDisabled={!props.canManage || Boolean(busyId)}
                        isLoading={busyId === endpoint.id}
                        onPress={() => onDelete(endpoint)}
                      >
                        <span>{
                            t('common.delete')
                          }</span>
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              )
            }
          </TableBody>
        </Table>
      </div>
      { props.canManage
        ? <form onSubmit={onSubscribe}>
            <div className='compact'>
              <ButtonsField
                control={form.control}
                name='format'
                label={t('developers.webhooks.formatLabel')}
                help={t(`developers.webhooks.formatHelp.${form.watch('format')}`)}
                options={WEBHOOK_FORMATS.map((format) => ({
                  value: format,
                  label: formatLabels[format],
                }))}
                isRequired
              />
            </div>
            <div className='compact'>
              <TextField
                control={form.control}
                name='url'
                label={t('developers.webhooks.urlLabel')}
                help={t('developers.webhooks.urlHelp')}
                placeholder={urlPlaceholders[form.watch('format')]}
                isRequired
                className='w-full'
              />
            </div>
            <div className='compact'>
              <TextField
                control={form.control}
                name='description'
                label={t('developers.webhooks.descriptionLabel')}
                className='w-full'
              />
            </div>
            <div className='compact'>
              <TextAreaField
                control={form.control}
                name='eventTypes'
                label={t('developers.webhooks.eventsLabel')}
                help={
                  declaredEvents.length
                    ? t('developers.webhooks.eventsHelpDeclared', {
                        declared: declaredEvents.join(', '),
                      })
                    : t('developers.webhooks.eventsHelp')
                }
                placeholder='project.created, project.updated'
                isRequired
                className='w-full'
              />
              { events.error
                ? <div className='mt-1 level-left gap-2'>
                    <span className='text-small text-danger'>{
                        t('developers.webhooks.eventsUnavailable')
                      }</span>
                    <Button
                      size='sm'
                      variant='light'
                      isLoading={events.isValidating}
                      onPress={() => events.mutate()}
                    >
                      <span>{
                          t('developers.webhooks.eventsRetry')
                        }</span>
                    </Button>
                  </div>
                : null
              }
              { unknownEvents.length
                ? <p className='mt-1 text-small text-danger'>{
                    t('developers.webhooks.unknownEvents', {
                      count: unknownEvents.length,
                      events: unknownEvents.join(', '),
                    })
                  }</p>
                : null
              }
            </div>
            <div className='level-right'>
              <Button
                type='submit'
                color='primary'
                isDisabled={
                  !form.formState.isValid
                  || Boolean(unknownEvents.length)
                  || form.formState.isSubmitting
                }
                isLoading={form.formState.isSubmitting}
              >
                <span>{
                    t('developers.webhooks.subscribeAction')
                  }</span>
              </Button>
            </div>
          </form>
        : <p className='opacity-70'>{
            t('developers.webhooks.adminOnly')
          }</p>
      }
      { form.formState.errors.root
        ? <p className='mt-2 text-danger'>{
            form.formState.errors.root.message
          }</p>
        : null
      }
      <WebhookSecretModal
        secret={freshSecret}
        onClose={() => setFreshSecret(null)}
      />
      <WebhookDeliveriesModal
        teamId={props.teamId}
        endpoint={inspecting}
        onClose={() => setInspecting(null)}
      />
    </CardBody>
  </Card>
}
