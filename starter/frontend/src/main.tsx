// Copyright © 2026 Jalapeno Labs

// Core
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { BrowserRouter } from 'react-router'

// UI
import { HeroUIProvider } from '@heroui/react'
import { App } from './App'
import { CrashScreen } from './components/CrashScreen'

// Misc
import {
  AnubisProvider,
  CookieConsentProvider,
  ErrorReportingBoundary,
  RealtimeClient,
  RealtimeProvider,
} from '@jalapenolabs/anubis'
import { api } from './api'
import { COOKIE_POLICY_KEY, CookieCategories, LegalDocuments } from './legal.generated'
import { errorReporter } from './reporting'
import './i18n'
import './styles.css'

// Before anything renders, so an error thrown while the app starts is heard.
errorReporter.install()

// One connection for the whole application, opened lazily: nothing connects
// until a component subscribes, so a signed-out page costs no socket. The
// notification bell is the first subscriber the starter ships.
const realtime = new RealtimeClient()

// The cookie policy's version is what a stored decision must cover; without a
// cookie policy the application asks for no consent at all.
const cookiePolicyVersion = LegalDocuments.find((document) => document.key === COOKIE_POLICY_KEY)?.version ?? null

const rootElement = document.getElementById('root')
if (!rootElement) {
  throw new Error('Root element #root is missing from index.html')
}

createRoot(rootElement).render(
  <StrictMode>
    <BrowserRouter>
      <HeroUIProvider>
        <ErrorReportingBoundary
          reporter={errorReporter}
          fallback={<CrashScreen />}
        >
          <AnubisProvider api={api}>
            <RealtimeProvider client={realtime}>
              <CookieConsentProvider policyVersion={cookiePolicyVersion} categories={CookieCategories}>
                <App />
              </CookieConsentProvider>
            </RealtimeProvider>
          </AnubisProvider>
        </ErrorReportingBoundary>
      </HeroUIProvider>
    </BrowserRouter>
  </StrictMode>,
)
