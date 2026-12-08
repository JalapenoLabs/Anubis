// Copyright © 2026 Jalapeno Labs

import type { ReactNode } from 'react'

// Core
import { useTranslation } from 'react-i18next'
import { Link } from 'react-router'
import { useCurrentUser } from '@jalapenolabs/anubis'

// UI
import { Button, Navbar, NavbarBrand, NavbarContent, NavbarItem } from '@heroui/react'
import { SiteFooter } from './SiteFooter'

// Misc
import { UrlTree } from '../urls'

type Props = {
  children: ReactNode
}

/**
 * The frame for pages anyone may read, signed in or not, such as the legal documents.
 *
 * The same header and footer for every visitor: the application's name
 * linking home, and one way in, to the app for the signed in and to sign-in
 * for everyone else.
 */
export function PublicLayout(props: Props) {
  const { t } = useTranslation()
  const { user } = useCurrentUser()

  const destination = user
    ? UrlTree.root
    : UrlTree.signIn
  const action = user
    ? t('legal.header.openApp')
    : t('legal.header.signIn')

  return <div className='flex min-h-screen flex-col'>
    <Navbar isBordered maxWidth='lg'>
      <NavbarBrand>
        <Link to={UrlTree.root} className='text-lg font-bold'>{
          t('app.title')
        }</Link>
      </NavbarBrand>
      <NavbarContent justify='end'>
        <NavbarItem>
          <Button as={Link} to={destination} color='primary' size='sm'>
            <span>{
              action
            }</span>
          </Button>
        </NavbarItem>
      </NavbarContent>
    </Navbar>
    <main className='flex-1'>{
      props.children
    }</main>
    <SiteFooter />
  </div>
}
