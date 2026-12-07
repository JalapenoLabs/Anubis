// Copyright © 2026 Jalapeno Labs

// Core
import { useTranslation } from 'react-i18next'
import { PLATFORM_CREDENTIAL_SUBJECT, useCurrentUser } from '@jalapenolabs/anubis'

// UI
import { AppShell } from '../../components/AppShell'
import { CredentialsList } from '../../components/operator/CredentialsList'

// Misc
import { platformRolesAllow } from '../../operator'

/**
 * The deployment's credentials, for its operators.
 *
 * Every secret the deployment holds (Stripe's keys, the mail relay, sign-in
 * providers, the token error reports are filed with) is replaced here rather
 * than in the environment, and every process uses a new value at once. The
 * page reads the account's platform roles only to decide what to draw: an
 * account without the grant meets the server's own refusal either way.
 */
export function CredentialsPage() {
  const { t } = useTranslation()
  const { user } = useCurrentUser()

  // RequireAuth guarantees a user before this page renders.
  if (!user) {
    return null
  }

  const roles = user.platformRoles
  const canRead = platformRolesAllow(roles, 'read', PLATFORM_CREDENTIAL_SUBJECT)

  return <AppShell
    user={user}
    breadcrumbs={[{ label: t('credentials.title') }]}
  >
    <div className='relaxed'>
      <h2 className='title'>{
          t('credentials.title')
        }</h2>
    </div>
    { canRead
      ? <CredentialsList
          canUpdate={platformRolesAllow(roles, 'update', PLATFORM_CREDENTIAL_SUBJECT)}
          canClear={platformRolesAllow(roles, 'destroy', PLATFORM_CREDENTIAL_SUBJECT)}
        />
      : <p className='opacity-70'>{
          t('credentials.noAccess')
        }</p>
    }
  </AppShell>
}
