// Copyright © 2026 Jalapeno Labs

import type {
  PlatformCredential,
  PlatformCredentialChange,
  PlatformCredentialCheck,
  PlatformCredentialValue,
} from '@jalapenolabs/anubis'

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
import { DateAndTimeField, PasswordField, TextField } from '@jalapenolabs/anubis'

// Utility
import { zodResolver } from '@hookform/resolvers/zod'
import { z } from 'zod'

const setCredentialSchema = z.object({
  value: z.string().trim().min(1),
  /** RFC 3339 in UTC, or empty for no expiry. */
  expiresAt: z.string().nullable(),
})

type SetCredentialFormValues = z.infer<typeof setCredentialSchema>
const resolver = zodResolver(setCredentialSchema)

type Props = {
  /** The credential to set, or null while the modal is closed. */
  credential: PlatformCredential | null
  onSave: (name: string, value: PlatformCredentialValue) => Promise<PlatformCredentialChange>
  onClose: () => void
}

/**
 * Stores a value, replacing any held, with an expiry if the operator knows one.
 *
 * A secret is typed into a masked field and never shown again once saved; a
 * setting opens holding its current value. When the credential declares a
 * check, the server runs it before answering, and a check that did not pass
 * stays on screen: the value is stored either way, and the operator should
 * leave knowing whether it works.
 */
export function SetCredentialModal(props: Props) {
  const { t } = useTranslation()
  const [ check, setCheck ] = useState<PlatformCredentialCheck | null>(null)
  const { credential } = props
  const isSecret = credential?.kind === 'secret'

  const form = useForm<SetCredentialFormValues>({
    resolver,
    mode: 'onChange',
    defaultValues: {
      value: '',
      expiresAt: null,
    },
  })

  // Each opening starts from the credential as it stands, and forgets what
  // the last one checked.
  useEffect(() => {
    setCheck(null)
    form.reset({
      value: credential?.kind === 'secret'
        ? ''
        : credential?.value ?? '',
      expiresAt: null,
    })
  }, [ credential, form ])

  const onSubmit = form.handleSubmit(async (data) => {
    if (!credential) {
      console.debug('a credential was saved with none open')
      return
    }

    form.clearErrors('root')
    try {
      const change = await props.onSave(credential.name, {
        value: data.value.trim(),
        expiresAt: data.expiresAt || null,
      })
      if (change.check && change.check.outcome !== 'working') {
        setCheck(change.check)
        return
      }
      props.onClose()
    }
    catch (error) {
      form.setError('root', {
        message: getApiErrorMessage(error) ?? t('common.somethingWentWrong'),
      })
    }
  })

  const title = credential?.status === 'unset'
    ? t('credentials.modal.setTitle', { label: credential?.label })
    : t('credentials.modal.replaceTitle', { label: credential?.label })

  return <Modal isOpen={Boolean(credential)} onClose={props.onClose}>
    <ModalContent>
      <form onSubmit={onSubmit}>
        <ModalHeader>{
            title
          }</ModalHeader>
        <ModalBody>
          { check
            ? <p className={check.outcome === 'refused' ? 'text-danger' : 'text-warning'}>{
                t(`credentials.modal.checked.${check.outcome}`, {
                  message: check.message ?? '',
                })
              }</p>
            : <>
                <div className='compact'>{
                    isSecret
                      ? <PasswordField
                          control={form.control}
                          name='value'
                          id='credential-value'
                          label={t('credentials.modal.value')}
                          help={t('credentials.modal.secretHelp')}
                          autoComplete='off'
                          showLabel={t('credentials.modal.show')}
                          hideLabel={t('credentials.modal.hide')}
                          autoFocus
                          isRequired
                        />
                      : <TextField
                          control={form.control}
                          name='value'
                          id='credential-value'
                          label={t('credentials.modal.value')}
                          autoComplete='off'
                          autoFocus
                          isRequired
                        />
                  }</div>
                <div className='compact'>
                  <DateAndTimeField
                    control={form.control}
                    name='expiresAt'
                    id='credential-expires-at'
                    label={t('credentials.modal.expiresAt')}
                    help={t('credentials.modal.expiresAtHelp')}
                  />
                </div>
                { form.formState.errors.root
                  ? <p className='text-danger'>{
                      form.formState.errors.root.message
                    }</p>
                  : null
                }
              </>
          }
        </ModalBody>
        <ModalFooter>{
            check
              ? <Button color='primary' onPress={props.onClose}>
                  <span>{
                      t('credentials.modal.done')
                    }</span>
                </Button>
              : <>
                  <Button variant='flat' onPress={props.onClose}>
                    <span>{
                        t('common.cancel')
                      }</span>
                  </Button>
                  <Button
                    type='submit'
                    color='primary'
                    isDisabled={!form.formState.isValid || form.formState.isSubmitting}
                    isLoading={form.formState.isSubmitting}
                  >
                    <span>{
                        t('common.save')
                      }</span>
                  </Button>
                </>
          }</ModalFooter>
      </form>
    </ModalContent>
  </Modal>
}
