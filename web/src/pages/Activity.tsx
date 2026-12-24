import { useInfiniteQuery } from '@tanstack/react-query'
import { Button, Empty, Table } from 'antd'
import { api, query } from '../api'
import { Hint, Page, Waiting } from '../components/ui'
import { dateTime } from '../format'
import { t } from '../i18n'

interface Entry {
  id: number
  at: number
  actor: string
  ip: string
  action: string
  detail: string
}

const names = (): Record<string, string> => ({
  login: t('Signed in'),
  'login.locked': t('Sign-in blocked after wrong passwords'),
  'account.change': t('Changed the user name or password'),
  'account.2fa_on': t('Turned on two-factor sign-in'),
  'account.2fa_off': t('Turned off two-factor sign-in'),
  'account.sign_out_others': t('Signed out other devices'),
  'token.create': t('Created an API token'),
  'token.delete': t('Deleted an API token'),
  'customer.create': t('Created customers'),
  'customer.update': t('Edited a customer'),
  'customer.renew': t('Renewed customers'),
  'customer.reset': t('Set used traffic to zero'),
  'customer.rotate': t('Replaced access data'),
  'customer.enable': t('Enabled customers'),
  'customer.disable': t('Disabled customers'),
  'customer.delete': t('Deleted customers'),
  'customer.add_quota': t('Added traffic'),
  'customer.group': t('Changed the group'),
  'exit.create': t('Added exit IPs'),
  'exit.update': t('Edited an exit IP'),
  'exit.replace': t('Put other servers behind exit IPs'),
  'exit.assign': t('Gave exit IPs to customers'),
  'exit.move': t('Moved customers to another exit IP'),
  'exit.delete': t('Deleted exit IPs'),
  'plan.create': t('Created a plan'),
  'plan.update': t('Edited a plan'),
  'plan.delete': t('Deleted a plan'),
  'payment.create': t('Recorded a payment'),
  'payment.delete': t('Deleted a payment'),
  'node.create': t('Added a server'),
  'node.update': t('Edited a server'),
  'node.delete': t('Deleted a server'),
  'node.install_command': t('Replaced an install command'),
  'node.install_ssh': t('Installed a server over SSH'),
  'node.join': t('A server joined'),
  'node.retire': t('Stopped a previous machine'),
  'node.restart_xray': t('Restarted Xray'),
  'node.upgrade': t('Updated an agent'),
  'inbound.create': t('Added an inbound'),
  'inbound.update': t('Edited an inbound'),
  'inbound.delete': t('Deleted an inbound'),
  'inbound.reset': t('Set an inbound’s traffic to zero'),
  'settings.update': t('Changed settings'),
  'backup.download': t('Downloaded a backup'),
  'import.3x-ui': t('Imported from 3x-ui'),
})

export function Activity() {
  const log = useInfiniteQuery({
    queryKey: ['audit'],
    queryFn: ({ pageParam }) => api.get<Entry[]>(`audit${query({ before: pageParam })}`),
    initialPageParam: undefined as number | undefined,
    getNextPageParam: (last) => (last.length === 100 ? last.at(-1)?.id : undefined),
  })
  return (
    <Page title={t('Activity')}>
      <Hint>{t('Who changed what, and from where. Entries are kept for 180 days.')}</Hint>
      {log.data ? (
        <div className="panel flush">
          <Table<Entry>
            rowKey="id"
            dataSource={log.data.pages.flat()}
            pagination={false}
            scroll={{ x: 'max-content' }}
            locale={{ emptyText: <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('Nothing yet')} /> }}
            columns={[
              { title: t('Time'), render: (_, e) => <span className="numbers nowrap">{dateTime(e.at)}</span> },
              { title: t('What'), render: (_, e) => names()[e.action] ?? e.action },
              {
                title: t('Details'),
                render: (_, e) => <div style={{ maxWidth: 420, overflowWrap: 'anywhere' }}>{e.detail}</div>,
              },
              { title: t('Who'), render: (_, e) => e.actor },
              { title: t('IP address'), render: (_, e) => <span className="numbers">{e.ip}</span> },
            ]}
          />
          {log.hasNextPage && (
            <div style={{ padding: 14, textAlign: 'center' }}>
              <Button loading={log.isFetchingNextPage} onClick={() => log.fetchNextPage()}>
                {t('Load more')}
              </Button>
            </div>
          )}
        </div>
      ) : (
        <Waiting error={log.error} retry={log.refetch} />
      )}
    </Page>
  )
}
