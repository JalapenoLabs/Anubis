// Copyright © 2026 Jalapeno Labs

import type { Breadcrumb } from './Breadcrumbs'
import type { User } from '@jalapenolabs/anubis'
import type { KeyboardEvent, ReactNode } from 'react'

// Core
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Link, useNavigate } from 'react-router'
import {
  PLATFORM_CREDENTIAL_SUBJECT,
  PLATFORM_STAFF_CHANNEL_SUBJECT,
  useAnubisApi,
  useCurrentUser,
} from '@jalapenolabs/anubis'
import { useTeamContext } from '../context/TeamProvider'

// UI
import {
  Avatar,
  Button,
  Dropdown,
  DropdownItem,
  DropdownMenu,
  DropdownSection,
  DropdownTrigger,
  Navbar,
  NavbarBrand,
  NavbarContent,
  NavbarItem,
  NavbarMenu,
  NavbarMenuItem,
  NavbarMenuToggle,
} from '@heroui/react'
import { NotificationBell } from '@jalapenolabs/anubis'
import { Breadcrumbs } from './Breadcrumbs'
import { FeedbackModal } from './FeedbackModal'
import { SiteFooter } from './SiteFooter'
import { CreateOrganizationModal } from './tenancy/CreateOrganizationModal'

// Misc
import { platformRolesAllow } from '../operator'
import {
  UrlTree,
  getOrganizationBillingUrl,
  getOrganizationSettingsUrl,
  getTeamAuditLogUrl,
  getTeamDevelopersUrl,
  getTeamSettingsUrl,
} from '../urls'

type Props = {
  user: User
  /** The page's trail, rendered above the content. */
  breadcrumbs?: Breadcrumb[]
  children: ReactNode
}

/**
 * One primary navigation entry, rendered into the bar and into the menu.
 *
 * `to` doubles as the React key, because two entries pointing at the same
 * screen would be the same entry.
 */
type NavLink = {
  to: string
  label: string
}

/**
 * The widest a navbar menu may grow: the screen, less a gutter.
 *
 * A menu sizes itself to its longest entry, and an organization name or the
 * signed-in address can be longer than a phone is wide. Past the screen's
 * edge the browser widens the whole page to fit the menu, so the menu is
 * capped here, and HeroUI cuts an entry that no longer fits short.
 */
const MENU_WIDTH = 'max-w-[calc(100vw-2rem)]'

/**
 * The switcher's non-team entries.
 *
 * Every other key in the menu is a team id, so these are namespaced to keep the
 * two apart: a key that is not one of these is a team to switch to.
 */
const TENANCY_ACTIONS = {
  teamSettings: 'tenancy:team-settings',
  teamAuditLog: 'tenancy:team-audit-log',
  organizationSettings: 'tenancy:organization-settings',
  organizationBilling: 'tenancy:organization-billing',
  newOrganization: 'tenancy:new-organization',
} as const

/** Signed-in application frame: navbar, breadcrumbs, and the page content. */
export function AppShell(props: Props) {
  const { t } = useTranslation()
  const api = useAnubisApi()
  const navigate = useNavigate()
  const { refresh } = useCurrentUser()
  const { memberships, current, selectTeam } = useTeamContext()
  const [ isCreatingOrganization, setIsCreatingOrganization ] = useState(false)
  const [ isSendingFeedback, setIsSendingFeedback ] = useState(false)
  const [ isMenuOpen, setIsMenuOpen ] = useState(false)
  const [ menuContainer, setMenuContainer ] = useState<HTMLDivElement | null>(null)

  // Operators reach the deployment's own settings from the account menu; the
  // server still asks on every route.
  const operatesCredentials = platformRolesAllow(
    props.user.platformRoles,
    'read',
    PLATFORM_CREDENTIAL_SUBJECT,
  )
  const operatesStaffChannels = platformRolesAllow(
    props.user.platformRoles,
    'read',
    PLATFORM_STAFF_CHANNEL_SUBJECT,
  )

  // Both navigations render from this one list: the inline links a wide
  // viewport shows, and the collapsed menu a narrow one opens. `anubis
  // scaffold model` adds a model by inserting one entry at the anchor, so a
  // scaffold reaches both surfaces without the generator knowing either exists.
  const navLinks: NavLink[] = [
    { to: UrlTree.creativeConcepts, label: t('creativeConcepts.navLink') },
    // 🐺 anubis:nav
  ]

  // The team-scoped screens come last, because they need a selected team and
  // a scaffolded model never does.
  if (current) {
    navLinks.push(
      { to: getTeamDevelopersUrl(current.team.id), label: t('developers.navLink') },
      { to: getTeamSettingsUrl(current.team.id), label: t('team.settings.navLink') },
    )
  }

  function onSwitcherAction(key: string | number) {
    const action = String(key)

    if (action === TENANCY_ACTIONS.newOrganization) {
      setIsCreatingOrganization(true)
      return
    }

    if (action === TENANCY_ACTIONS.teamSettings) {
      if (!current) {
        console.debug('team settings chosen with no team selected')
        return
      }
      navigate(getTeamSettingsUrl(current.team.id))
      return
    }

    if (action === TENANCY_ACTIONS.teamAuditLog) {
      if (!current) {
        console.debug('audit log chosen with no team selected')
        return
      }
      navigate(getTeamAuditLogUrl(current.team.id))
      return
    }

    if (action === TENANCY_ACTIONS.organizationSettings) {
      if (!current) {
        console.debug('organization settings chosen with no team selected')
        return
      }
      navigate(getOrganizationSettingsUrl(current.organization.id))
      return
    }

    if (action === TENANCY_ACTIONS.organizationBilling) {
      if (!current) {
        console.debug('billing chosen with no team selected')
        return
      }
      navigate(getOrganizationBillingUrl(current.organization.id))
      return
    }

    selectTeam(action)
  }

  // The collapsed menu is the bar's own panel, so Escape closes it from
  // anywhere in the bar or the menu. The shell's dropdowns close themselves on
  // Escape and stop it there, so this never closes the menu behind one.
  function onNavbarKeyDown(event: KeyboardEvent) {
    if (event.key !== 'Escape' || !isMenuOpen) {
      return
    }
    setIsMenuOpen(false)
  }

  async function onSignOut() {
    try {
      await api.logout()
    }
    catch (error) {
      console.debug('logout request failed; refreshing session state anyway', error)
    }
    await refresh()
  }

  return <div className='flex min-h-screen flex-col'>
    {/* `lg` is 1024px, which is `max-w-5xl` on the content below, and both
        carry the same inner padding, narrowing together on a phone. The brand
        and the page heading therefore share one left edge at every width; a
        wider bar would hang the navigation outside the column every page is
        written in. */}
    <Navbar
      isBordered
      maxWidth='lg'
      classNames={{ wrapper: 'px-4 sm:px-6' }}
      isMenuOpen={isMenuOpen}
      onMenuOpenChange={setIsMenuOpen}
      onKeyDown={onNavbarKeyDown}
    >
      {/* The bar keeps what a phone still needs at a tap: the brand, the team
          the session is scoped to, notifications, and the account menu. Only
          the page links collapse. */}
      <NavbarMenuToggle
        className='lg:hidden'
        srOnlyText={
          isMenuOpen
            ? t('common.closeNavigation')
            : t('common.openNavigation')
        }
      />
      <NavbarBrand className='gap-3 sm:gap-4'>
        <Link to={UrlTree.root} className='text-lg font-bold'>{
            t('app.title')
          }</Link>
        <Dropdown placement='bottom-start' classNames={{ content: MENU_WIDTH }}>
          <DropdownTrigger>
            <Button size='sm' variant='flat' className='max-w-36 sm:max-w-60'>
              <span className='truncate' title={current?.team.name}>{
                  current
                    ? current.team.name
                    : t('team.switcher.noTeams')
                }</span>
            </Button>
          </DropdownTrigger>
          <DropdownMenu
            aria-label={t('team.switcher.ariaLabel')}
            selectionMode='single'
            selectedKeys={current ? [ current.team.id ] : []}
            disabledKeys={
              current
                ? []
                : [
                    TENANCY_ACTIONS.teamSettings,
                    TENANCY_ACTIONS.teamAuditLog,
                    TENANCY_ACTIONS.organizationSettings,
                    TENANCY_ACTIONS.organizationBilling,
                  ]
            }
            onAction={onSwitcherAction}
          >
            {[
              ...memberships.organizations.map((organization) => (
                <DropdownSection
                  key={organization.id}
                  title={organization.name}
                  showDivider
                >
                  {
                    organization.teams.map((team) => (
                      <DropdownItem key={team.id}>{
                          team.name
                        }</DropdownItem>
                    ))
                  }
                </DropdownSection>
              )),
              <DropdownSection
                key='tenancy-actions'
                title={t('team.switcher.manage')}
              >
                <DropdownItem key={TENANCY_ACTIONS.teamSettings}>{
                    t('team.settings.navLink')
                  }</DropdownItem>
                <DropdownItem key={TENANCY_ACTIONS.teamAuditLog}>{
                    t('auditLog.navLink')
                  }</DropdownItem>
                <DropdownItem key={TENANCY_ACTIONS.organizationSettings}>{
                    t('organization.settings.navLink')
                  }</DropdownItem>
                <DropdownItem key={TENANCY_ACTIONS.organizationBilling}>{
                    t('billing.navLink')
                  }</DropdownItem>
                <DropdownItem key={TENANCY_ACTIONS.newOrganization}>{
                    t('organization.create.action')
                  }</DropdownItem>
              </DropdownSection>,
            ]}
          </DropdownMenu>
        </Dropdown>
      </NavbarBrand>
      <NavbarContent justify='end' className='gap-3 sm:gap-4'>
        {
          navLinks.map((link) => (
            <NavbarItem key={link.to} className='hidden lg:flex'>
              <Link to={link.to} className='opacity-80 hover:opacity-100'>{
                  link.label
                }</Link>
            </NavbarItem>
          ))
        }
        <NavbarItem>
          <NotificationBell
            onNavigate={(href) => navigate(href)}
            labels={{
              bell: t('notifications.bell'),
              heading: t('notifications.heading'),
              empty: t('notifications.empty'),
              markAllRead: t('notifications.markAllRead'),
            }}
          />
        </NavbarItem>
        <NavbarItem>
          <Dropdown placement='bottom-end' classNames={{ content: MENU_WIDTH }}>
            <DropdownTrigger>
              <Avatar
                as='button'
                size='sm'
                showFallback
                // The trigger shows a picture or two initials, so it needs a
                // name of its own: without one, the only control that reaches
                // settings and sign-out is unaddressable to a screen reader.
                aria-label={t('common.accountMenu')}
                src={api.avatarUrl(props.user)}
                name={props.user.email.slice(0, 2).toUpperCase()}
                className='transition-transform'
              />
            </DropdownTrigger>
            <DropdownMenu aria-label={t('dashboard.greeting', { email: props.user.email })}>
              <DropdownItem key='signed-in-as' isReadOnly className='opacity-70'>{
                  t('dashboard.greeting', { email: props.user.email })
                }</DropdownItem>
              <DropdownItem
                key='settings'
                onPress={() => navigate(UrlTree.settingsProfile)}
              >{
                  t('settings.navLink')
                }</DropdownItem>
              { operatesCredentials
                ? <DropdownItem
                    key='credentials'
                    onPress={() => navigate(UrlTree.operatorCredentials)}
                  >{
                      t('credentials.navLink')
                    }</DropdownItem>
                : null
              }
              { operatesStaffChannels
                ? <DropdownItem
                    key='staff-channels'
                    onPress={() => navigate(UrlTree.operatorStaffChannels)}
                  >{
                      t('staffChannels.navLink')
                    }</DropdownItem>
                : null
              }
              <DropdownItem key='feedback' onPress={() => setIsSendingFeedback(true)}>{
                  t('feedback.menuItem')
                }</DropdownItem>
              <DropdownItem key='sign-out' color='danger' onPress={onSignOut}>{
                  t('common.signOut')
                }</DropdownItem>
            </DropdownMenu>
          </Dropdown>
        </NavbarItem>
      </NavbarContent>
      <NavbarMenu portalContainer={menuContainer ?? undefined}>
        {
          navLinks.map((link) => (
            <NavbarMenuItem key={link.to}>
              <Link
                to={link.to}
                className='block w-full py-1 text-lg'
                onClick={() => setIsMenuOpen(false)}
              >{
                  link.label
                }</Link>
            </NavbarMenuItem>
          ))
        }
      </NavbarMenu>
    </Navbar>
    {/* Where the collapsed menu mounts. HeroUI portals it to the end of the
        document by default, which puts every control of the page it covers
        ahead of its links in tab and reading order. Here the links follow the
        bar directly. The menu is fixed to the viewport, so where it sits in
        the document changes the order and nothing about the layout; inside the
        navbar would not work, because the bar's backdrop blur makes it the
        box a fixed child is placed against. */}
    <div ref={setMenuContainer} />
    <main className='container mx-auto w-full max-w-5xl flex-1 p-4 sm:p-6'>
      { props.breadcrumbs?.length
        ? <div className='relaxed'>
            <Breadcrumbs items={props.breadcrumbs} />
          </div>
        : null
      }
      {props.children}
    </main>
    <SiteFooter />
    <CreateOrganizationModal
      isOpen={isCreatingOrganization}
      onClose={() => setIsCreatingOrganization(false)}
    />
    <FeedbackModal
      isOpen={isSendingFeedback}
      onClose={() => setIsSendingFeedback(false)}
    />
  </div>
}
