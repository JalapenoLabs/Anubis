// Copyright © 2026 Jalapeno Labs

// Core
import { useEffect, useRef, useState } from 'react'
import { useForm } from 'react-hook-form'
import { useTranslation } from 'react-i18next'
import { Link, useSearchParams } from 'react-router'
import {
  buildLegalAcceptances,
  useAnubisApi,
  useCurrentUser,
  useRetryCountdown,
  getApiErrorMessage,
  getRetryAfterSeconds,
} from '@jalapenolabs/anubis'

// UI
import { Button, Input, Tooltip } from '@heroui/react'
import { LegalAgreementSwitch } from '@jalapenolabs/anubis'
import { AuthLayout } from '../../components/AuthLayout'
import { RateLimitNotice } from '../../components/RateLimitNotice'

// Utility
import { zodResolver } from '@hookform/resolvers/zod'
import { z } from 'zod'

// Misc
import { LegalDocuments } from '../../legal.generated'
import { DESTINATION_PARAM, UrlTree, getLegalDocumentUrl, getUrlWithDestination } from '../../urls'

const signUpSchema = z.object({
  email: z.email(),
  password: z.string().min(8),
})

type SignUpFormValues = z.infer<typeof signUpSchema>
const resolver = zodResolver(signUpSchema)

/** Whether this application publishes anything a sign-up must agree to. */
const REQUIRES_AGREEMENT = LegalDocuments.some((document) => document.requiresAcceptance)

export function SignUpPage() {
  const { t } = useTranslation()
  const api = useAnubisApi()
  const { refresh } = useCurrentUser()
  const retry = useRetryCountdown()
  const [ searchParams ] = useSearchParams()
  const [ formError, setFormError ] = useState<string | null>(null)
  // The acceptances are taken the moment the switch turns on, so the record
  // says when the person agreed rather than when the request left.
  const [ legalAcceptances, setLegalAcceptances ] = useState<ReturnType<typeof buildLegalAcceptances> | null>(null)

  // Registration signs the user straight in, so the destination only has to
  // survive the hop back to sign-in for people who already have an account.
  const destination = searchParams.get(DESTINATION_PARAM)

  const emailRef = useRef<HTMLInputElement>(null)
  useEffect(() => {
    emailRef.current?.focus()
  }, [])

  const form = useForm<SignUpFormValues>({
    resolver,
    mode: 'onChange',
    defaultValues: {
      email: '',
      password: '',
    },
  })

  const onSubmit = form.handleSubmit(async (data) => {
    setFormError(null)
    try {
      await api.register({
        ...data,
        legalAcceptances: legalAcceptances ?? [],
      })
      // RequireGuest redirects to the preserved destination, or to the
      // dashboard, once the user refreshes in.
      await refresh()
    }
    catch (error) {
      // A rate-limited refusal gets the live countdown instead of a static
      // message, because the wait is the only thing the user can act on.
      const wait = getRetryAfterSeconds(error)
      if (wait) {
        retry.start(wait)
        return
      }

      const message = getApiErrorMessage(error)
      setFormError(message ?? t('common.somethingWentWrong'))
    }
  })

  const hasAgreed = !REQUIRES_AGREEMENT || legalAcceptances !== null
  const isValid = form.formState.isValid && hasAgreed
  const invalidReason = form.formState.isValid
    ? t('legal.signUp.agreementRequired')
    : t('auth.validation.fillAllFields')

  return <AuthLayout
    title={t('auth.signUp.title')}
    subtitle={t('auth.signUp.subtitle')}
  >
    <form onSubmit={onSubmit}>
      <div className='compact'>
        <Input
          ref={emailRef}
          type='email'
          label={t('common.email')}
          className='w-full'
          isInvalid={Boolean(form.formState.errors.email && form.formState.touchedFields.email)}
          value={form.watch('email')}
          onChange={(event) => {
            form.setValue('email', event.currentTarget.value, {
              shouldDirty: true,
              shouldValidate: true,
              shouldTouch: true,
            })
          }}
        />
      </div>
      <div className='compact'>
        <Input
          type='password'
          label={t('common.password')}
          className='w-full'
          description={t('auth.validation.passwordTooShort', { count: 8 })}
          value={form.watch('password')}
          onChange={(event) => {
            form.setValue('password', event.currentTarget.value, {
              shouldDirty: true,
              shouldValidate: true,
            })
          }}
        />
      </div>
      { REQUIRES_AGREEMENT
        ? <div className='compact mt-2'>
            <LegalAgreementSwitch
              id='legal-agreement'
              documents={LegalDocuments}
              isSelected={legalAcceptances !== null}
              onValueChange={(isSelected) => {
                if (!isSelected) {
                  setLegalAcceptances(null)
                  return
                }
                setLegalAcceptances(buildLegalAcceptances(LegalDocuments, new Date()))
              }}
              hrefFor={(document) => getLegalDocumentUrl(document.slug)}
            />
          </div>
        : null
      }
      { formError
        ? <p className='compact text-danger'>{
            formError
          }</p>
        : null
      }
      <RateLimitNotice remaining={retry.remaining} />
      <Tooltip
        content={invalidReason}
        isDisabled={isValid}
        placement='top'
      >
        <div className='relaxed mt-6'>
          <Button
            type='submit'
            color='primary'
            className='w-full'
            isDisabled={!isValid || form.formState.isSubmitting || !retry.done}
            isLoading={form.formState.isSubmitting}
          >
            <span>{
                t('auth.signUp.action')
              }</span>
          </Button>
        </div>
      </Tooltip>
    </form>
    <div className='level-right mt-4 text-sm'>
      <span>
        <span className='opacity-70'>{
            t('auth.signUp.haveAccount')
          }</span>
        {' '}
        <Link to={getUrlWithDestination(UrlTree.signIn, destination)} className='text-primary'>{
            t('auth.signUp.goToSignIn')
          }</Link>
      </span>
    </div>
  </AuthLayout>
}
