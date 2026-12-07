// Copyright © 2026 Jalapeno Labs

import type { PlatformCredential, PlatformCredentialChange } from '@jalapenolabs/anubis'

// Core
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { getApiErrorMessage } from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Modal,
  ModalBody,
  ModalContent,
  ModalFooter,
  ModalHeader,
} from '@heroui/react'

/** Seconds the confirm button waits before it can be pressed. */
const CONFIRM_DELAY_SECONDS = 5

type Props = {
  /** The credential to clear, or null while the modal is closed. */
  credential: PlatformCredential | null
  onClear: (name: string) => Promise<PlatformCredentialChange>
  onClose: () => void
}

/**
 * Clears a stored value, after a five-second wait.
 *
 * A cleared secret is gone: the server never handed it out, so nothing on
 * this screen can bring it back, and every process stops using it at once.
 * The wait makes a stray click impossible.
 */
export function ClearCredentialModal(props: Props) {
  const { t } = useTranslation()
  const [ secondsLeft, setSecondsLeft ] = useState(CONFIRM_DELAY_SECONDS)
  const [ isClearing, setIsClearing ] = useState(false)
  const [ errorMessage, setErrorMessage ] = useState<string | null>(null)
  const { credential } = props

  // Each opening counts down afresh.
  useEffect(() => {
    if (!credential) {
      return undefined
    }

    setSecondsLeft(CONFIRM_DELAY_SECONDS)
    setErrorMessage(null)
    const ticker = setInterval(() => {
      setSecondsLeft((seconds) => Math.max(seconds - 1, 0))
    }, 1000)
    return () => clearInterval(ticker)
  }, [ credential ])

  async function onConfirm() {
    if (!credential) {
      console.debug('a credential was cleared with none open')
      return
    }

    setIsClearing(true)
    try {
      await props.onClear(credential.name)
      props.onClose()
    }
    catch (error) {
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
    }
    finally {
      setIsClearing(false)
    }
  }

  return <Modal isOpen={Boolean(credential)} onClose={props.onClose}>
    <ModalContent>
      <ModalHeader>{
          t('credentials.clearModal.title', { label: credential?.label })
        }</ModalHeader>
      <ModalBody>
        <p>{
            t('credentials.clearModal.body', { name: credential?.name })
          }</p>
        <p className='font-bold'>{
            t('credentials.clearModal.irreversible')
          }</p>
        { errorMessage
          ? <p className='text-danger'>{
              errorMessage
            }</p>
          : null
        }
      </ModalBody>
      <ModalFooter>
        <Button variant='flat' onPress={props.onClose}>
          <span>{
              t('common.cancel')
            }</span>
        </Button>
        <Button
          color='danger'
          isDisabled={secondsLeft > 0 || isClearing}
          isLoading={isClearing}
          onPress={onConfirm}
        >
          <span>{
              secondsLeft > 0
                ? t('credentials.clearModal.confirmIn', { seconds: secondsLeft })
                : t('credentials.clearModal.confirm')
            }</span>
        </Button>
      </ModalFooter>
    </ModalContent>
  </Modal>
}
