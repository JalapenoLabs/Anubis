// Copyright © 2026 Jalapeno Labs

import type { PendingLegalDocument } from '../api/types'

// Core
import { useState } from 'react'

// User interface
import { Button, Modal, ModalBody, ModalContent, ModalFooter, ModalHeader } from '@heroui/react'

// Misc
import { getApiErrorCode, getApiErrorMessage, LEGAL_VERSION_OUTDATED } from '../api/errors'
import { useAnubisApi } from '../react/AnubisProvider'
import { useOptionalRealtime } from '../react/RealtimeProvider'
import { useCurrentUser } from '../react/useCurrentUser'
import { defaultLegalHref } from './navigation'

/** The modal's own strings; English by default. */
export type LegalAcceptanceModalLabels = {
  title: string
  /** What the modal says, given the pending documents' titles. */
  body: (titles: readonly string[]) => string
  /** The accept button, given how many documents it accepts. */
  accept: (count: number) => string
  signOut: string
  /** Shown when a newer version was published while the modal was open. */
  outdated: string
  /** Shown when accepting failed and the server gave no message. */
  failed: string
}

type Props = {
  labels?: Partial<LegalAcceptanceModalLabels>
  /** Where a document is read. Defaults to `/legal/<slug>`. */
  hrefFor?: (document: PendingLegalDocument) => string
  /** Runs after signing out, to send the browser somewhere the shell chooses. */
  onSignedOut?: () => void
}

const DEFAULT_LABELS: LegalAcceptanceModalLabels = {
  title: 'Please read these before carrying on',
  body: englishBody,
  accept: englishAccept,
  signOut: 'Sign out',
  outdated: 'A newer version was just published. Read it, then accept again.',
  failed: 'Accepting failed. Try again in a moment.',
}


/**
 * Holds the app until the signed-in person accepts the current legal documents.
 *
 * It opens whenever the current user has `pendingLegalDocuments`, which `me`
 * reports after a new version is published or for an account created without
 * a sign-up form, and it cannot be dismissed: no close button, and Escape and
 * a click outside do nothing, because the server refuses every other request
 * until it is answered. The only ways out are accepting and signing out.
 * Mount it once, anywhere under `AnubisProvider`; it renders nothing while
 * there is nothing to accept.
 */
export function LegalAcceptanceModal(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const api = useAnubisApi()
  const realtime = useOptionalRealtime()
  const { user, refresh } = useCurrentUser()
  const [ isSubmitting, setIsSubmitting ] = useState(false)
  const [ problem, setProblem ] = useState<string | null>(null)
  const hrefFor = props.hrefFor ?? defaultLegalHref

  const pending = user?.pendingLegalDocuments ?? []
  if (!pending.length) {
    return null
  }

  async function onAccept() {
    setIsSubmitting(true)
    setProblem(null)
    const acceptedAt = new Date().toISOString()
    try {
      await api.acceptLegalDocuments(pending.map((document) => ({
        document: document.key,
        version: document.version,
        acceptedAt,
      })))
      // The event stream was refused while the gate held the account, and a
      // refused stream does not ask again on its own.
      realtime?.reconnect()
      await refresh()
    }
    catch (error) {
      if (getApiErrorCode(error) === LEGAL_VERSION_OUTDATED) {
        setProblem(labels.outdated)
        await refresh()
        return
      }
      console.warn('Accepting the legal documents failed', error)
      setProblem(getApiErrorMessage(error) ?? labels.failed)
    }
    finally {
      setIsSubmitting(false)
    }
  }

  async function onSignOut() {
    try {
      await api.logout()
    }
    catch (error) {
      console.warn('Signing out from the legal acceptance modal failed', error)
    }
    await refresh(null, { revalidate: false })
    props.onSignedOut?.()
  }

  return <Modal
    isOpen
    hideCloseButton
    isDismissable={false}
    isKeyboardDismissDisabled
    placement='center'
  >
    <ModalContent>
      <ModalHeader>{
        labels.title
      }</ModalHeader>
      <ModalBody>
        <p className='opacity-80'>{
          labels.body(pending.map((document) => document.title))
        }</p>
        <ul className='flex flex-wrap gap-x-4 gap-y-1'>
          { pending.map((document) => <li key={document.key}>
            <a
              href={hrefFor(document)}
              target='_blank'
              rel='noopener noreferrer'
              className='text-sm font-medium text-primary underline'
            >{
                document.title
              }</a>
          </li>)}
        </ul>
        { problem
          ? <p role='alert' className='text-sm text-danger'>{
            problem
          }</p>
          : null
        }
      </ModalBody>
      <ModalFooter>
        <Button variant='light' onPress={onSignOut} isDisabled={isSubmitting}>
          <span>{
            labels.signOut
          }</span>
        </Button>
        <Button color='primary' onPress={onAccept} isLoading={isSubmitting}>
          <span>{
            labels.accept(pending.length)
          }</span>
        </Button>
      </ModalFooter>
    </ModalContent>
  </Modal>
}

/** "I accept" for one document, "I accept both" for two, "I accept all" beyond. */
function englishAccept(count: number): string {
  if (count === 2) {
    return 'I accept both'
  }
  if (count > 2) {
    return 'I accept all'
  }
  return 'I accept'
}

/**
 * "The Terms and Conditions and the Privacy Notice have changed, or you have
 * not agreed to them yet. Read both, then accept them here. ..."
 */
function englishBody(titles: readonly string[]): string {
  const named = titles.map((title) => `the ${title}`)
  const isOne = named.length === 1
  const list = isOne
    ? named[0]
    : `${named.slice(0, -1).join(', ')} and ${named.at(-1)}`
  const subject = `${list.charAt(0).toUpperCase()}${list.slice(1)}`

  if (isOne) {
    return `${subject} has changed, or you have not agreed to it yet. Read it, then accept it here. `
      + 'Accepting records which version you agreed to and when.'
  }
  const readThem = named.length === 2
    ? 'Read both'
    : 'Read them'
  return `${subject} have changed, or you have not agreed to them yet. ${readThem}, then accept them here. `
    + 'Accepting records which version you agreed to and when.'
}
