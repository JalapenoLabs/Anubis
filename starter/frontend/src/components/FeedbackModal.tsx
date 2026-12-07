// Copyright © 2026 Jalapeno Labs

import type { UserReportKind } from '@jalapenolabs/anubis'
import type { KeyboardEvent } from 'react'

// Core
import { useCallback, useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useLocation } from 'react-router'
import {
  TURNSTILE_REQUIRED,
  TURNSTILE_UNCONFIGURED,
  getApiErrorCode,
  getApiErrorMessage,
  useAnubisApi,
} from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Modal,
  ModalBody,
  ModalContent,
  ModalFooter,
  ModalHeader,
  Radio,
  RadioGroup,
  Textarea,
} from '@heroui/react'

// Misc
import { APP_VERSION } from '../reporting'
import { UrlTree, getUrlWithDestination } from '../urls'

type Props = {
  isOpen: boolean
  onClose: () => void
}

type Draft = {
  kind: UserReportKind
  message: string
}

/** Where an unsent report waits, so a reload or a crash does not lose it. */
const DRAFT_KEY = 'anubis-starter:feedback-draft'

/** The server's limit on a report, in characters (`anubis::reporting::USER_REPORT_LIMIT`). */
const MESSAGE_LIMIT = 5_000

/**
 * The refusals a report from someone not signed in meets. The form is only
 * reached signed in, so either one means the session ended while it was open.
 */
const SIGNED_OUT_REFUSALS = new Set<string | null>([ TURNSTILE_REQUIRED, TURNSTILE_UNCONFIGURED ])

/** The draft left from before, or a fresh one. */
function readDraft(): Draft {
  try {
    const stored = window.sessionStorage.getItem(DRAFT_KEY)
    if (stored) {
      const parsed: Partial<Draft> = JSON.parse(stored)
      return {
        kind: parsed.kind === 'bug'
          ? 'bug'
          : 'feedback',
        message: typeof parsed.message === 'string'
          ? parsed.message
          : '',
      }
    }
  }
  catch (error) {
    console.debug('FeedbackModal could not read its saved draft', error)
  }
  return { kind: 'feedback', message: '' }
}

/**
 * Sends feedback or a bug report from wherever the person is.
 *
 * The report is filed as an issue of its own, naming the account and never
 * its address, with the page it was written on and this build's version. A
 * draft survives a reload until it is sent.
 */
export function FeedbackModal(props: Props) {
  const { t } = useTranslation()
  const api = useAnubisApi()
  const location = useLocation()

  const [ draft, setDraft ] = useState(readDraft)
  const [ isSubmitting, setIsSubmitting ] = useState(false)
  const [ errorMessage, setErrorMessage ] = useState<string | null>(null)
  const [ isSignedOut, setIsSignedOut ] = useState(false)
  const [ sentKind, setSentKind ] = useState<UserReportKind | null>(null)

  // Saved as it is typed, but never as a blank that would wipe a draft the
  // person meant to keep.
  useEffect(() => {
    if (!draft.message.trim()) {
      return
    }
    try {
      window.sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft))
    }
    catch (error) {
      console.debug('FeedbackModal could not save its draft', error)
    }
  }, [ draft ])

  // A ref callback, because the field mounts as the modal opens, after any
  // effect of this component has run.
  const focusOnMount = useCallback((element: HTMLTextAreaElement | null) => {
    element?.focus()
  }, [])

  const canSend = Boolean(draft.message.trim()) && !isSubmitting

  async function onSend() {
    if (!canSend) {
      return
    }

    setIsSubmitting(true)
    setErrorMessage(null)
    setIsSignedOut(false)
    try {
      await api.sendUserReport({
        kind: draft.kind,
        message: draft.message.trim(),
        page: location.pathname,
        version: APP_VERSION,
      })
      try {
        window.sessionStorage.removeItem(DRAFT_KEY)
      }
      catch (error) {
        console.debug('FeedbackModal could not clear its sent draft', error)
      }
      setSentKind(draft.kind)
      setDraft({ kind: draft.kind, message: '' })
    }
    catch (error) {
      if (SIGNED_OUT_REFUSALS.has(getApiErrorCode(error))) {
        // The draft is kept, so signing in again brings it back.
        setIsSignedOut(true)
        return
      }
      setErrorMessage(getApiErrorMessage(error) ?? t('common.somethingWentWrong'))
    }
    finally {
      setIsSubmitting(false)
    }
  }

  function onClose() {
    setSentKind(null)
    setErrorMessage(null)
    setIsSignedOut(false)
    props.onClose()
  }

  function onMessageKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    // Enter adds a line in a text area; Ctrl+Enter sends.
    if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
      event.preventDefault()
      void onSend()
    }
  }

  return <Modal
    isOpen={props.isOpen}
    onClose={onClose}
    size='lg'
  >
    <ModalContent>
      <ModalHeader>{
          t('feedback.title')
        }</ModalHeader>
      { sentKind
        ? <>
            <ModalBody>
              <p>{
                  t(`feedback.sent.${sentKind}`)
                }</p>
            </ModalBody>
            <ModalFooter>
              <Button
                color='primary'
                onPress={onClose}
              >
                <span>{
                    t('feedback.done')
                  }</span>
              </Button>
            </ModalFooter>
          </>
        : <>
            <ModalBody>
              <RadioGroup
                id='feedback-kind'
                className='compact'
                orientation='horizontal'
                label={t('feedback.kindLabel')}
                value={draft.kind}
                onValueChange={(value) => setDraft({
                  ...draft,
                  kind: value === 'bug'
                    ? 'bug'
                    : 'feedback',
                })}
              >
                <Radio value='feedback'>{
                    t('feedback.kinds.feedback')
                  }</Radio>
                <Radio value='bug'>{
                    t('feedback.kinds.bug')
                  }</Radio>
              </RadioGroup>
              <Textarea
                id='feedback-message'
                ref={focusOnMount}
                label={t(`feedback.messageLabel.${draft.kind}`)}
                minRows={5}
                maxLength={MESSAGE_LIMIT}
                autoComplete='off'
                value={draft.message}
                onValueChange={(message) => setDraft({ ...draft, message })}
                onKeyDown={onMessageKeyDown}
              />
              { errorMessage
                ? <p className='text-danger'>{
                    errorMessage
                  }</p>
                : null
              }
              { isSignedOut
                ? <p className='text-danger'>
                    <span>{
                      t('feedback.signedOut')
                    }</span>
                    {' '}
                    <Link
                      className='underline'
                      to={getUrlWithDestination(UrlTree.signIn, location.pathname)}
                    >{
                        t('feedback.signIn')
                      }</Link>
                  </p>
                : null
              }
            </ModalBody>
            <ModalFooter>
              <Button
                variant='flat'
                isDisabled={isSubmitting}
                onPress={onClose}
              >
                <span>{
                    t('common.cancel')
                  }</span>
              </Button>
              <Button
                color='primary'
                isDisabled={!canSend}
                isLoading={isSubmitting}
                onPress={onSend}
              >
                <span>{
                    t('feedback.send')
                  }</span>
              </Button>
            </ModalFooter>
          </>
      }
    </ModalContent>
  </Modal>
}
