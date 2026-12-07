// Copyright © 2026 Jalapeno Labs

// Core
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'

/** One crumb. The current page carries no `to` and renders as plain text. */
export type Breadcrumb = {
  label: string
  to?: string
}

type Props = {
  items: Breadcrumb[]
}

/**
 * The trail a page hands `AppShell`, rendered above the page content.
 *
 * Crumbs are page-provided rather than derived from the route, because a show
 * page's last crumb is the record's own name, which only the page has. Every
 * scaffolded page carries one, so the frame stays the single place that decides
 * how a trail looks.
 */
export function Breadcrumbs(props: Props) {
  const { t } = useTranslation()

  return <nav aria-label={t('common.breadcrumbs')}>
    <ol className='level-left gap-2 text-sm opacity-70'>
      {
        props.items.map((item, index) => (
          // A crumb is its position in the trail. Labels repeat: a nested show
          // page opens with its parent and its own record both still loading,
          // and two crumbs keyed by the same placeholder leave one behind.
          // The crumb never wraps inside, so its separator moves with it; a
          // name wider than the screen is cut short rather than pushing past.
          <li key={index} className='flex min-w-0 max-w-full items-center gap-2'>
            { index > 0
              ? <span aria-hidden='true'>/</span>
              : null
            }
            { item.to
              ? <Link to={item.to} title={item.label} className='truncate text-primary'>{
                  item.label
                }</Link>
              : <span title={item.label} className='truncate'>{
                  item.label
                }</span>
            }
          </li>
        ))
      }
    </ol>
  </nav>
}
