// Copyright © 2026 Jalapeno Labs

export type {
  AppNotification,
  AuthSession,
  AuthorizationDelivery,
  AuthorizationRequest,
  AutoRechargeSettings,
  BillingAutoRecharge,
  BillingCheckoutRequest,
  BillingEnforcement,
  BillingOverview,
  BillingPlan,
  BillingPlanLimit,
  BillingPlanPrice,
  BillingPlanSource,
  BillingSubscription,
  BillingSubscriptionItem,
  BillingWallet,
  ChangePasswordRequest,
  ClaimedInvitation,
  ConnectedClient,
  ConnectionResource,
  CreatedOrganization,
  Credentials,
  GrantTier,
  EmailChangeRequest,
  InvitationAcceptance,
  InvitationPreview,
  CookieConsentRecord,
  CookieDecision,
  LegalAcceptance,
  LegalCatalogDocument,
  PendingLegalDocument,
  RecordedCookieConsent,
  InviteMemberRequest,
  MembershipOrganization,
  MembershipTeam,
  MembershipsOverview,
  MessageEnvelope,
  MfaStatus,
  NotificationsPage,
  OauthClient,
  OauthProvider,
  OauthScope,
  OrganizationRosterMember,
  Passkey,
  PasskeyLoginChallenge,
  PasskeyRegistrationChallenge,
  PlatformCredential,
  PlatformCredentialChange,
  PlatformCredentialCheck,
  PlatformCredentialKind,
  PlatformCredentialStatus,
  PlatformCredentialValue,
  PlatformCredentialsOverview,
  NewStaffChannel,
  StaffChannel,
  StaffChannelChanges,
  StaffChannelDeliveriesPage,
  StaffChannelDelivery,
  StaffChannelDeliveryStatus,
  StaffChannelEvent,
  StaffChannelKind,
  ProfileUpdate,
  Registration,
  ResourceGrant,
  ResourceGrantChange,
  ResourceGrantsOverview,
  ResourceKindStanding,
  ResourceRoles,
  Role,
  RoleCatalog,
  RoleDraft,
  RoleSummary,
  RoleUpdate,
  SignInResult,
  TeamRosterMember,
  TenancyOrganization,
  TenancyTeam,
  TenantAccess,
  TopUpRequest,
  TotpEnrollment,
  User,
  UserEnvelope,
  UserReportKind,
  UserReportRequest,
  WalletEntriesPage,
  WalletEntry,
  WalletEntryKind,
} from './api/types'
export type {
  AuthenticationCredentialPayload,
  RegistrationCredentialPayload,
  WireCreationOptions,
  WireRequestOptions,
} from './webauthn/ceremony'
export type { AnubisApi } from './api/createAnubisApi'
export type { AnubisApiOptions } from './api/frameworkClient'
export type { AnubisPlatformApi } from './api/createAnubisPlatformApi'
export type { AnubisV1, ErrorV1, TeamEnvelopeV1, TeamV1 } from './api/v1.generated'
export type { ConnectedClientsResult } from './react/useConnectedClients'
export type { CurrentUserResult } from './react/useCurrentUser'
export type { InvitationResult } from './react/useInvitation'
export type { MembershipsResult } from './react/useMemberships'
export type { NotificationBellLabels } from './react/NotificationBell'
export type { CookieBannerLabels } from './legal/CookieBanner'
export type { CookieConsentState } from './legal/CookieConsentProvider'
export type { CookieCategoryCopy, CookiePreferencesLabels } from './legal/CookiePreferencesModal'
export type { StoredCookieConsent } from './legal/cookieConsentStorage'
export type { LegalAcceptanceModalLabels } from './legal/LegalAcceptanceModal'
export type { LegalDirectoryLabels } from './legal/LegalDirectory'
export type { LegalDocumentLayoutLabels } from './legal/LegalDocumentLayout'
export type { LegalFooterLinksLabels } from './legal/LegalFooterLinks'
export type { NotificationsResult } from './react/useNotifications'
export type { OauthProvidersResult } from './react/useOauthProviders'
export type { PlatformCredentialsResult } from './react/usePlatformCredentials'
export type {
  PlatformStaffChannelDeliveriesResult,
} from './react/usePlatformStaffChannelDeliveries'
export type { PlatformStaffChannelsResult } from './react/usePlatformStaffChannels'
export type { RetryCountdown } from './react/useRetryCountdown'
export type { ResourceGrantsResult } from './react/useResourceGrants'
export type { ResourceOptionsResult } from './react/useResourceOptions'
export type { RoleCatalogScope, RolesResult } from './react/useRoles'
export type { ResourceGrantEditorLabels } from './access/ResourceGrantEditor'
export type { ResourceGrantDraft, ResourceGrantMode } from './access/draft'
export type { MemberRolesPickerLabels } from './roles/MemberRolesPicker'
export type { RoleFormLabels, RoleFormValues } from './roles/RoleForm'
export type { RoleLadderLabels } from './roles/RoleLadder'
export type { AssignabilityRefusal, PermissionAction, PermissionGroup } from './roles/permissions'
export type {
  AnubisFieldProps,
  CodeLanguage,
  FieldOption,
  FileReference,
  RichTextLabels,
  UploadLabels,
} from './fields/types'
export type { UploadProps } from './fields/internal/UploadField'
export type { ConnectionState, EventStreamOptions } from './realtime/EventStream'
export type { RealtimeListener } from './realtime/listeners'
export type {
  RealtimeErrorCode,
  RealtimeEvent,
  RealtimeLive,
  RealtimeMessage,
  RealtimeRefusal,
  RealtimeReset,
  StreamFrame,
} from './realtime/protocol'
export type { RealtimeClientOptions } from './realtime/RealtimeClient'
export type {
  BrowserErrorKind,
  BrowserErrorReport,
  ErrorReporter,
  ErrorReporterOptions,
  FailedRequest,
} from './reporting/createErrorReporter'
export type { NoAnswer, UnansweredRequest } from './reporting/connectionWatch'

// Fields
export { BooleanField } from './fields/BooleanField'
export { ButtonsField } from './fields/ButtonsField'
export { CodeEditorField } from './fields/CodeEditorField'
export { ColorPickerField } from './fields/ColorPickerField'
export { DateAndTimeField } from './fields/DateAndTimeField'
export { DateField } from './fields/DateField'
export { EmailField } from './fields/EmailField'
export { EmojiField } from './fields/EmojiField'
export { FieldWrapper } from './fields/FieldWrapper'
export { FileField } from './fields/FileField'
export { ImageField } from './fields/ImageField'
export { NumberField } from './fields/NumberField'
export { OptionsField } from './fields/OptionsField'
export { PasswordField } from './fields/PasswordField'
export { PhoneField } from './fields/PhoneField'
export { RichTextField } from './fields/RichTextField'
export { RichTextView } from './fields/RichTextView'
export { SuperSelectField } from './fields/SuperSelectField'
export { TextAreaField } from './fields/TextAreaField'
export { TextField } from './fields/TextField'
export { useFieldOptions } from './fields/useFieldOptions'
export { useFieldState } from './fields/useFieldState'

// WebAuthn
export { arrayBufferToBase64Url, base64UrlToArrayBuffer } from './webauthn/encoding'
export {
  isPasskeySupported,
  serializeAuthenticationCredential,
  serializeRegistrationCredential,
  toCredentialCreationOptions,
  toCredentialRequestOptions,
} from './webauthn/ceremony'

// Realtime
export { EventStream } from './realtime/EventStream'
export { REALTIME_PATH, RealtimeClient } from './realtime/RealtimeClient'
export { RealtimeProvider, useOptionalRealtime, useRealtime } from './react/RealtimeProvider'
export { useChannel } from './react/useChannel'
export { useEventStream } from './react/useEventStream'

// Error and user reports
export { ErrorReportingBoundary } from './reporting/ErrorReportingBoundary'
export {
  MAX_REPORTS_PER_PAGE_LOAD,
  createErrorReporter,
} from './reporting/createErrorReporter'
export { CHUNK_FAILURE } from './reporting/lazyWithReload'
export { CLIENT_TIMEOUT, untimedUploads } from './api/frameworkClient'

// Notifications
export { NotificationBell } from './react/NotificationBell'
export { NOTIFICATIONS_PAGE_SIZE, useNotifications } from './react/useNotifications'

// Legal documents and consent
export { CookieBanner } from './legal/CookieBanner'
export { CookieConsentProvider, useCookieConsent, useOptionalCookieConsent } from './legal/CookieConsentProvider'
export { CookiePreferencesModal } from './legal/CookiePreferencesModal'
export { DEFAULT_COOKIE_CONSENT_KEY } from './legal/cookieConsentStorage'
export { LegalAcceptanceModal } from './legal/LegalAcceptanceModal'
export { LegalAgreementSwitch } from './legal/LegalAgreementSwitch'
export { LegalDirectory } from './legal/LegalDirectory'
export { LegalDocumentLayout } from './legal/LegalDocumentLayout'
export { LegalFooterLinks } from './legal/LegalFooterLinks'
export { buildLegalAcceptances } from './legal/acceptances'
export { formatLegalDate } from './legal/formatLegalDate'
export { legalAcceptanceHook } from './legal/legalAcceptanceHook'

// Misc
export { createAnubisApi } from './api/createAnubisApi'
export { createAnubisPlatformApi } from './api/createAnubisPlatformApi'
export { createAnubisV1 } from './api/v1.generated'
export {
  IMAGE_REFUSED,
  IMAGE_SCREEN_UNAVAILABLE,
  LEGAL_ACCEPTANCE_REQUIRED,
  LEGAL_VERSION_OUTDATED,
  PASSWORD_CHANGE_REQUIRED,
  TURNSTILE_FAILED,
  TURNSTILE_REQUIRED,
  TURNSTILE_UNAVAILABLE,
  TURNSTILE_UNCONFIGURED,
  getApiErrorCode,
  getApiErrorMessage,
  getRetryAfterSeconds,
} from './api/errors'
export { AnubisProvider, useAnubisApi } from './react/AnubisProvider'
export { useConnectedClients } from './react/useConnectedClients'
export { useCurrentUser } from './react/useCurrentUser'
export { useInvitation } from './react/useInvitation'
export { useMemberships } from './react/useMemberships'
export { useOauthProviders } from './react/useOauthProviders'
export { usePlatformCredentials } from './react/usePlatformCredentials'
export {
  STAFF_CHANNEL_DELIVERIES_PAGE_SIZE,
  usePlatformStaffChannelDeliveries,
} from './react/usePlatformStaffChannelDeliveries'
export { usePlatformStaffChannels } from './react/usePlatformStaffChannels'
export { useRetryCountdown } from './react/useRetryCountdown'
export { useRoles } from './react/useRoles'

// Runtime roles
export { MemberRolesPicker } from './roles/MemberRolesPicker'
export { RoleForm } from './roles/RoleForm'
export { RoleLadder } from './roles/RoleLadder'
export { isMovable, moveRole, reorderRequest } from './roles/ladder'
export {
  MEMBERSHIP_SUBJECT,
  PERMISSION_ACTIONS,
  PLATFORM_CREDENTIAL_SUBJECT,
  PLATFORM_STAFF_CHANNEL_SUBJECT,
  RESOURCE_GRANT_SUBJECT,
  ROLE_SUBJECT,
  SUBSCRIPTION_SUBJECT,
  allows,
  assignability,
  groupPermissions,
  holdsAll,
  outranks,
  outranksMember,
} from './roles/permissions'

// Resource grants
export { ResourceGrantEditor } from './access/ResourceGrantEditor'
export { changeOf, draftOf, isSameGrant } from './access/draft'
export { useResourceGrants } from './react/useResourceGrants'
export { useResourceOptions } from './react/useResourceOptions'

/**
 * The version of the Anubis frontend package.
 *
 * Kept in lockstep with package.json; the unit test guards the pairing.
 */
export const ANUBIS_VERSION = '0.1.0'
