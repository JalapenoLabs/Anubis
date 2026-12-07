// Copyright © 2026 Jalapeno Labs

import type { StaffChannelFormValues } from '../../staffChannels'

// Core
import { useState } from 'react'
import { useForm, useWatch } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'
import {
  PLATFORM_STAFF_CHANNEL_SUBJECT,
  getApiErrorMessage,
  useCurrentUser,
  usePlatformStaffChannels,
} from '@jalapenolabs/anubis'

// UI
import { Button, Card, CardBody } from '@heroui/react'
import { Link } from 'react-router'
import { ButtonsField, TextField } from '@jalapenolabs/anubis'
import { AppShell } from '../../components/AppShell'
import { StaffChannelEventsField } from '../../components/operator/StaffChannelEventsField'

// Utility
import { zodResolver } from '@hookform/resolvers/zod'

// Misc
import { platformApi } from '../../api'
import { platformRolesAllow } from '../../operator'
import { STAFF_CHANNEL_KINDS, addressPlaceholders, staffChannelSchema } from '../../staffChannels'
import { UrlTree, getOperatorStaffChannelUrl } from '../../urls'

const resolver = zodResolver(staffChannelSchema)

/**
 * Adding a staff channel, on a page of its own.
 *
 * The address is pasted once and sealed: the server never hands it back, and
 * shows it from then on with its token hidden. The new channel opens next,
 * where its test message is one press away.
 */
export function NewStaffChannelPage() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const { user } = useCurrentUser()
  const staffChannels = usePlatformStaffChannels(platformApi)
  const [ errorMessage, setErrorMessage ] = useState<string | null>(null)

  const form = useForm<StaffChannelFormValues>({
    resolver,
    mode: 'onChange',
    defaultValues: {
      name: '',
      kind: 'slack',
      address: '',
      eventTypes: [],
    },
  })
  const kind = useWatch({ control: form.control, name: 'kind' })
  const eventTypes = useWatch({ control: form.control, name: 'eventTypes' })

  // RequireAuth guarantees a user before this page renders.
  if (!user) {
    return null
  }

  if (!platformRolesAllow(user.platformRoles, 'create', PLATFORM_STAFF_CHANNEL_SUBJECT)) {
    return <AppShell user={user}>
      <p className='opacity-70'>{
          t('staffChannels.noAccess')
        }</p>
    </AppShell>
  }

  const onSubmit = form.handleSubmit(async (draft) => {
    setErrorMessage(null)
    try {
      const created = await staffChannels.create({
        name: draft.name.trim(),
        kind: draft.kind,
        address: draft.address.trim(),
        eventTypes: draft.eventTypes,
      })
      navigate(getOperatorStaffChannelUrl(created.id))
    }
    catch (error) {
      console.debug('adding a staff channel failed', error)
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
    }
  })

  return <AppShell
    user={user}
    breadcrumbs={[
      { label: t('staffChannels.title'), to: UrlTree.operatorStaffChannels },
      { label: t('staffChannels.newTitle') },
    ]}
  >
    <h2 className='relaxed title'>{
        t('staffChannels.newTitle')
      }</h2>
    <form onSubmit={onSubmit}>
      <Card className='relaxed p-2'>
        <CardBody>
          <div className='compact'>
            <ButtonsField
              control={form.control}
              name='kind'
              label={t('staffChannels.form.service')}
              options={STAFF_CHANNEL_KINDS.map((option) => ({
                value: option,
                label: t(`staffChannels.kinds.${option}`),
              }))}
              isRequired
            />
          </div>
          <div className='compact'>
            <TextField
              control={form.control}
              name='name'
              label={t('staffChannels.form.name')}
              autoFocus
              autoComplete='off'
              isRequired
              className='w-full'
            />
          </div>
          <div className='compact'>
            <TextField
              control={form.control}
              name='address'
              label={t('staffChannels.form.address')}
              help={t(`staffChannels.form.addressHelp.${kind}`)}
              placeholder={addressPlaceholders[kind]}
              autoComplete='off'
              isRequired
              className='w-full'
            />
          </div>
          <div className='compact'>
            <StaffChannelEventsField
              id='staff-channel-events'
              events={staffChannels.events}
              value={eventTypes}
              isDisabled={form.formState.isSubmitting}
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
        </CardBody>
      </Card>
      <div className='level'>
        <Button as={Link} to={UrlTree.operatorStaffChannels} variant='bordered'>
          <span>{
              t('staffChannels.back')
            }</span>
        </Button>
        <Button
          type='submit'
          color='primary'
          isDisabled={!form.formState.isValid || form.formState.isSubmitting}
          isLoading={form.formState.isSubmitting}
        >
          <span>{
              t('staffChannels.createAction')
            }</span>
        </Button>
      </div>
    </form>
  </AppShell>
}
