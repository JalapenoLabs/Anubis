// Copyright © 2026 Jalapeno Labs

import type { LegalCatalogDocument } from '../api/types'
import type { ReactNode } from 'react'

// User interface
import { Switch } from '@heroui/react'

// Misc
import { defaultLegalHref } from './navigation'

type Props = {
  /** Every published document: `LegalDocuments` from `legal.generated.ts`. */
  documents: readonly LegalCatalogDocument[]
  isSelected: boolean
  onValueChange: (isSelected: boolean) => void
  /** Where a document is read. Defaults to `/legal/<slug>`. */
  hrefFor?: (document: LegalCatalogDocument) => string
  /**
   * Builds the label from the documents' links.
   *
   * The English default reads "I agree to the Terms and Conditions and the
   * Privacy Notice". A translated shell renders its own sentence around the
   * same links, in whatever order its grammar needs.
   */
  renderLabel?: (links: readonly ReactNode[]) => ReactNode
  isDisabled?: boolean
  id?: string
  className?: string
}

/**
 * The sign-up switch: off until the person agrees to every document that
 * requires acceptance.
 *
 * The whole row toggles it, but the document links inside the label open in
 * a new tab without flipping it, so reading the terms never agrees to them.
 * Keep the sign-up button disabled until it is on, and build the
 * registration's acceptances with `buildLegalAcceptances` when it turns on.
 */
export function LegalAgreementSwitch(props: Props) {
  const hrefFor = props.hrefFor ?? defaultLegalHref
  const required = props.documents.filter((document) => document.requiresAcceptance)

  const links = required.map((document) => {
    const href = hrefFor(document)

    return <a
      key={document.key}
      href={href}
      target='_blank'
      rel='noopener noreferrer'
      className='font-medium text-primary underline'
      onClick={(event) => {
        // A click inside a label is also a press of its control, and reading
        // the terms must never agree to them. Cancelling the click cancels the
        // label's half; the document then opens in a new tab by hand.
        event.preventDefault()
        event.stopPropagation()
        window.open(href, '_blank', 'noopener,noreferrer')
      }}
      onPointerDown={(event) => event.stopPropagation()}
    >{
        document.title
      }</a>
  })

  const renderLabel = props.renderLabel ?? englishAgreement

  return <Switch
    id={props.id}
    isSelected={props.isSelected}
    onValueChange={props.onValueChange}
    isDisabled={props.isDisabled}
    className={props.className}
    classNames={{
      base: 'max-w-full items-start',
      label: 'text-sm',
    }}
  >{
      renderLabel(links)
    }</Switch>
}

/** "I agree to the A", "I agree to the A and the B", "I agree to the A, the B, and the C". */
function englishAgreement(links: readonly ReactNode[]): ReactNode {
  const parts: ReactNode[] = [ 'I agree to the ' ]
  links.forEach((link, index) => {
    if (index > 0 && links.length > 2) {
      parts.push(', ')
    }
    if (index > 0 && index === links.length - 1) {
      parts.push(links.length > 2
        ? 'and the '
        : ' and the ')
    }
    else if (index > 0) {
      parts.push('the ')
    }
    parts.push(link)
  })
  return <>{
    parts
  }</>
}
