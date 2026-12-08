// Copyright © 2026 Jalapeno Labs

// Core
import { useTranslation } from 'react-i18next'

// UI
import { Button } from '@heroui/react'

/**
 * What shows in place of the app when a render failed.
 *
 * The boundary in `main.tsx` has already reported the failure, so the screen
 * only offers the one thing that helps: a fresh load.
 */
export function CrashScreen() {
  const { t } = useTranslation()

  return <main className='flex min-h-screen items-center justify-center p-6'>
    <div className='w-full max-w-md text-center'>
      <h1 className='relaxed title'>{
          t('crash.title')
        }</h1>
      <p className='relaxed opacity-80'>{
          t('crash.body')
        }</p>
      <Button
        color='primary'
        onPress={() => window.location.reload()}
      >
        <span>{
            t('crash.reload')
          }</span>
      </Button>
    </div>
  </main>
}
