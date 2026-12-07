// Copyright © 2026 Jalapeno Labs

import type { StaffChannel, StaffChannelChanges, StaffChannelEvent } from '@jalapenolabs/anubis'
import type { StaffChannelFormValues } from '../../staffChannels'

// Core
import { useEffect, useState } from 'react'
import { useForm, useWatch } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import { Navigate, useNavigate, useParams } from 'react-router'
import {
  PLATFORM_STAFF_CHANNEL_SUBJECT,
  getApiErrorMessage,
  useCurrentUser,
  usePlatformStaffChannels,
} from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Card,
  CardBody,
  Chip,
  Dropdown,
  DropdownItem,
  DropdownMenu,
  DropdownSection,
  DropdownTrigger,
  Spinner,
  Tooltip,
} from '@heroui/react'
import { TextField } from '@jalapenolabs/anubis'
import { AppShell } from '../../components/AppShell'
import { DeleteStaffChannelModal } from '../../components/operator/DeleteStaffChannelModal'
import { StaffChannelDeliveries } from '../../components/operator/StaffChannelDeliveries'
import { StaffChannelEventsField } from '../../components/operator/StaffChannelEventsField'

// Utility
import { zodResolver } from '@hookform/resolvers/zod'

// Misc
import { platformApi } from '../../api'
import { platformRolesAllow } from '../../operator'
import { staffChannelSchema } from '../../staffChannels'
import { UrlTree } from '../../urls'

const resolver = zodResolver(staffChannelSchema)

/**
 * One staff channel: its name, address, and events, saved in the top right;
 * a test message, pausing, and removing it under Actions; and its delivery log.
 */
export function StaffChannelPage() {
  const { t } = useTranslation()
  const { user } = useCurrentUser()
  const { channelId = '' } = useParams()
  const staffChannels = usePlatformStaffChannels(platformApi)

  // RequireAuth guarantees a user before this page renders.
  if (!user) {
    return null
  }

  const roles = user.platformRoles
  if (!platformRolesAllow(roles, 'read', PLATFORM_STAFF_CHANNEL_SUBJECT)) {
    return <AppShell user={user}>
      <p className='opacity-70'>{
          t('staffChannels.noAccess')
        }</p>
    </AppShell>
  }

  if (staffChannels.isLoading) {
    return <AppShell user={user}>
      <Spinner />
    </AppShell>
  }

  // A list that failed to load says so, rather than reading as a channel
  // that is gone.
  if (staffChannels.error) {
    return <AppShell user={user}>
      <Card className='relaxed'>
        <CardBody className='level'>
          <p className='opacity-80'>{
              t('staffChannels.loadFailed')
            }</p>
          <Button variant='flat' onPress={staffChannels.refresh}>
            <span>{
                t('common.tryAgain')
              }</span>
          </Button>
        </CardBody>
      </Card>
    </AppShell>
  }

  const channel = staffChannels.channels.find((candidate) => candidate.id === channelId)
  if (!channel) {
    // A channel removed meanwhile, or never this deployment's: one level up.
    return <Navigate to={UrlTree.operatorStaffChannels} replace />
  }

  return <AppShell
    user={user}
    breadcrumbs={[
      { label: t('staffChannels.title'), to: UrlTree.operatorStaffChannels },
      { label: channel.name },
    ]}
  >
    <EditStaffChannel
      key={channel.id}
      channel={channel}
      events={staffChannels.events}
      canUpdate={platformRolesAllow(roles, 'update', PLATFORM_STAFF_CHANNEL_SUBJECT)}
      canDelete={platformRolesAllow(roles, 'destroy', PLATFORM_STAFF_CHANNEL_SUBJECT)}
      onUpdate={staffChannels.update}
      onDelete={staffChannels.remove}
      onSendTest={staffChannels.sendTest}
    />
  </AppShell>
}

type EditProps = {
  channel: StaffChannel
  events: StaffChannelEvent[]
  canUpdate: boolean
  canDelete: boolean
  onUpdate: (channelId: string, changes: StaffChannelChanges) => Promise<StaffChannel>
  onDelete: (channelId: string) => Promise<void>
  onSendTest: (channelId: string) => Promise<unknown>
}

/** The form itself, mounted once the channel is known so it starts from it. */
function EditStaffChannel(props: EditProps) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { channel } = props
  const [ notice, setNotice ] = useState<string | null>(null)
  const [ errorMessage, setErrorMessage ] = useState<string | null>(null)
  const [ isActing, setIsActing ] = useState(false)
  const [ isDeleting, setIsDeleting ] = useState(false)
  // Moved after a test is queued, so the log reads it at once.
  const [ logVersion, setLogVersion ] = useState(0)

  const form = useForm<StaffChannelFormValues>({
    resolver,
    mode: 'onChange',
    defaultValues: {
      name: channel.name,
      kind: channel.kind,
      address: channel.address,
      eventTypes: channel.eventTypes,
    },
  })
  const name = useWatch({ control: form.control, name: 'name' })
  const address = useWatch({ control: form.control, name: 'address' })
  const eventTypes = useWatch({ control: form.control, name: 'eventTypes' })

  // A save, a pause, or another operator's edit changes the channel
  // underneath the form; untouched fields follow what the server has, and
  // fields the operator is still editing keep their text.
  const { reset } = form
  useEffect(() => {
    reset({
      name: channel.name,
      kind: channel.kind,
      address: channel.address,
      eventTypes: channel.eventTypes,
    }, { keepDirtyValues: true })
  }, [ channel, reset ])

  const onSave = form.handleSubmit(async (values) => {
    setNotice(null)
    setErrorMessage(null)
    try {
      // The address it shows, sent back unchanged, keeps the one it has.
      await props.onUpdate(channel.id, {
        name: values.name.trim(),
        address: values.address.trim(),
        eventTypes: values.eventTypes,
      })
      setNotice(t('staffChannels.saved'))
    }
    catch (error) {
      console.debug('saving a staff channel failed', error)
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
    }
  })

  async function act(action: () => Promise<unknown>, done: string) {
    setNotice(null)
    setErrorMessage(null)
    setIsActing(true)
    try {
      await action()
      setNotice(done)
    }
    catch (error) {
      console.debug('a staff channel action failed', error)
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
    }
    finally {
      setIsActing(false)
    }
  }

  function onAction(key: string | number) {
    const actions = {
      test: () => act(async () => {
        await props.onSendTest(channel.id)
        setLogVersion((version) => version + 1)
      }, t('staffChannels.testQueued')),
      pause: () => act(() => props.onUpdate(channel.id, { active: false }), t('staffChannels.paused')),
      resume: () => act(() => props.onUpdate(channel.id, { active: true }), t('staffChannels.resumed')),
      delete: () => setIsDeleting(true),
    } as const
    const run = actions[String(key) as keyof typeof actions]
    if (!run) {
      console.debug('an unknown staff channel action was chosen', key)
      return
    }
    void run()
  }

  // Measured against the channel as the server has it, not the form's own
  // dirty flag: an edit kept across a pause is still unsaved, and a save that
  // landed leaves nothing to save.
  const hasChanges = name.trim() !== channel.name
    || address.trim() !== channel.address
    || eventTypes.join('\n') !== channel.eventTypes.join('\n')
  const saveDisabledReason = hasChanges
    ? null
    : t('staffChannels.nothingChanged')

  return <>
    <form onSubmit={onSave} className='relaxed'>
      <div className='relaxed level'>
        <h2 className='title flex items-center gap-3'>
          <span>{
              channel.name
            }</span>
          <Chip
            size='sm'
            variant='flat'
            color={channel.active
              ? 'success'
              : channel.pauseReason
                ? 'danger'
                : 'default'}
          >{
              channel.active
                ? t('staffChannels.status.live')
                : t('staffChannels.status.paused')
            }</Chip>
        </h2>
        <div className='flex items-center gap-2'>
          { props.canUpdate
            ? <Tooltip content={saveDisabledReason} isDisabled={!saveDisabledReason}>
                <div>
                  <Button
                    type='submit'
                    color='primary'
                    isDisabled={!hasChanges || !form.formState.isValid || form.formState.isSubmitting}
                    isLoading={form.formState.isSubmitting}
                  >
                    <span>{
                        t('common.save')
                      }</span>
                  </Button>
                </div>
              </Tooltip>
            : null
          }
          { props.canUpdate || props.canDelete
            ? <Dropdown>
                <DropdownTrigger>
                  <Button variant='bordered' isLoading={isActing}>
                    <span>{
                        t('common.actions')
                      }</span>
                  </Button>
                </DropdownTrigger>
                <DropdownMenu
                  aria-label={t('common.actions')}
                  disabledKeys={[
                    ...props.canUpdate ? [] : [ 'test', 'pause', 'resume' ],
                    ...props.canDelete ? [] : [ 'delete' ],
                  ]}
                  onAction={onAction}
                >
                  <DropdownSection showDivider>
                    <DropdownItem key='test'>{
                        t('staffChannels.actions.test')
                      }</DropdownItem>
                    { channel.active
                      ? <DropdownItem key='pause'>{
                          t('staffChannels.actions.pause')
                        }</DropdownItem>
                      : <DropdownItem key='resume'>{
                          t('staffChannels.actions.resume')
                        }</DropdownItem>
                    }
                  </DropdownSection>
                  <DropdownSection>
                    <DropdownItem key='delete' className='text-danger' color='danger'>{
                        t('staffChannels.actions.delete')
                      }</DropdownItem>
                  </DropdownSection>
                </DropdownMenu>
              </Dropdown>
            : null
          }
        </div>
      </div>
      { channel.pauseReason
        ? <Card className='relaxed border-1 border-danger'>
            <CardBody>
              <p>{
                  t('staffChannels.pausedBecause', { reason: channel.pauseReason })
                }</p>
            </CardBody>
          </Card>
        : null
      }
      <Card className='relaxed p-2'>
        <CardBody>
          <p className='compact text-small opacity-70'>{
              t(`staffChannels.kinds.${channel.kind}`)
            }</p>
          <div className='compact'>
            <TextField
              control={form.control}
              name='name'
              label={t('staffChannels.form.name')}
              autoComplete='off'
              isRequired
              isReadOnly={!props.canUpdate}
              className='w-full'
            />
          </div>
          <div className='compact'>
            <TextField
              control={form.control}
              name='address'
              label={t('staffChannels.form.address')}
              help={t('staffChannels.form.addressReplace')}
              autoComplete='off'
              isRequired
              isReadOnly={!props.canUpdate}
              className='w-full'
            />
          </div>
          <div className='compact'>
            <StaffChannelEventsField
              id='staff-channel-events'
              events={props.events}
              value={eventTypes}
              isDisabled={!props.canUpdate || form.formState.isSubmitting}
              onChange={(chosen) => form.setValue('eventTypes', chosen, {
                shouldDirty: true,
                shouldValidate: true,
              })}
            />
          </div>
          { errorMessage
            ? <p className='mt-4 text-danger'>{
                errorMessage
              }</p>
            : null
          }
          { notice
            ? <p className='mt-4 opacity-80'>{
                notice
              }</p>
            : null
          }
        </CardBody>
      </Card>
    </form>
    <StaffChannelDeliveries channelId={channel.id} version={logVersion} />
    <DeleteStaffChannelModal
      channel={isDeleting ? channel : null}
      onClose={() => setIsDeleting(false)}
      onDelete={async (channelId) => {
        await props.onDelete(channelId)
        navigate(UrlTree.operatorStaffChannels, { replace: true })
      }}
    />
  </>
}
