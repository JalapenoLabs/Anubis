// Copyright © 2026 Jalapeno Labs

// Core
import { MemoryRouter } from 'react-router'

// UI
import { Breadcrumbs } from './Breadcrumbs'

// Utility
import { describe, expect, it } from 'vitest'
import { render, screen, within } from '@testing-library/react'

// Misc
import '../i18n'

describe('Breadcrumbs', () => {
  it('should leave no stale crumb behind when two loading crumbs get their names', () => {
    // A nested show page opens with both its parent and its own record still
    // loading, so two crumbs carry the same placeholder at once.
    const loading = [
      { label: 'Anubis', to: '/' },
      { label: 'Loading...', to: '/creative-concepts/concept-1' },
      { label: 'Loading...' },
    ]
    const loaded = [
      { label: 'Anubis', to: '/' },
      { label: 'Difference Engine', to: '/creative-concepts/concept-1' },
      { label: 'Mill' },
    ]

    const { rerender } = render(<MemoryRouter>
      <Breadcrumbs items={loading} />
    </MemoryRouter>)
    rerender(<MemoryRouter>
      <Breadcrumbs items={loaded} />
    </MemoryRouter>)

    const trail = screen.getByRole('navigation')
    const crumbs = within(trail).getAllByRole('listitem')
    expect(crumbs.map((crumb) => crumb.textContent)).toEqual([
      'Anubis',
      '/Difference Engine',
      '/Mill',
    ])
  })
})
