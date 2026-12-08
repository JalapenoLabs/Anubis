// Copyright © 2026 Jalapeno Labs

// User interface
import { Button, Card, CardBody } from '@heroui/react'

// Misc
import { useCookieConsent } from './CookieConsentProvider'
import { followLink } from './navigation'

/** The banner's own strings; English by default. */
export type CookieBannerLabels = {
  /** The one sentence the banner says, before the policy link. */
  message: string
  /** The link to the cookie policy. */
  policyLink: string
  acceptAll: string
  rejectAll: string
  managePreferences: string
  /** The banner region's accessible name. */
  region: string
}

type Props = {
  labels?: Partial<CookieBannerLabels>
  /** Where the cookie policy is read, such as `/legal/cookie-policy`. */
  policyHref: string
  /** Sends the browser to an internal address; pass the router's navigation. */
  onNavigate?: (href: string) => void
}

const DEFAULT_LABELS: CookieBannerLabels = {
  message: 'Cookies help us understand how people use our services so we can improve them.',
  policyLink: 'Cookie Policy',
  acceptAll: 'Accept all',
  rejectAll: 'Reject all',
  managePreferences: 'Manage preferences',
  region: 'Cookie consent',
}

/**
 * Asks for a cookie decision until there is one for the current policy.
 *
 * A card in a corner that never covers the page. "Accept all" and "Reject
 * all" are the same size side by side, because rejecting must be as easy as
 * accepting; "Manage preferences" opens `CookiePreferencesModal`. Mount it
 * once, under `CookieConsentProvider`.
 */
export function CookieBanner(props: Props) {
  const labels = {
    ...DEFAULT_LABELS,
    ...props.labels,
  }
  const consent = useCookieConsent()

  if (!consent.needsDecision) {
    return null
  }

  return <section
    aria-label={labels.region}
    className='fixed inset-x-4 bottom-4 z-50 sm:left-6 sm:right-auto sm:max-w-md'
  >
    <Card shadow='lg'>
      <CardBody className='p-5'>
        <p className='relaxed text-sm'>
          { labels.message }
          {' '}
          <a
            href={props.policyHref}
            className='font-medium text-primary underline'
            onClick={(event) => followLink(event, props.policyHref, props.onNavigate)}
          >{
              labels.policyLink
            }</a>
        </p>
        <div className='compact grid grid-cols-2 gap-3'>
          <Button color='primary' onPress={consent.acceptAll}>
            <span>{
              labels.acceptAll
            }</span>
          </Button>
          <Button variant='bordered' onPress={consent.rejectAll}>
            <span>{
              labels.rejectAll
            }</span>
          </Button>
        </div>
        <Button variant='light' className='w-full' onPress={consent.openPreferences}>
          <span>{
            labels.managePreferences
          }</span>
        </Button>
      </CardBody>
    </Card>
  </section>
}
