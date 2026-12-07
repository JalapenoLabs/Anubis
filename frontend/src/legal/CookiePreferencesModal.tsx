// Copyright © 2026 Jalapeno Labs

import type { FormEvent } from 'react'

// Core
import { useEffect, useState } from 'react'

// User interface
import { Button, Modal, ModalBody, ModalContent, ModalFooter, ModalHeader, Switch } from '@heroui/react'

// Misc
import { useCookieConsent } from './CookieConsentProvider'

/** What one consent category is called, and what it does. */
export type CookieCategoryCopy = {
  name: string
  description: string
}

/** The preferences' own strings; English by default. */
export type CookiePreferencesLabels = {
  title: string
  /** The strictly necessary cookies, listed on and fixed. */
  necessary: CookieCategoryCopy
  save: string
  cancel: string
}

type Props = {
  labels?: Partial<CookiePreferencesLabels>
  /**
   * Each configured category's name and description, keyed by category.
   *
   * Interface copy, so the application translates it; a category with no
   * entry shows its key.
   */
  categories?: Readonly<Record<string, CookieCategoryCopy>>
}

const DEFAULT_LABELS: CookiePreferencesLabels = {
  title: 'Cookie preferences',
  necessary: {
    name: 'Strictly necessary',
    description: 'Keep you signed in and remember this choice. They are always on.',
  },
  save: 'Save preferences',
  cancel: 'Cancel',
}

/**
 * One switch per consent category, opened from the banner or the footer.
 *
 * The strictly necessary cookies are listed on and fixed, so the list says
 * everything the site sets. Every other category starts from the decision in
 * force, or off when there is none.
 */
export function CookiePreferencesModal(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const consent = useCookieConsent()
  const [ choices, setChoices ] = useState<Record<string, boolean>>({})

  // Each opening starts from the decision in force, so cancelling discards edits.
  useEffect(() => {
    if (!consent.isPreferencesOpen) {
      return
    }
    const initial: Record<string, boolean> = {}
    for (const category of consent.categories) {
      initial[category] = consent.allows(category)
    }
    setChoices(initial)
  }, [ consent.isPreferencesOpen ])

  function onSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    consent.save(choices)
  }

  return <Modal
    isOpen={consent.isPreferencesOpen}
    onOpenChange={(isOpen) => {
      if (!isOpen) {
        consent.closePreferences()
      }
    }}
    scrollBehavior='inside'
  >
    <ModalContent>
      <form onSubmit={onSubmit}>
        <ModalHeader>{
          labels.title
        }</ModalHeader>
        <ModalBody>
          <CategorySwitch
            copy={labels.necessary}
            isSelected
            isDisabled
          />
          { consent.categories.map((category) => <CategorySwitch
            key={category}
            copy={props.categories?.[category] ?? { name: category, description: '' }}
            isSelected={choices[category] ?? false}
            onValueChange={(isSelected) => setChoices((previous) => ({
              ...previous,
              [category]: isSelected,
            }))}
          />)}
        </ModalBody>
        <ModalFooter>
          <Button variant='light' onPress={consent.closePreferences}>
            <span>{
              labels.cancel
            }</span>
          </Button>
          <Button type='submit' color='primary'>
            <span>{
              labels.save
            }</span>
          </Button>
        </ModalFooter>
      </form>
    </ModalContent>
  </Modal>
}

type CategorySwitchProps = {
  copy: CookieCategoryCopy
  isSelected: boolean
  isDisabled?: boolean
  onValueChange?: (isSelected: boolean) => void
}

/** One category: a switch whose whole row, name and description included, toggles it. */
function CategorySwitch(props: CategorySwitchProps) {
  return <Switch
    isSelected={props.isSelected}
    isDisabled={props.isDisabled}
    onValueChange={props.onValueChange}
    classNames={{
      base: 'compact max-w-full items-start',
    }}
  >
    <span className='block font-medium'>{
      props.copy.name
    }</span>
    { props.copy.description
      ? <span className='block text-sm opacity-70'>{
        props.copy.description
      }</span>
      : null
    }
  </Switch>
}
