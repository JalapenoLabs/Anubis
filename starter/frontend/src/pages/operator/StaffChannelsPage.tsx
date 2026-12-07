// Copyright © 2026 Jalapeno Labs

// Core
import { useTranslation } from 'react-i18next'
import { PLATFORM_STAFF_CHANNEL_SUBJECT, useCurrentUser } from '@jalapenolabs/anubis'

// UI
import { Button } from '@heroui/react'
import { Link } from 'react-router'
import { AppShell } from '../../components/AppShell'
import { StaffChannelsList } from '../../components/operator/StaffChannelsList'

// Misc
import { platformRolesAllow } from '../../operator'
import { UrlTree } from '../../urls'

/**
 * The deployment's staff channels, for its operators.
 *
 * Each is a Slack or Discord channel that hears the events it chose, from
 * none. The page reads the account's platform roles only to decide what to
 * draw: an account without the grant meets the server's own refusal either way.
 */
export function StaffChannelsPage() {
  const { t } = useTranslation()
  const { user } = useCurrentUser()

  // RequireAuth guarantees a user before this page renders.
  if (!user) {
    return null
  }

  const roles = user.platformRoles
  const canRead = platformRolesAllow(roles, 'read', PLATFORM_STAFF_CHANNEL_SUBJECT)
  const canCreate = platformRolesAllow(roles, 'create', PLATFORM_STAFF_CHANNEL_SUBJECT)

  return <AppShell
    user={user}
    breadcrumbs={[{ label: t('staffChannels.title') }]}
  >
    <div className='relaxed level'>
      <h2 className='title'>{
          t('staffChannels.title')
        }</h2>
      { canRead && canCreate
        ? <Button as={Link} to={UrlTree.operatorStaffChannelNew} color='primary'>
            <span>{
                t('staffChannels.newAction')
              }</span>
          </Button>
        : null
      }
    </div>
    { canRead
      ? <StaffChannelsList canCreate={canCreate} />
      : <p className='opacity-70'>{
          t('staffChannels.noAccess')
        }</p>
    }
  </AppShell>
}
