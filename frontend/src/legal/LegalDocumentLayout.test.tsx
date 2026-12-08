// Copyright © 2026 Jalapeno Labs

// Core
import { describe, expect, it, vi } from 'vitest'

// User interface
import { LegalDirectory } from './LegalDirectory'
import { LegalDocumentLayout } from './LegalDocumentLayout'

// Utility
import { fireEvent, render, screen } from '@testing-library/react'

// Misc
import { DOCUMENTS, Harness, fakeApi } from './testing'

describe('LegalDocumentLayout', () => {
  it('should title the page, say when it last changed, and frame the text', () => {
    render(
      <Harness api={fakeApi()}>
        <LegalDocumentLayout documents={DOCUMENTS} documentKey='privacy_notice'>
          <section><h2>What we collect</h2></section>
        </LegalDocumentLayout>
      </Harness>,
    )

    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Privacy Notice')
    expect(screen.getByText('Last updated December 7th 2026')).toBeTruthy()
    expect(screen.getByRole('heading', { level: 2 }).textContent).toBe('What we collect')
    expect(screen.getByRole('link', { name: 'Legal' }).getAttribute('href')).toBe('/legal')
  })

  it('should badge every document, the current one marked as the page', () => {
    render(
      <Harness api={fakeApi()}>
        <LegalDocumentLayout documents={DOCUMENTS} documentKey='privacy_notice'>
          <p>Text</p>
        </LegalDocumentLayout>
      </Harness>,
    )

    const navigation = screen.getByRole('navigation', { name: 'Legal documents' })
    const badges = Array.from(navigation.querySelectorAll('a'))
    expect(badges.map((badge) => badge.textContent))
      .toEqual([ 'Terms and Conditions', 'Privacy Notice', 'Cookie Policy' ])
    expect(badges.map((badge) => badge.getAttribute('href')))
      .toEqual([ '/legal/terms-and-conditions', '/legal/privacy-notice', '/legal/cookie-policy' ])
    expect(badges[1].getAttribute('aria-current')).toBe('page')
    expect(badges[0].getAttribute('aria-current')).toBeNull()
  })

  it('should hand a plain click to the router and leave a modified one to the browser', () => {
    const onNavigate = vi.fn()
    render(
      <Harness api={fakeApi()}>
        <LegalDocumentLayout documents={DOCUMENTS} documentKey='privacy_notice' onNavigate={onNavigate}>
          <p>Text</p>
        </LegalDocumentLayout>
      </Harness>,
    )
    const terms = screen.getByRole('link', { name: 'Terms and Conditions' })

    fireEvent.click(terms, { button: 0 })
    expect(onNavigate).toHaveBeenCalledWith('/legal/terms-and-conditions')

    fireEvent.click(terms, { button: 0, ctrlKey: true })
    expect(onNavigate).toHaveBeenCalledTimes(1)
  })

  it('should end with a link back to the title', () => {
    render(
      <Harness api={fakeApi()}>
        <LegalDocumentLayout documents={DOCUMENTS} documentKey='terms_and_conditions'>
          <p>Text</p>
        </LegalDocumentLayout>
      </Harness>,
    )

    const backToTop = screen.getByRole('link', { name: 'Back to top' })
    const title = screen.getByRole('heading', { level: 1 })
    expect(backToTop.getAttribute('href')).toBe(`#${title.id}`)
  })
})

describe('LegalDirectory', () => {
  it('should list every document with its date and summary', () => {
    render(<Harness api={fakeApi()}><LegalDirectory documents={DOCUMENTS} /></Harness>)

    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Policies')
    expect(screen.getByRole('link', { name: 'Cookie Policy' }).getAttribute('href')).toBe('/legal/cookie-policy')
    expect(screen.getAllByText('Last updated December 7th 2026')).toHaveLength(3)
    expect(screen.getByText('How we use cookies and similar technologies.')).toBeTruthy()
  })
})
