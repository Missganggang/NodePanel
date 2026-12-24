import { DownloadOutlined, PlusOutlined, SearchOutlined } from '@ant-design/icons'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { App, Button, Empty, Grid, Input, Modal, Select, Space, Table, type TableProps, Tag, Tooltip } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { useSearchParams } from 'react-router'
import { useMe } from '../App'
import { type ListedCustomer as Customer, type Status, api, query } from '../api'
import { AddressesModal } from '../components/Addresses'
import {
  Ago,
  Amount,
  CopyButton,
  CustomerStatus,
  Ends,
  GroupInput,
  Page,
  Usage,
  Waiting,
  statusName,
  useAction,
  usePlans,
} from '../components/ui'
import { GB } from '../format'
import { t } from '../i18n'
import { GiveExits } from './AddExits'
import { CustomerDrawer } from './CustomerDetail'
import { CustomerForm } from './CustomerForm'
import { RenewModal } from './Renew'

interface List {
  total: number
  items: Customer[]
  groups: string[]
}

const STATES: Status[] = ['active', 'waiting', 'expired', 'depleted', 'disabled']

export function Customers() {
  const me = useMe()
  const plans = usePlans()
  // The address holds the filters, so going back and sharing a link both work.
  const [params, setParams] = useSearchParams()
  const get = (name: string) => params.get(name) ?? ''
  const change = (changes: Record<string, string | number | null | undefined>) =>
    setParams(
      (before) => {
        const next = new URLSearchParams(before)
        if (!('page' in changes) && !('open' in changes)) next.delete('page')
        for (const [key, value] of Object.entries(changes)) {
          if (value === null || value === undefined || value === '') next.delete(key)
          else next.set(key, String(value))
        }
        return next
      },
      { replace: !('open' in changes) },
    )
  const [search, setSearch] = useState(get('search'))
  const written = useRef(search)
  useEffect(() => {
    const now = get('search')
    if (now !== written.current) {
      // The address changed by itself, such as by going back: follow it.
      written.current = now
      setSearch(now)
      return
    }
    const timer = setTimeout(() => {
      if (search === now) return
      written.current = search
      change({ search })
    }, 300)
    return () => clearTimeout(timer)
  })

  const filter = {
    search: get('search'),
    status: get('status'),
    group: get('group'),
    plan_id: get('plan_id'),
    sort: get('sort') || 'id',
    desc: get('desc') !== 'false',
  }
  const page = Number(get('page')) || 1
  const size = Number(get('size')) || 50
  const list = useQuery({
    queryKey: ['customers', filter, page, size],
    queryFn: () => api.get<List>(`customers${query({ ...filter, page, size })}`),
    placeholderData: keepPreviousData,
    refetchInterval: 5000,
  })
  // On a phone everything about a customer stands below the name.
  const phone = Grid.useBreakpoint().md === false
  const [creating, setCreating] = useState(false)
  const [handingOut, setHandingOut] = useState<number[]>()
  const [selected, setSelected] = useState<Customer[]>([])
  const open = Number(get('open')) || null
  const groups = list.data?.groups ?? []

  const sorted = (key: string) => ({
    key,
    sorter: true,
    sortOrder: filter.sort === key ? (filter.desc ? ('descend' as const) : ('ascend' as const)) : null,
  })
  const columns: TableProps<Customer>['columns'] = [
    {
      ...sorted('name'),
      title: t('Name'),
      render: (_, c) => (
        <div style={{ maxWidth: phone ? undefined : 260 }}>
          <div className="row">
            <Tooltip title={c.devices > 0 ? t('Online') : t('Offline')}>
              <i className={c.devices > 0 ? 'dot on' : 'dot'} />
            </Tooltip>
            <button type="button" className="link cut" onClick={() => change({ open: c.id })}>
              {c.name}
            </button>
            {c.group_name && <Tag variant="filled">{c.group_name}</Tag>}
          </div>
          {phone && (
            <div style={{ display: 'grid', gap: 8, padding: '8px 0 2px 16px' }}>
              <div className="row wrap">
                <CustomerStatus status={c.status} />
                <span className="small">
                  <Ends customer={c} />
                </span>
              </div>
              <Usage customer={c} />
            </div>
          )}
          {c.exits.length > 0 && (
            <div className="soft small cut" title={c.exits.join('\n')} style={{ paddingLeft: 16 }}>
              {c.exits.join(', ')}
            </div>
          )}
          {c.note && (
            <div className="soft small cut" title={c.note} style={{ paddingLeft: 16 }}>
              {c.note}
            </div>
          )}
        </div>
      ),
    },
    { title: t('Status'), responsive: ['md'], render: (_, c) => <CustomerStatus status={c.status} /> },
    { ...sorted('used_bytes'), title: t('Traffic'), responsive: ['md'], render: (_, c) => <Usage customer={c} /> },
    { ...sorted('expires_at'), title: t('Ends'), responsive: ['md'], render: (_, c) => <Ends customer={c} /> },
    { title: t('Plan'), responsive: ['lg'], render: (_, c) => c.plan_name ?? <span className="soft">–</span> },
    {
      title: t('Devices'),
      responsive: ['md'],
      render: (_, c) => (
        <span className="numbers nowrap">
          {c.devices}
          {c.ip_limit > 0 && <span className="soft"> / {c.ip_limit}</span>}
          {c.refused > 0 && (
            <Tooltip title={t('More devices than allowed: some are turned away.')}>
              <Tag color="error" style={{ marginLeft: 8 }}>
                +{c.refused}
              </Tag>
            </Tooltip>
          )}
        </span>
      ),
    },
    {
      ...sorted('online_at'),
      title: t('Last online'),
      responsive: ['xxl'],
      render: (_, c) => (c.devices > 0 ? t('Now') : <Ago time={c.online_at} />),
    },
    {
      key: 'actions',
      align: 'right',
      fixed: phone ? undefined : 'end',
      width: 64,
      render: (_, c) => <CopyButton text={me.sub_url + c.sub_token} hint={t('Copy the subscription link')} />,
    },
  ]

  return (
    <Page
      title={t('Customers')}
      actions={
        <>
          <Button icon={<DownloadOutlined />} href={`api/customers.csv${query(filter)}`}>
            {t('Export')}
          </Button>
          <Button type="primary" icon={<PlusOutlined />} onClick={() => setCreating(true)}>
            {t('New customer')}
          </Button>
        </>
      }
    >
      <div className="toolbar">
        <Input
          allowClear
          prefix={<SearchOutlined className="soft" />}
          placeholder={t('Name, contact, note, UUID or exit IP')}
          aria-label={t('Search')}
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          style={{ width: 260 }}
        />
        <Select
          value={filter.status}
          onChange={(status) => change({ status })}
          aria-label={t('Status')}
          style={{ width: 160 }}
          options={[
            { value: '', label: t('Any status') },
            { value: 'online', label: t('Online now') },
            ...STATES.map((s) => ({ value: s, label: statusName(s) })),
          ]}
        />
        {groups.length > 0 && (
          <Select
            value={filter.group}
            onChange={(group) => change({ group })}
            aria-label={t('Group')}
            style={{ width: 150 }}
            options={[{ value: '', label: t('All groups') }, ...groups.map((g) => ({ value: g, label: g }))]}
          />
        )}
        {!!plans.data?.length && (
          <Select
            value={filter.plan_id}
            onChange={(plan_id) => change({ plan_id })}
            aria-label={t('Plan')}
            style={{ width: 150 }}
            options={[
              { value: '', label: t('All plans') },
              ...plans.data.map((p) => ({ value: String(p.id), label: p.name })),
            ]}
          />
        )}
      </div>
      {selected.length > 0 && (
        <Bulk
          customers={selected}
          total={list.data?.total ?? 0}
          onAll={async () => {
            const { items } = await api.get<List>(`customers${query({ ...filter, size: list.data?.total })}`)
            setSelected(items)
          }}
          groups={groups}
          onDone={() => setSelected([])}
        />
      )}
      {list.data ? (
        <div className="panel flush">
          <Table<Customer>
            rowKey="id"
            columns={columns}
            dataSource={list.data.items}
            scroll={phone ? undefined : { x: 'max-content' }}
            tableLayout={phone ? 'fixed' : undefined}
            rowSelection={{
              selectedRowKeys: selected.map((c) => c.id),
              preserveSelectedRowKeys: true,
              onChange: (ids, rows) => {
                // The table only knows those that it has shown.
                const known = new Map([...selected, ...rows.filter(Boolean)].map((c) => [c.id, c]))
                setSelected(ids.flatMap((id) => known.get(Number(id)) ?? []))
              },
            }}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={
                    filter.search || filter.status || filter.group || filter.plan_id
                      ? t('Nobody matches these filters')
                      : t('No customers yet')
                  }
                />
              ),
            }}
            onChange={(pages, _, sorter) => {
              const by = Array.isArray(sorter) ? sorter[0] : sorter
              const sort = by?.order ? String(by.columnKey) : ''
              const sameOrder = (sort || 'id') === filter.sort && (by?.order !== 'ascend') === filter.desc
              change({
                sort,
                desc: by?.order === 'ascend' ? 'false' : '',
                size: pages.pageSize === 50 ? '' : pages.pageSize,
                page: sameOrder ? pages.current : '',
              })
            }}
            pagination={{
              current: page,
              pageSize: size,
              total: list.data.total,
              showSizeChanger: true,
              pageSizeOptions: [20, 50, 100, 200],
              hideOnSinglePage: list.data.total <= 20,
              showTotal: (total) => t('{n} {n|customer|customers}', { n: total }),
              style: { paddingInline: 16 },
            }}
          />
        </div>
      ) : (
        <Waiting error={list.error} retry={list.refetch} />
      )}
      {creating && (
        <CustomerForm
          groups={groups}
          onClose={() => setCreating(false)}
          onCreated={(ids) => (ids.length === 1 ? change({ open: ids[0] }) : setHandingOut(ids))}
        />
      )}
      {handingOut && <AddressesModal ids={handingOut} onClose={() => setHandingOut(undefined)} />}
      <CustomerDrawer id={open} groups={groups} onClose={() => change({ open: null })} />
    </Page>
  )
}

/** What can be done with several customers at once. */
function Bulk(props: {
  customers: Customer[]
  /** How many the filters let through, on all pages. */
  total: number
  onAll: () => Promise<void>
  groups: string[]
  onDone: () => void
}) {
  const { customers, total, groups, onDone } = props
  const { modal } = App.useApp()
  const action = useAction()
  const [renewing, setRenewing] = useState(false)
  const [handingOut, setHandingOut] = useState(false)
  const [giving, setGiving] = useState(false)
  const [asking, setAsking] = useState<'quota' | 'group'>()
  const [amount, setAmount] = useState<number | null>(10)
  const [group, setGroup] = useState('')

  async function run(what: { type: string; bytes?: number; group?: string }, done: string) {
    const ids = customers.map((c) => c.id)
    if (await action.run(() => api.post('customers/bulk', { ids, action: what }), done)) {
      setAsking(undefined)
      onDone()
    }
  }
  return (
    <div className="panel" style={{ padding: '10px 16px', marginBottom: 14 }}>
      <Space wrap>
        <b>{t('{n} selected', { n: customers.length })}</b>
        {customers.length < total && (
          <Button size="small" type="link" onClick={() => action.run(props.onAll)}>
            {t('Select all {n}', { n: total })}
          </Button>
        )}
        <Button size="small" onClick={() => setHandingOut(true)}>
          {t('Links and QR codes')}
        </Button>
        <Button size="small" onClick={() => setRenewing(true)}>
          {t('Renew')}
        </Button>
        <Button size="small" onClick={() => setGiving(true)}>
          {t('Give exit IPs …')}
        </Button>
        <Button size="small" onClick={() => setAsking('quota')}>
          {t('Add traffic')}
        </Button>
        <Button size="small" onClick={() => run({ type: 'reset_usage' }, t('Set to zero'))}>
          {t('Set the used traffic back to zero')}
        </Button>
        <Button size="small" onClick={() => setAsking('group')}>
          {t('Change group')}
        </Button>
        <Button size="small" onClick={() => run({ type: 'enable' }, t('Enabled'))}>
          {t('Enable')}
        </Button>
        <Button size="small" onClick={() => run({ type: 'disable' }, t('Disabled'))}>
          {t('Disable')}
        </Button>
        <Button
          size="small"
          danger
          onClick={() =>
            modal.confirm({
              title: t('Delete {n} {n|customer|customers}?', { n: customers.length }),
              content: customers
                .slice(0, 12)
                .map((c) => c.name)
                .join(', ')
                .concat(customers.length > 12 ? ' …' : ''),
              okText: t('Delete'),
              okButtonProps: { danger: true },
              onOk: () => run({ type: 'delete' }, t('Deleted')),
            })
          }
        >
          {t('Delete')}
        </Button>
        <Button size="small" type="text" onClick={onDone}>
          {t('Clear the selection')}
        </Button>
      </Space>
      {handingOut && <AddressesModal ids={customers.map((c) => c.id)} onClose={() => setHandingOut(false)} />}
      {giving && (
        <GiveExits
          customers={customers}
          onClose={(done) => {
            setGiving(false)
            if (done) onDone()
          }}
        />
      )}
      {renewing && (
        <RenewModal
          customers={customers}
          onClose={(done) => {
            setRenewing(false)
            if (done) onDone()
          }}
        />
      )}
      <Modal
        open={asking === 'quota'}
        title={t('Add traffic')}
        okText={t('Add')}
        okButtonProps={{ disabled: !amount }}
        confirmLoading={action.busy}
        onCancel={() => setAsking(undefined)}
        onOk={() => run({ type: 'add_quota', bytes: Math.round((amount ?? 0) * GB) }, t('Added'))}
      >
        <p>{t('Customers without a limit stay without one.')}</p>
        <Amount unit="GB" value={amount} onChange={setAmount} precision={2} autoFocus />
      </Modal>
      <Modal
        open={asking === 'group'}
        title={t('Change group')}
        okText={t('Save')}
        confirmLoading={action.busy}
        onCancel={() => setAsking(undefined)}
        onOk={() => run({ type: 'set_group', group }, t('Saved'))}
      >
        <p>{t('Choose a group or type a new one. Empty takes them out of their group.')}</p>
        <GroupInput groups={groups} value={group} onChange={(value?: string) => setGroup(value ?? '')} />
      </Modal>
    </div>
  )
}
