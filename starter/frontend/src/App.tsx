// Copyright © 2026 Jalapeno Labs

import type { ReactNode } from 'react'

// Core
import { Navigate, Route, Routes, useLocation, useSearchParams } from 'react-router'
import { useCurrentUser } from '@jalapenolabs/anubis'

// UI
import { Spinner } from '@heroui/react'
import { ClaimInvitationPage } from './pages/ClaimInvitationPage'
import { CreativeConceptPage } from './pages/CreativeConceptPage'
import { CreativeConceptsPage } from './pages/CreativeConceptsPage'
import { TangibleThingPage } from './pages/TangibleThingPage'
import { GranularDetailPage } from './pages/GranularDetailPage'
import { DashboardPage } from './pages/DashboardPage'
import { BillingPage } from './pages/billing/BillingPage'
import { CreditActivityPage } from './pages/billing/CreditActivityPage'
import { DevelopersPage } from './pages/developers/DevelopersPage'
import { AuditLogPage } from './pages/auditLog/AuditLogPage'
import { OrganizationSettingsPage } from './pages/tenancy/OrganizationSettingsPage'
import { NewRolePage } from './pages/roles/NewRolePage'
import { RolePage } from './pages/roles/RolePage'
import { RolesPage } from './pages/roles/RolesPage'
import { ResourceAccessPage } from './pages/access/ResourceAccessPage'
import { TeamSettingsPage } from './pages/tenancy/TeamSettingsPage'
import { ProfileSettingsPage } from './pages/settings/ProfileSettingsPage'
import { SecuritySettingsPage } from './pages/settings/SecuritySettingsPage'
import { ConfirmEmailChangePage } from './pages/auth/ConfirmEmailChangePage'
import { ForgotPasswordPage } from './pages/auth/ForgotPasswordPage'
import { ResetPasswordPage } from './pages/auth/ResetPasswordPage'
import { SignInPage } from './pages/auth/SignInPage'
import { SignUpPage } from './pages/auth/SignUpPage'
import { VerifyEmailPage } from './pages/auth/VerifyEmailPage'
import { ConsentErrorPage } from './pages/oauth/ConsentErrorPage'
import { ConsentPage } from './pages/oauth/ConsentPage'
import { DeviceVerificationPage } from './pages/oauth/DeviceVerificationPage'
import { CredentialsPage } from './pages/operator/CredentialsPage'
import { NewStaffChannelPage } from './pages/operator/NewStaffChannelPage'
import { StaffChannelPage } from './pages/operator/StaffChannelPage'
import { StaffChannelsPage } from './pages/operator/StaffChannelsPage'
import { LegalDirectoryPage } from './pages/legal/LegalDirectoryPage'
import { LegalDocumentPage } from './pages/legal/LegalDocumentPage'
import { LegalOverlays } from './components/legal/LegalOverlays'
// 🐺 anubis:page-imports

// Misc
import { TeamProvider } from './context/TeamProvider'
import { LegalDocuments } from './legal.generated'

// Misc
import {
  AUTH_ERROR_PARAM,
  CONSENT_REQUEST_PARAM,
  DESTINATION_PARAM,
  POST_SIGN_IN_REDIRECT_TO,
  UNKNOWN_ROUTE_REDIRECT_TO,
  UrlTree,
  getLegalDocumentUrl,
  getUrlWithDestination,
  sanitizeDestination,
} from './urls'

type GateProps = {
  children: ReactNode
}

function CenteredSpinner() {
  return <div className='flex min-h-screen items-center justify-center'>
    <Spinner size='lg' />
  </div>
}

/**
 * Renders children only when signed in; otherwise redirects to sign-in,
 * carrying the page the user asked for so they land there afterwards.
 */
function RequireAuth(props: GateProps) {
  const { user, isLoading } = useCurrentUser()
  const location = useLocation()

  if (isLoading) {
    return <CenteredSpinner />
  }

  if (!user) {
    const attempted = `${location.pathname}${location.search}${location.hash}`
    return <Navigate to={getUrlWithDestination(UrlTree.signIn, attempted)} replace />
  }

  return props.children
}

/**
 * Renders children only when signed out; the signed-in land on the destination
 * the guard preserved, or on the dashboard when there is none.
 */
function RequireGuest(props: GateProps) {
  const { user, isLoading } = useCurrentUser()
  const [ searchParams ] = useSearchParams()

  if (isLoading) {
    return <CenteredSpinner />
  }

  if (user) {
    const destination = sanitizeDestination(searchParams.get(DESTINATION_PARAM))
    return <Navigate to={destination ?? POST_SIGN_IN_REDIRECT_TO} replace />
  }

  return props.children
}

/** Signed-in pages get the team context on top of the auth gate. */
function Workspace(props: GateProps) {
  return <RequireAuth>
    <TeamProvider>{
        props.children
      }</TeamProvider>
  </RequireAuth>
}

/**
 * The consent screen, or why there is none.
 *
 * A request needs the person signed in, so it passes the auth gate, which
 * brings them back here afterwards. An error needs nothing: the backend could
 * not trust the program, and saying so is not the person's business to sign
 * in for.
 */
function ConsentRoute() {
  const [ searchParams ] = useSearchParams()

  const error = searchParams.get(AUTH_ERROR_PARAM)
  if (error) {
    return <ConsentErrorPage code={error} />
  }

  return <RequireAuth>
    <ConsentPage requestId={searchParams.get(CONSENT_REQUEST_PARAM) ?? ''} />
  </RequireAuth>
}

/**
 * Every short address that names a legal document, and where it goes.
 *
 * Each document's slug and aliases at the root, and its aliases under
 * `/legal`, plus the directory's own two. The server answers the same table
 * with a 308 in production, from the same `config/legal.yml`; these cover
 * development, where Vite serves the page.
 */
const LEGAL_REDIRECTS: readonly (readonly [ string, string ])[] = [
  [ '/legals', UrlTree.legal ],
  [ '/policies', UrlTree.legal ],
  ...LegalDocuments.flatMap((document) => {
    const target = getLegalDocumentUrl(document.slug)
    return [
      [ `/${document.slug}`, target ] as const,
      ...document.aliases.map((alias) => [ `/${alias}`, target ] as const),
    ]
  }),
]

export function App() {
  return <>
    <AppRoutes />
    <LegalOverlays />
  </>
}

function AppRoutes() {
  return <Routes>
    <Route
      path={UrlTree.root}
      element={
        <Workspace>
          <DashboardPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.teamSettings}
      element={
        <Workspace>
          <TeamSettingsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.teamDevelopers}
      element={
        <Workspace>
          <DevelopersPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.teamAuditLog}
      element={
        <Workspace>
          <AuditLogPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationSettings}
      element={
        <Workspace>
          <OrganizationSettingsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationBilling}
      element={
        <Workspace>
          <BillingPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationBillingActivity}
      element={
        <Workspace>
          <CreditActivityPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationRoles}
      element={
        <Workspace>
          <RolesPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationAccess}
      element={
        <Workspace>
          <ResourceAccessPage />
        </Workspace>
      }
    />
    {/* Declared before the role's own page so `new` is never read as an id. */}
    <Route
      path={UrlTree.organizationRoleNew}
      element={
        <Workspace>
          <NewRolePage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.organizationRole}
      element={
        <Workspace>
          <RolePage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.creativeConcepts}
      element={
        <Workspace>
          <CreativeConceptsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.creativeConcept}
      element={
        <Workspace>
          <CreativeConceptPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.tangibleThing}
      element={
        <Workspace>
          <TangibleThingPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.granularDetail}
      element={
        <Workspace>
          <GranularDetailPage />
        </Workspace>
      }
    />
    {/* 🐺 anubis:routes */}
    <Route
      path={UrlTree.settings}
      element={<Navigate to={UrlTree.settingsProfile} replace />}
    />
    <Route
      path={UrlTree.settingsProfile}
      element={
        <Workspace>
          <ProfileSettingsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.settingsSecurity}
      element={
        <Workspace>
          <SecuritySettingsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.operatorCredentials}
      element={
        <Workspace>
          <CredentialsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.operatorStaffChannels}
      element={
        <Workspace>
          <StaffChannelsPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.operatorStaffChannelNew}
      element={
        <Workspace>
          <NewStaffChannelPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.operatorStaffChannel}
      element={
        <Workspace>
          <StaffChannelPage />
        </Workspace>
      }
    />
    <Route
      path={UrlTree.claimInvitation}
      element={
        <RequireAuth>
          <ClaimInvitationPage />
        </RequireAuth>
      }
    />
    <Route
      path={UrlTree.consent}
      element={<ConsentRoute />}
    />
    <Route
      path={UrlTree.deviceVerification}
      element={
        <RequireAuth>
          <DeviceVerificationPage />
        </RequireAuth>
      }
    />
    <Route
      path={UrlTree.signIn}
      element={
        <RequireGuest>
          <SignInPage />
        </RequireGuest>
      }
    />
    <Route
      path={UrlTree.signUp}
      element={
        <RequireGuest>
          <SignUpPage />
        </RequireGuest>
      }
    />
    <Route
      path={UrlTree.forgotPassword}
      element={
        <RequireGuest>
          <ForgotPasswordPage />
        </RequireGuest>
      }
    />
    <Route
      path={UrlTree.resetPassword}
      element={<ResetPasswordPage />}
    />
    <Route
      path={UrlTree.verifyEmail}
      element={<VerifyEmailPage />}
    />
    <Route
      path={UrlTree.confirmEmailChange}
      element={<ConfirmEmailChangePage />}
    />
    {/* The legal documents are public: no guard, signed in or out */}
    <Route
      path={UrlTree.legal}
      element={<LegalDirectoryPage />}
    />
    <Route
      path={UrlTree.legalDocument}
      element={<LegalDocumentPage />}
    />
    { LEGAL_REDIRECTS.map(([ from, to ]) => <Route
      key={from}
      path={from}
      element={<Navigate to={to} replace />}
    />)}
    <Route
      path='*'
      element={<Navigate to={UNKNOWN_ROUTE_REDIRECT_TO} replace />}
    />
  </Routes>
}
