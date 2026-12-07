// Copyright © 2026 Jalapeno Labs

import type {
  PlatformCredential,
  PlatformCredentialCheck,
  PlatformCredentialValue,
} from '@jalapenolabs/anubis'

// Core
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { usePlatformCredentials } from '@jalapenolabs/anubis'

// UI
import { Button, Card, CardBody, CardHeader, Spinner } from '@heroui/react'
import { ClearCredentialModal } from './ClearCredentialModal'
import { CredentialExpiryModal } from './CredentialExpiryModal'
import { CredentialRow } from './CredentialRow'
import { SetCredentialModal } from './SetCredentialModal'

// Misc
import { platformApi } from '../../api'

type Props = {
  /** Whether the account may set, check, and date a credential. */
  canUpdate: boolean
  /** Whether the account may clear one. */
  canClear: boolean
}

/** Which dialog is open, and for which credential. */
type Editing =
  | { kind: 'value', credential: PlatformCredential }
  | { kind: 'expiry', credential: PlatformCredential }
  | { kind: 'clear', credential: PlatformCredential }

/**
 * Every declared credential, one card per group, in the order they are declared.
 *
 * What does not fit together (a relay with no sender, a webhook secret with no
 * key) heads the page, because each one is something switched off that the
 * operator would otherwise have to go looking for.
 */
export function CredentialsList(props: Props) {
  const { t } = useTranslation()
  const credentials = usePlatformCredentials(platformApi)
  const [ editing, setEditing ] = useState<Editing | null>(null)
  const [ verifying, setVerifying ] = useState<string | null>(null)
  // Keyed by name; a check of a value since replaced or cleared is undefined,
  // because it says nothing about what is stored now.
  const [ lastChecks, setLastChecks ] = useState<Record<string, PlatformCredentialCheck | undefined>>({})

  if (credentials.isLoading) {
    return <Spinner />
  }

  if (credentials.error) {
    return <Card className='relaxed'>
      <CardBody className='level'>
        <p className='opacity-80'>{
            t('credentials.loadFailed')
          }</p>
        <Button variant='flat' onPress={credentials.refresh}>
          <span>{
              t('common.tryAgain')
            }</span>
        </Button>
      </CardBody>
    </Card>
  }

  // One pass, keeping the catalog's order both across groups and inside each.
  const groups = new Map<string, PlatformCredential[]>()
  for (const credential of credentials.overview.credentials) {
    const group = groups.get(credential.group) ?? []
    group.push(credential)
    groups.set(credential.group, group)
  }

  async function onVerify(credential: PlatformCredential) {
    setVerifying(credential.name)
    try {
      const change = await credentials.verify(credential.name)
      if (change.check) {
        const check = change.check
        setLastChecks((checks) => ({ ...checks, [credential.name]: check }))
      }
    }
    catch (error) {
      // The row keeps the state it had, which is still the truth; the failure
      // is the request's, not the credential's.
      console.debug('checking a credential failed', credential.name, error)
    }
    finally {
      setVerifying(null)
    }
  }

  async function onSave(name: string, value: PlatformCredentialValue) {
    const change = await credentials.set(name, value)
    setLastChecks((checks) => ({ ...checks, [name]: undefined }))
    return change
  }

  async function onClear(name: string) {
    const change = await credentials.clear(name)
    setLastChecks((checks) => ({ ...checks, [name]: undefined }))
    return change
  }

  return <>
    { credentials.overview.problems.length
      ? <Card className='relaxed border-1 border-warning'>
          <CardHeader>
            <h3 className='subtitle'>{
                t('credentials.problemsTitle')
              }</h3>
          </CardHeader>
          <CardBody>
            <ul className='list-disc pl-5'>{
                credentials.overview.problems.map((problem) => (
                  <li key={problem} className='compact'>{
                      problem
                    }</li>
                ))
              }</ul>
          </CardBody>
        </Card>
      : null
    }
    {
      [ ...groups.entries() ].map(([ group, members ]) => (
        <Card key={group} className='relaxed'>
          <CardHeader>
            <h3 className='subtitle'>{
                group
              }</h3>
          </CardHeader>
          <CardBody className='divide-y divide-default-200 py-0'>{
              members.map((credential) => (
                <CredentialRow
                  key={credential.name}
                  credential={credential}
                  lastCheck={lastChecks[credential.name]}
                  canUpdate={props.canUpdate}
                  canClear={props.canClear}
                  isVerifying={verifying === credential.name}
                  onSet={() => setEditing({ kind: 'value', credential })}
                  onSetExpiry={() => setEditing({ kind: 'expiry', credential })}
                  onClear={() => setEditing({ kind: 'clear', credential })}
                  onVerify={() => onVerify(credential)}
                />
              ))
            }</CardBody>
        </Card>
      ))
    }
    <SetCredentialModal
      credential={editing?.kind === 'value' ? editing.credential : null}
      onSave={onSave}
      onClose={() => setEditing(null)}
    />
    <CredentialExpiryModal
      credential={editing?.kind === 'expiry' ? editing.credential : null}
      onSave={credentials.setExpiry}
      onClose={() => setEditing(null)}
    />
    <ClearCredentialModal
      credential={editing?.kind === 'clear' ? editing.credential : null}
      onClear={onClear}
      onClose={() => setEditing(null)}
    />
  </>
}
