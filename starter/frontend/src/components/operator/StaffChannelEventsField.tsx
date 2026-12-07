// Copyright © 2026 Jalapeno Labs

import type { StaffChannelEvent } from '@jalapenolabs/anubis'

// Core
import { useTranslation } from 'react-i18next'

// UI
import { Select, SelectItem } from '@heroui/react'

type Props = {
  id: string
  /** Every event a channel may choose from, in the registry's order. */
  events: StaffChannelEvent[]
  value: string[]
  onChange: (eventTypes: string[]) => void
  isDisabled?: boolean
}

/**
 * The events a channel receives, chosen from the registry, starting from none.
 *
 * Each option carries its description, because "Credential refused" means
 * something to an operator only once it says when it happens.
 */
export function StaffChannelEventsField(props: Props) {
  const { t } = useTranslation()

  return <Select
    id={props.id}
    label={t('staffChannels.form.events')}
    description={t('staffChannels.form.eventsHelp')}
    selectionMode='multiple'
    selectedKeys={new Set(props.value)}
    isDisabled={props.isDisabled}
    // Escape closes the list and keeps the picks, rather than emptying them.
    listboxProps={{ escapeKeyBehavior: 'none' }}
    onSelectionChange={(keys) => {
      const chosen = keys === 'all'
        ? props.events.map((event) => event.eventType)
        : [ ...keys ].map(String)
      // The registry's order, whatever order they were picked in.
      props.onChange(
        props.events
          .map((event) => event.eventType)
          .filter((eventType) => chosen.includes(eventType)),
      )
    }}
  >{
      props.events.map((event) => (
        <SelectItem
          key={event.eventType}
          description={event.description}
        >{
            event.label
          }</SelectItem>
      ))
    }</Select>
}
