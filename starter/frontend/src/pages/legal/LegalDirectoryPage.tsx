// Copyright © 2026 Jalapeno Labs

// Core
import { useEffect } from 'react'
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'

// UI
import { LegalDirectory } from '@jalapenolabs/anubis'
import { PublicLayout } from '../../components/PublicLayout'

// Misc
import { useLegalLabels } from '../../components/legal/useLegalLabels'
import { LegalDocuments } from '../../legal.generated'
import { getLegalDocumentUrl } from '../../urls'

/** `/legal`: every published document, public to everyone. */
export function LegalDirectoryPage() {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const labels = useLegalLabels()

  useEffect(() => {
    const previous = document.title
    document.title = `${t('legal.directory.title')} | ${t('app.title')}`
    return () => {
      document.title = previous
    }
  }, [ t ])

  return <PublicLayout>
    <LegalDirectory
      documents={LegalDocuments}
      labels={labels.directory}
      formatDate={labels.formatDate}
      hrefFor={(document) => getLegalDocumentUrl(document.slug)}
      onNavigate={(href) => navigate(href)}
    />
  </PublicLayout>
}
