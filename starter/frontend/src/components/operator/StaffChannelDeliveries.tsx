// Copyright © 2026 Jalapeno Labs

import type { StaffChannelDelivery } from '@jalapenolabs/anubis'

// Core
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { usePlatformStaffChannelDeliveries } from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Card,
  CardBody,
  CardHeader,
  Chip,
  Pagination,
  Table,
  TableBody,
  TableCell,
  TableColumn,
  TableHeader,
  TableRow,
  Tooltip,
} from '@heroui/react'

// Misc
import { platformApi } from '../../api'
import { deliveryStatusColor } from '../../staffChannels'

type Props = {
  channelId: string
  /**
   * Moves when the page knows the log changed (a test it just queued), which
   * reads the log again without the operator asking.
   */
  version: number
}

/**
 * One channel's delivery log: what was posted, how it went, newest first.
 *
 * A delivery settles on the worker's schedule, not the screen's, so the
 * operator asks for the latest with Refresh rather than the card polling.
 */
export function StaffChannelDeliveries(props: Props) {
  const { t } = useTranslation()
  const [ page, setPage ] = useState(1)
  const log = usePlatformStaffChannelDeliveries(platformApi, props.channelId, page)
  const totalPages = log.page?.totalPages ?? 0

  const { refresh } = log
  useEffect(() => {
    if (props.version) {
      void refresh()
    }
  }, [ props.version, refresh ])

  return <Card className='relaxed'>
    <CardHeader className='level'>
      <h3 className='subtitle'>{
          t('staffChannels.log.title')
        }</h3>
      <Button
        size='sm'
        variant='flat'
        isLoading={log.isRefreshing}
        onPress={() => log.refresh()}
      >
        <span>{
            t('staffChannels.log.refresh')
          }</span>
      </Button>
    </CardHeader>
    <CardBody>
      { log.error
        ? <div className='level'>
            <p className='opacity-80'>{
                t('staffChannels.log.loadFailed')
              }</p>
            <Button variant='flat' onPress={() => log.refresh()}>
              <span>{
                  t('common.tryAgain')
                }</span>
            </Button>
          </div>
        : <div className='overflow-x-auto'>
            <Table removeWrapper aria-label={t('staffChannels.log.title')}>
              <TableHeader>
                <TableColumn>{
                    t('staffChannels.log.message')
                  }</TableColumn>
                <TableColumn>{
                    t('staffChannels.log.status')
                  }</TableColumn>
                <TableColumn>{
                    t('staffChannels.log.lastError')
                  }</TableColumn>
                <TableColumn>{
                    t('staffChannels.log.when')
                  }</TableColumn>
              </TableHeader>
              <TableBody
                items={log.page?.deliveries ?? []}
                isLoading={log.isLoading}
                emptyContent={t('staffChannels.log.empty')}
              >{
                  (delivery: StaffChannelDelivery) => (
                    <TableRow key={delivery.id}>
                      <TableCell>
                        <span className='block'>{
                            delivery.title
                          }</span>
                        <span className='block text-small opacity-70'>{
                            delivery.label
                          }</span>
                      </TableCell>
                      <TableCell>
                        <Chip size='sm' variant='flat' color={deliveryStatusColor[delivery.status]}>{
                            t(`staffChannels.log.statuses.${delivery.status}`)
                          }</Chip>
                      </TableCell>
                      <TableCell className='max-w-xs'>
                        <Tooltip content={delivery.lastError} isDisabled={!delivery.lastError}>
                          <span className='block truncate opacity-70'>{
                              delivery.lastError ?? '-'
                            }</span>
                        </Tooltip>
                      </TableCell>
                      <TableCell className='whitespace-nowrap'>{
                          new Date(delivery.sentAt ?? delivery.createdAt).toLocaleString(undefined, {
                            dateStyle: 'medium',
                            timeStyle: 'short',
                          })
                        }</TableCell>
                    </TableRow>
                  )
                }</TableBody>
            </Table>
          </div>
      }
      { totalPages > 1
        ? <Pagination
            className='mt-4'
            size='sm'
            page={page}
            total={totalPages}
            onChange={setPage}
          />
        : null
      }
    </CardBody>
  </Card>
}
