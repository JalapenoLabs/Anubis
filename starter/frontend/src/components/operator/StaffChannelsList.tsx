// Copyright © 2026 Jalapeno Labs

import type { StaffChannel } from '@jalapenolabs/anubis'

// Core
import { useTranslation } from 'react-i18next'
import { useNavigate } from 'react-router'
import { usePlatformStaffChannels } from '@jalapenolabs/anubis'

// UI
import {
  Button,
  Card,
  CardBody,
  Chip,
  Spinner,
  Table,
  TableBody,
  TableCell,
  TableColumn,
  TableHeader,
  TableRow,
  Tooltip,
} from '@heroui/react'
import { Link } from 'react-router'

// Misc
import { platformApi } from '../../api'
import { UrlTree, getOperatorStaffChannelUrl } from '../../urls'

type Props = {
  /** Whether the account may add a channel, which the empty state offers. */
  canCreate: boolean
}

/**
 * Every staff channel, a paused one marked with why.
 *
 * The whole row opens the channel; its name is a real link besides, so a
 * middle click opens it in a new tab.
 */
export function StaffChannelsList(props: Props) {
  const { t } = useTranslation()
  const navigate = useNavigate()
  const staffChannels = usePlatformStaffChannels(platformApi)

  if (staffChannels.isLoading) {
    return <Spinner />
  }

  if (staffChannels.error) {
    return <Card className='relaxed'>
      <CardBody className='level'>
        <p className='opacity-80'>{
            t('staffChannels.loadFailed')
          }</p>
        <Button variant='flat' onPress={staffChannels.refresh}>
          <span>{
              t('common.tryAgain')
            }</span>
        </Button>
      </CardBody>
    </Card>
  }

  if (!staffChannels.channels.length) {
    return <div className='py-16 text-center'>
      <h3 className='relaxed subtitle'>{
          t('staffChannels.empty.title')
        }</h3>
      <p className='relaxed opacity-70'>{
          t('staffChannels.empty.body')
        }</p>
      { props.canCreate
        ? <Button as={Link} to={UrlTree.operatorStaffChannelNew} color='primary'>
            <span>{
                t('staffChannels.newAction')
              }</span>
          </Button>
        : null
      }
    </div>
  }

  const labels = new Map(
    staffChannels.events.map((event) => [ event.eventType, event.label ]),
  )

  return <Table
    aria-label={t('staffChannels.title')}
    selectionMode='none'
    onRowAction={(key) => navigate(getOperatorStaffChannelUrl(String(key)))}
  >
    <TableHeader>
      <TableColumn>{
          t('staffChannels.columns.name')
        }</TableColumn>
      <TableColumn>{
          t('staffChannels.columns.service')
        }</TableColumn>
      <TableColumn>{
          t('staffChannels.columns.events')
        }</TableColumn>
      <TableColumn>{
          t('staffChannels.columns.status')
        }</TableColumn>
    </TableHeader>
    <TableBody items={staffChannels.channels}>{
        (channel: StaffChannel) => (
          <TableRow
            key={channel.id}
            className={channel.pauseReason
              ? 'cursor-pointer bg-danger-50'
              : 'cursor-pointer'}
          >
            <TableCell>
              <Link to={getOperatorStaffChannelUrl(channel.id)} className='font-medium'>{
                  channel.name
                }</Link>
            </TableCell>
            <TableCell>{
                t(`staffChannels.kinds.${channel.kind}`)
              }</TableCell>
            <TableCell className='opacity-80'>{
                channel.eventTypes.length
                  ? channel.eventTypes
                    .map((eventType) => labels.get(eventType) ?? eventType)
                    .join(', ')
                  : t('staffChannels.noEvents')
              }</TableCell>
            <TableCell>
              <Tooltip content={channel.pauseReason} isDisabled={!channel.pauseReason}>
                <Chip
                  size='sm'
                  variant='flat'
                  color={channel.active
                    ? 'success'
                    : channel.pauseReason
                      ? 'danger'
                      : 'default'}
                >{
                    channel.active
                      ? t('staffChannels.status.live')
                      : t('staffChannels.status.paused')
                  }</Chip>
              </Tooltip>
            </TableCell>
          </TableRow>
        )
      }</TableBody>
  </Table>
}
