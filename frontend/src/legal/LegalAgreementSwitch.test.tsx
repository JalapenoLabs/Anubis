// Copyright © 2026 Jalapeno Labs

// Core
import { useState } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

// User interface
import { LegalAgreementSwitch } from './LegalAgreementSwitch'

// Utility
import { render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

// Misc
import { DOCUMENTS, Harness, fakeApi } from './testing'

function Form() {
  const [ isSelected, setIsSelected ] = useState(false)
  return <>
    <LegalAgreementSwitch
      documents={DOCUMENTS}
      isSelected={isSelected}
      onValueChange={setIsSelected}
    />
    <p data-testid='state'>{
      String(isSelected)
    }</p>
  </>
}

describe('LegalAgreementSwitch', () => {
  afterEach(() => {
    vi.restoreAllMocks()
  })

  it('should name every document that requires acceptance, and only those', () => {
    render(<Harness api={fakeApi()}><Form /></Harness>)

    const agreement = screen.getByRole('switch')
    expect(agreement.closest('label')?.textContent)
      .toBe('I agree to the Terms and Conditions and the Privacy Notice')
    expect(screen.queryByRole('link', { name: 'Cookie Policy' })).toBeNull()
  })

  it('should start off, and turn on when the row is pressed', async () => {
    render(<Harness api={fakeApi()}><Form /></Harness>)

    expect(screen.getByTestId('state').textContent).toBe('false')
    await userEvent.click(screen.getByRole('switch'))
    expect(screen.getByTestId('state').textContent).toBe('true')
  })

  it('should open a document in a new tab without agreeing to anything', async () => {
    const open = vi.spyOn(window, 'open').mockReturnValue(null)
    render(<Harness api={fakeApi()}><Form /></Harness>)

    const terms = screen.getByRole('link', { name: 'Terms and Conditions' })
    expect(terms.getAttribute('href')).toBe('/legal/terms-and-conditions')
    expect(terms.getAttribute('target')).toBe('_blank')

    await userEvent.click(terms)

    expect(screen.getByTestId('state').textContent).toBe('false')
    expect(open).toHaveBeenCalledWith('/legal/terms-and-conditions', '_blank', 'noopener,noreferrer')
  })
})
