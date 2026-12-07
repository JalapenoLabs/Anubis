// Copyright © 2026 Jalapeno Labs

import type { StaffChannel } from '@jalapenolabs/anubis'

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
  /** The channel to remove, or null while the modal is closed. */
  channel: StaffChannel | null
  onDelete: (channelId: string) => Promise<void>
  onClose: () => void
}

/**
 * Removes a channel, after a five-second wait.
 *
 * Its address was never handed back, so once it is removed the only way to
 * post there again is to paste the address anew.
 */
export function DeleteStaffChannelModal(props: Props) {
  const { t } = useTranslation()
  const [ secondsLeft, setSecondsLeft ] = useState(CONFIRM_DELAY_SECONDS)
  const [ isDeleting, setIsDeleting ] = useState(false)
  const [ errorMessage, setErrorMessage ] = useState<string | null>(null)
  const { channel } = props

  // Each opening counts down afresh.
  useEffect(() => {
    if (!channel) {
      return undefined
    }

    setSecondsLeft(CONFIRM_DELAY_SECONDS)
    setErrorMessage(null)
    const ticker = setInterval(() => {
      setSecondsLeft((seconds) => Math.max(seconds - 1, 0))
    }, 1000)
    return () => clearInterval(ticker)
  }, [ channel ])

  async function onConfirm() {
    if (!channel) {
      console.debug('a staff channel was deleted with none open')
      return
    }

    setIsDeleting(true)
    try {
      await props.onDelete(channel.id)
    }
    catch (error) {
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
      setIsDeleting(false)
    }
  }

  return <Modal isOpen={Boolean(channel)} onClose={props.onClose}>
    <ModalContent>
      <ModalHeader>{
          t('staffChannels.deleteModal.title', { name: channel?.name })
        }</ModalHeader>
      <ModalBody>
        <p>{
            t('staffChannels.deleteModal.body')
          }</p>
        <p className='font-bold'>{
            t('staffChannels.deleteModal.irreversible')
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
          isDisabled={secondsLeft > 0 || isDeleting}
          isLoading={isDeleting}
          onPress={onConfirm}
        >
          <span>{
              secondsLeft > 0
                ? t('staffChannels.deleteModal.confirmIn', { seconds: secondsLeft })
                : t('staffChannels.deleteModal.confirm')
            }</span>
        </Button>
      </ModalFooter>
    </ModalContent>
  </Modal>
}
