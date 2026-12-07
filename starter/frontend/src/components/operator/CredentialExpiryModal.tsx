// Copyright © 2026 Jalapeno Labs

import type { PlatformCredential, PlatformCredentialChange } from '@jalapenolabs/anubis'

// Core
import { useEffect, useState } from 'react'
import { useForm } from 'react-hook-form'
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
import { DateAndTimeField } from '@jalapenolabs/anubis'

type ExpiryFormValues = {
  /** RFC 3339 in UTC, or empty for none. */
  expiresAt: string | null
}

type Props = {
  /** The credential whose expiry to change, or null while the modal is closed. */
  credential: PlatformCredential | null
  onSave: (name: string, expiresAt: string | null) => Promise<PlatformCredentialChange>
  onClose: () => void
}

/**
 * Dates a stored value without replacing it, for an expiry learned afterwards.
 *
 * Operators are warned 14, 7, and 1 days before it. A provider that states its
 * own expiry (GitHub does) replaces whatever is typed here on the next check.
 */
export function CredentialExpiryModal(props: Props) {
  const { t } = useTranslation()
  const [ isRemoving, setIsRemoving ] = useState(false)
  const { credential } = props

  const form = useForm<ExpiryFormValues>({
    defaultValues: { expiresAt: null },
  })

  useEffect(() => {
    form.reset({ expiresAt: credential?.expiresAt ?? null })
  }, [ credential, form ])

  async function save(expiresAt: string | null) {
    if (!credential) {
      console.debug('an expiry was saved with no credential open')
      return
    }

    form.clearErrors('root')
    try {
      await props.onSave(credential.name, expiresAt)
      props.onClose()
    }
    catch (error) {
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
  }

  const onSubmit = form.handleSubmit((data) => save(data.expiresAt || null))

  async function onRemove() {
    setIsRemoving(true)
    await save(null)
    setIsRemoving(false)
  }

  return <Modal isOpen={Boolean(credential)} onClose={props.onClose}>
    <ModalContent>
      <form onSubmit={onSubmit}>
        <ModalHeader>{
            t('credentials.expiryModal.title', { label: credential?.label })
          }</ModalHeader>
        <ModalBody>
          <DateAndTimeField
            control={form.control}
            name='expiresAt'
            id='credential-expiry'
            label={t('credentials.modal.expiresAt')}
            help={t('credentials.expiryModal.help')}
            autoFocus
          />
          { form.formState.errors.root
            ? <p className='text-danger'>{
                form.formState.errors.root.message
              }</p>
            : null
          }
        </ModalBody>
        <ModalFooter>
          { credential?.expiresAt
            ? <Button
                variant='light'
                color='danger'
                isLoading={isRemoving}
                onPress={onRemove}
              >
                <span>{
                    t('credentials.expiryModal.remove')
                  }</span>
              </Button>
            : null
          }
          <Button variant='flat' onPress={props.onClose}>
            <span>{
                t('common.cancel')
              }</span>
          </Button>
          <Button
            type='submit'
            color='primary'
            isDisabled={!form.watch('expiresAt') || form.formState.isSubmitting}
            isLoading={form.formState.isSubmitting}
          >
            <span>{
                t('common.save')
              }</span>
          </Button>
        </ModalFooter>
      </form>
    </ModalContent>
  </Modal>
}
