// Copyright © 2026 Jalapeno Labs

import type {
  PlatformCredential,
  PlatformCredentialCheck,
  PlatformCredentialStatus,
} from '@jalapenolabs/anubis'
import type { ChipProps } from '@heroui/react'

// Core
import { useTranslation } from 'react-i18next'

// UI
import {
  Button,
  Chip,
  Dropdown,
  DropdownItem,
  DropdownMenu,
  DropdownSection,
  DropdownTrigger,
  Tooltip,
} from '@heroui/react'

// Misc
import { relativeTime } from '../../relativeTime'

/** How each status reads at a glance: red for what is broken, green for what works. */
const statusColor = {
  unset: 'default',
  unreadable: 'danger',
  refused: 'danger',
  expired: 'danger',
  working: 'success',
  unverified: 'default',
} as const satisfies Record<PlatformCredentialStatus, ChipProps['color']>

type Props = {
  credential: PlatformCredential
  /** What this screen's last check of it said, when it ran one. */
  lastCheck?: PlatformCredentialCheck
  canUpdate: boolean
  canClear: boolean
  isVerifying: boolean
  onSet: () => void
  onSetExpiry: () => void
  onClear: () => void
  onVerify: () => void
}

/**
 * One credential: what it is, where it stands, and what an operator can do to it.
 *
 * A secret's value is never on screen, because the server never sends it; a
 * setting's is, because it is not a secret.
 */
export function CredentialRow(props: Props) {
  const { t } = useTranslation()
  const { credential } = props
  const isSet = credential.status !== 'unset'
  // A value a provider could vouch for and has not yet is not checked; one
  // nothing can vouch for is simply set.
  const statusLabel = credential.status === 'unverified' && credential.checkable
    ? 'notChecked'
    : credential.status

  const moreActions = [
    {
      key: 'verify',
      label: t('credentials.actions.verify'),
      isShown: credential.checkable && isSet && props.canUpdate,
      onPress: props.onVerify,
    },
    {
      key: 'expiry',
      label: t('credentials.actions.setExpiry'),
      isShown: isSet && props.canUpdate,
      onPress: props.onSetExpiry,
    },
  ].filter((action) => action.isShown)
  const canClear = isSet && props.canClear

  // What is known about it, as one quiet line under its name.
  const details: string[] = []
  if (credential.expiresAt) {
    const date = new Date(credential.expiresAt).toLocaleDateString(undefined, { dateStyle: 'long' })
    details.push(
      credential.expirySource === 'provider'
        ? t('credentials.expiresStated', { date })
        : t('credentials.expires', { date }),
    )
  }
  if (credential.checkedAt) {
    details.push(t('credentials.checked', { when: relativeTime(credential.checkedAt) }))
  }
  if (isSet && credential.valueSetAt) {
    const when = relativeTime(credential.valueSetAt)
    details.push(
      credential.valueSetBy
        ? t('credentials.setBy', { when, name: credential.valueSetBy })
        : t('credentials.set', { when }),
    )
  }

  return <div className='flex flex-col gap-3 py-4 sm:flex-row sm:items-start sm:justify-between'>
    <div className='min-w-0'>
      <div className='flex flex-wrap items-center gap-2'>
        <span className='font-medium'>{
            credential.label
          }</span>
        <Tooltip content={t(`credentials.statusHelp.${statusLabel}`)}>
          <Chip size='sm' variant='flat' color={statusColor[credential.status]}>{
              t(`credentials.status.${statusLabel}`)
            }</Chip>
        </Tooltip>
        { credential.kind === 'public_setting'
          ? <Chip size='sm' variant='bordered'>{
              t('credentials.public')
            }</Chip>
          : null
        }
      </div>
      <code className='block text-tiny opacity-60'>{
          credential.name
        }</code>
      { credential.value
        ? <p className='mt-1 break-all font-mono text-small'>{
            credential.value
          }</p>
        : null
      }
      { credential.refusal
        ? <p className='mt-1 text-small text-danger'>{
            credential.refusal
          }</p>
        : null
      }
      {/* A check that got no answer records nothing, so without this line a
          press of "Check now" would seem to have done nothing at all. */}
      { props.lastCheck?.outcome === 'unavailable'
        ? <p className='mt-1 text-small text-warning'>{
            t('credentials.checkUnavailable', { message: props.lastCheck.message ?? '' })
          }</p>
        : null
      }
      { details.length
        ? <p className='mt-1 text-small opacity-70'>{
            details.join(' · ')
          }</p>
        : null
      }
    </div>
    <div className='flex shrink-0 gap-2'>
      <Button
        size='sm'
        color={isSet ? 'default' : 'primary'}
        variant={isSet ? 'flat' : 'solid'}
        isDisabled={!props.canUpdate}
        onPress={props.onSet}
      >
        <span>{
            isSet
              ? t('credentials.actions.replace')
              : t('credentials.actions.set')
          }</span>
      </Button>
      { moreActions.length || canClear
        ? <Dropdown placement='bottom-end'>
            <DropdownTrigger>
              <Button size='sm' variant='flat' isLoading={props.isVerifying}>
                <span>{
                    t('common.actions')
                  }</span>
              </Button>
            </DropdownTrigger>
            <DropdownMenu aria-label={t('credentials.actionsFor', { label: credential.label })}>
              <DropdownSection showDivider={canClear}>{
                  moreActions.map((action) => (
                    <DropdownItem key={action.key} onPress={action.onPress}>{
                        action.label
                      }</DropdownItem>
                  ))
                }</DropdownSection>
              <DropdownSection>{
                  canClear
                    ? [
                        <DropdownItem
                          key='clear'
                          className='text-danger'
                          color='danger'
                          onPress={props.onClear}
                        >{
                            t('credentials.actions.clear')
                          }</DropdownItem>,
                      ]
                    : []
                }</DropdownSection>
            </DropdownMenu>
          </Dropdown>
        : null
      }
    </div>
  </div>
}
