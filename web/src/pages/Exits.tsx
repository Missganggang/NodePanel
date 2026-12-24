import {
  DeleteOutlined,
  DownloadOutlined,
  EditOutlined,
  MoreOutlined,
  PlusOutlined,
  PoweroffOutlined,
  ReloadOutlined,
  SearchOutlined,
  SwapOutlined,
  TeamOutlined,
  UserAddOutlined,
} from '@ant-design/icons'
import {
  App,
  Button,
  DatePicker,
  Dropdown,
  Empty,
  Form,
  Grid,
  Input,
  InputNumber,
  Modal,
  Select,
  Space,
  Switch,
  Table,
  type TableProps,
  Tooltip,
} from 'antd'
import type { Dayjs } from 'dayjs'
import { useState } from 'react'
import { useNavigate } from 'react-router'
import { type Exit, api } from '../api'
import {
  ExitSelect,
  ExitState,
  countryName,
  exitLatency,
  exitTrouble,
  exitUdp,
  matchesExit,
} from '../components/exits'
import {
  Ago,
  Hint,
  Page,
  Paged,
  Sheet,
  Waiting,
  fromPicker,
  toPicker,
  useAction,
  useExits,
} from '../components/ui'
import { ago, bytes, date } from '../format'
import { t, translateError } from '../i18n'
import { AddExits, PasteList, usePasted } from './AddExits'

type Show = '' | 'free' | 'used' | 'trouble' | 'off'
type Open =
  | { kind: 'add' }
  | { kind: 'give' | 'replace'; ids: number[] }
  | { kind: 'edit' | 'move'; exit: Exit }

const isShown = (exit: Exit, show: Show) =>
  ({
    '': true,
    free: exit.customers.length === 0 && exit.enabled && exit.state !== 'broken',
    used: exit.customers.length > 0,
    trouble: exit.state === 'broken' || exit.state === 'partly',
    off: !exit.enabled,
  })[show]

export function Exits() {
  const exits = useExits()
  const action = useAction()
  const { modal, message } = App.useApp()
  const [search, setSearch] = useState('')
  const [show, setShow] = useState<Show>('')
  const [country, setCountry] = useState('')
  const [chosen, setChosen] = useState<number[]>([])
  const [open, setOpen] = useState<Open>()
  // On a phone everything about an exit stands below its address.
  const phone = Grid.useBreakpoint().md === false
  const all = exits.data ?? []
  const countries = [...new Set(all.map((e) => e.country).filter(Boolean))].sort()
  const shown = all.filter(
    (e) => isShown(e, show) && (!country || e.country === country) && matchesExit(e, search),
  )
  const isChosen = new Set(chosen)
  const picked = all.filter((e) => isChosen.has(e.id))
  const free = picked.filter((e) => e.customers.length === 0)
  const count = (kind: Show) => all.filter((e) => isShown(e, kind)).length

  const check = (ids: number[]) => action.run(() => api.post('exits/check', { ids }))
  const remove = (list: Exit[]) =>
    modal.confirm({
      title: list.length === 1 ? t('Delete {name}?', { name: list[0]?.title ?? '' }) : t('Delete {n} exit IPs?', { n: list.length }),
      content: t('Those that customers use stay in the pool.'),
      okText: t('Delete'),
      okButtonProps: { danger: true },
      onOk: () =>
        action.run(async () => {
          const ids = list.map((e) => e.id)
          const { deleted, in_use } = await api.post<{ deleted: number; in_use: number }>('exits/delete', { ids })
          setChosen([])
          if (in_use > 0) message.warning(t('{deleted} deleted, {kept} are in use and stay', { deleted, kept: in_use }), 6)
          else message.success(t('Deleted'))
        }),
    })
  const toggle = (e: Exit) =>
    action.run(
      () => api.put(`exits/${e.id}`, { ...toInput(e), enabled: !e.enabled }),
      e.enabled ? t('Switched off') : t('Switched on'),
    )

  const columns: TableProps<Exit>['columns'] = [
    {
      title: t('Exit IP'),
      sorter: (a, b) => a.title.localeCompare(b.title, undefined, { numeric: true }),
      render: (_, e) => {
        const more = [e.name && e.ip, e.country && countryName(e.country), e.note].filter(Boolean).join(' · ')
        return (
          <div style={{ maxWidth: phone ? undefined : 230 }}>
            <button type="button" className="link cut" style={{ maxWidth: '100%' }} onClick={() => setOpen({ kind: 'edit', exit: e })}>
              {e.title}
            </button>
            <div className="soft small cut numbers" title={more}>
              {more || `${e.host}:${e.port}`}
            </div>
            {phone && (
              <div style={{ display: 'grid', gap: 4, paddingTop: 6 }}>
                <Found exit={e} />
                <People exit={e} />
              </div>
            )}
          </div>
        )
      },
    },
    {
      title: 'SOCKS5',
      responsive: ['xl'],
      sorter: (a, b) => a.host.localeCompare(b.host, undefined, { numeric: true }),
      render: (_, e) => (
        <div className="small numbers cut" style={{ maxWidth: 180 }} title={`${e.host}:${e.port}`}>
          {e.host}:{e.port}
        </div>
      ),
    },
    {
      title: t('Status'),
      responsive: ['md'],
      render: (_, e) => (
        <div style={{ maxWidth: 210 }}>
          <Found exit={e} />
        </div>
      ),
    },
    {
      title: t('Customers'),
      responsive: ['md'],
      sorter: (a, b) => a.customers.length - b.customers.length,
      render: (_, e) => (
        <div style={{ maxWidth: 160 }}>
          <People exit={e} />
        </div>
      ),
    },
    {
      title: t('Traffic'),
      align: 'right',
      responsive: ['md'],
      sorter: (a, b) => a.up + a.down - b.up - b.down,
      render: (_, e) => (
        <Tooltip title={t('Download {down}, upload {up}', { down: bytes(e.down), up: bytes(e.up) })}>
          <span className="numbers nowrap">{bytes(e.up + e.down)}</span>
        </Tooltip>
      ),
    },
    {
      title: t('Rented until'),
      responsive: ['lg'],
      sorter: (a, b) => (a.expires_at ?? Infinity) - (b.expires_at ?? Infinity),
      render: (_, e) => <Rented until={e.expires_at} />,
    },
    {
      align: 'right',
      width: 56,
      fixed: phone ? undefined : 'right',
      render: (_, e) => (
        <Dropdown
          trigger={['click']}
          menu={{
            items: [
              {
                key: 'give',
                icon: <UserAddOutlined />,
                label: t('Give to a customer …'),
                disabled: !e.enabled,
              },
              { key: 'check', icon: <ReloadOutlined />, label: t('Check now'), disabled: !e.enabled },
              { key: 'edit', icon: <EditOutlined />, label: t('Edit') },
              { key: 'replace', icon: <SwapOutlined />, label: t('Put another SOCKS5 server behind it …') },
              {
                key: 'move',
                icon: <TeamOutlined />,
                label: t('Move its customers to another one …'),
                disabled: e.customers.length === 0,
              },
              { key: 'toggle', icon: <PoweroffOutlined />, label: e.enabled ? t('Switch off') : t('Switch on') },
              { type: 'divider' },
              {
                key: 'delete',
                icon: <DeleteOutlined />,
                danger: true,
                label: t('Delete …'),
                disabled: e.customers.length > 0,
              },
            ],
            onClick: ({ key }) => {
              if (key === 'give' || key === 'replace') setOpen({ kind: key, ids: [e.id] })
              if (key === 'edit' || key === 'move') setOpen({ kind: key, exit: e })
              if (key === 'check') check([e.id])
              if (key === 'delete') remove([e])
              if (key === 'toggle') {
                if (!e.enabled || e.customers.length === 0) toggle(e)
                else {
                  modal.confirm({
                    title: t('Switch off {name}?', { name: e.title }),
                    content: t('The links that lead out through it stop working until it is switched on again.'),
                    okText: t('Switch off'),
                    okButtonProps: { danger: true },
                    onOk: () => toggle(e),
                  })
                }
              }
            },
          }}
        >
          <Button type="text" icon={<MoreOutlined />} aria-label={t('More')} />
        </Dropdown>
      ),
    },
  ]

  return (
    <Page
      title={t('Exit IPs')}
      actions={
        <>
          {all.length > 0 && (
            <>
              <Button icon={<DownloadOutlined />} href="api/exits.csv">
                {t('Export')}
              </Button>
              <Button icon={<ReloadOutlined />} onClick={() => check(all.filter((e) => e.enabled).map((e) => e.id))}>
                {t('Check all')}
              </Button>
            </>
          )}
          <Button type="primary" icon={<PlusOutlined />} onClick={() => setOpen({ kind: 'add' })}>
            {t('Add exit IPs')}
          </Button>
        </>
      }
    >
      <Hint>
        {t(
          'SOCKS5 servers that customers leave through, so that websites see their IP address instead of the one of your server. Paste a list, and each line becomes a VLESS address, a Hysteria2 address and a subscription link.',
        )}
      </Hint>
      {!exits.data && <Waiting error={exits.error} retry={exits.refetch} />}
      {exits.data && all.length === 0 && (
        <div className="panel">
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('No exit IPs yet')}>
            <Button type="primary" onClick={() => setOpen({ kind: 'add' })}>
              {t('Paste a list')}
            </Button>
          </Empty>
        </div>
      )}
      {all.length > 0 && (
        <>
          <div className="toolbar">
            <Input
              allowClear
              prefix={<SearchOutlined className="soft" />}
              placeholder={t('IP address, country, customer or note')}
              aria-label={t('Search')}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
              style={{ width: 310 }}
            />
            <Select<Show>
              value={show}
              onChange={setShow}
              aria-label={t('Status')}
              style={{ width: 190 }}
              options={[
                { value: '', label: t('All ({n})', { n: all.length }) },
                { value: 'free', label: t('Free ({n})', { n: count('free') }) },
                { value: 'used', label: t('In use ({n})', { n: count('used') }) },
                { value: 'trouble', label: t('With a problem ({n})', { n: count('trouble') }) },
                { value: 'off', label: t('Switched off ({n})', { n: count('off') }) },
              ]}
            />
            {countries.length > 1 && (
              <Select
                value={country}
                onChange={setCountry}
                aria-label={t('Country')}
                style={{ width: 170 }}
                showSearch={{ optionFilterProp: 'label' }}
                options={[
                  { value: '', label: t('All countries') },
                  ...countries.map((code) => ({ value: code, label: countryName(code) })),
                ]}
              />
            )}
          </div>
          {picked.length > 0 && (
            <div className="panel" style={{ padding: '10px 16px', marginBottom: 14 }}>
              <Space wrap>
                <b>{t('{n} chosen', { n: picked.length })}</b>
                {shown.some((e) => !isChosen.has(e.id)) && (
                  <Button size="small" type="link" onClick={() => setChosen(shown.map((e) => e.id))}>
                    {t('Choose all {n}', { n: shown.length })}
                  </Button>
                )}
                <Button size="small" onClick={() => setOpen({ kind: 'give', ids: chosen })}>
                  {t('Give to customers …')}
                </Button>
                <Button size="small" onClick={() => check(chosen)}>
                  {t('Check')}
                </Button>
                <Button size="small" onClick={() => setOpen({ kind: 'replace', ids: chosen })}>
                  {t('Put other SOCKS5 servers behind them …')}
                </Button>
                <Button size="small" danger disabled={free.length === 0} onClick={() => remove(picked)}>
                  {t('Delete')}
                </Button>
                <Button size="small" type="text" onClick={() => setChosen([])}>
                  {t('Clear the selection')}
                </Button>
              </Space>
            </div>
          )}
          <div className="panel flush">
            <Table<Exit>
              rowKey="id"
              columns={columns}
              dataSource={shown}
              tableLayout={phone ? 'fixed' : undefined}
              scroll={phone ? undefined : { x: 'max-content' }}
              rowSelection={{
                selectedRowKeys: chosen,
                preserveSelectedRowKeys: true,
                onChange: (keys) => setChosen(keys.map(Number)),
              }}
              locale={{
                emptyText: <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('Nothing matches these filters')} />,
              }}
              pagination={{
                defaultPageSize: 50,
                pageSizeOptions: [20, 50, 100, 200],
                showSizeChanger: true,
                hideOnSinglePage: shown.length <= 20,
                style: { paddingInline: 16 },
              }}
            />
          </div>
        </>
      )}
      {open?.kind === 'add' && <AddExits onClose={() => setOpen(undefined)} />}
      {open?.kind === 'give' && (
        <AddExits
          ids={open.ids}
          onClose={() => {
            setOpen(undefined)
            setChosen([])
          }}
        />
      )}
      {open?.kind === 'replace' && (
        <Replace
          exits={all.filter((e) => open.ids.includes(e.id))}
          onClose={(done) => {
            setOpen(undefined)
            if (done) setChosen([])
          }}
        />
      )}
      {open?.kind === 'edit' && <EditExit exit={open.exit} onClose={() => setOpen(undefined)} />}
      {open?.kind === 'move' && <Move exit={open.exit} onClose={() => setOpen(undefined)} />}
    </Page>
  )
}

/** What the servers found out about an exit when they last checked it. */
function Found({ exit }: { exit: Exit }) {
  const [latency, udp] = [exitLatency(exit), exitUdp(exit)]
  const known = !exit.checking && exit.enabled && exit.state !== 'broken'
  return (
    <div>
      <ExitState exit={exit} />
      {known && latency !== undefined && (
        <span className="soft small numbers nowrap" style={{ marginInlineStart: 8 }}>
          {latency} ms
        </span>
      )}
      {!exit.checking && exit.state === 'broken' && <div className="soft small">{exitTrouble(exit)}</div>}
      {known && udp === false && <div className="soft small">{t('without UDP')}</div>}
    </div>
  )
}

/** The customers who leave through an exit; the first two by name. */
function People({ exit }: { exit: Exit }) {
  const navigate = useNavigate()
  const { customers } = exit
  if (customers.length === 0) return <span className="soft">{t('Free')}</span>
  return (
    <Tooltip title={customers.length > 2 && customers.map((c) => c.name).join(', ')}>
      <div>
        {customers.slice(0, 2).map((c) => (
          <div key={c.id} className="cut">
            <button type="button" className="link" onClick={() => navigate(`/customers?open=${c.id}`)}>
              {c.name}
            </button>
          </div>
        ))}
        {customers.length > 2 && <span className="soft small">+{customers.length - 2}</span>}
      </div>
    </Tooltip>
  )
}

function Rented({ until }: { until: number | null }) {
  if (until === null) return <span className="soft">–</span>
  const left = until - Date.now() / 1000
  const color = left < 0 ? 'var(--critical)' : left < 3 * 86400 ? 'var(--orange)' : undefined
  return (
    <div className="nowrap numbers">
      {date(until)}
      <div className="small" style={{ color: color ?? 'var(--soft)' }}>
        {ago(until)}
      </div>
    </div>
  )
}

const toInput = (e: Exit) => ({
  name: e.name,
  server: { host: e.host, port: e.port, username: e.username, password: e.password },
  enabled: e.enabled,
  expires_at: e.expires_at,
  note: e.note,
})

interface Fields {
  name: string
  host: string
  port: number
  username: string
  password: string
  enabled: boolean
  until: Dayjs | null
  note: string
}

function EditExit({ exit, onClose }: { exit: Exit; onClose: () => void }) {
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  async function save() {
    const f = await action.fields()
    if (!f) return
    const input = {
      name: f.name ?? '',
      server: { host: f.host, port: f.port, username: f.username ?? '', password: f.password ?? '' },
      enabled: f.enabled,
      expires_at: f.until ? fromPicker(f.until) : null,
      note: f.note ?? '',
    }
    if (await action.run(() => api.put(`exits/${exit.id}`, input), t('Saved'))) onClose()
  }
  return (
    <Sheet open title={t('Edit {name}', { name: exit.title })} onClose={onClose} onSave={save} busy={action.busy}>
      <Form<Fields>
        form={form}
        layout="vertical"
        autoComplete="off"
        initialValues={{ ...exit, until: exit.expires_at === null ? null : toPicker(exit.expires_at) }}
      >
        <Form.Item
          name="name"
          label={t('Name')}
          extra={t('Customers see it in their app. Empty means the country and the IP address.')}
        >
          <Input maxLength={64} placeholder={exit.name ? undefined : exit.title} />
        </Form.Item>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="host"
            label={t('SOCKS5 server')}
            className="grow"
            rules={[{ required: true, whitespace: true, message: t('Enter an address') }]}
          >
            <Input spellCheck={false} />
          </Form.Item>
          <Form.Item name="port" label={t('Port')} rules={[{ required: true, message: t('Enter a number') }]}>
            <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 100 }} />
          </Form.Item>
        </div>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item name="username" label={t('User name')} className="grow">
            <Input spellCheck={false} autoComplete="off" />
          </Form.Item>
          <Form.Item name="password" label={t('Password')} className="grow">
            <Input.Password autoComplete="new-password" />
          </Form.Item>
        </div>
        <Hint>{t('With another server behind it, customers keep their links and leave through the new one within seconds.')}</Hint>
        <Form.Item name="until" label={t('Rented until')} extra={t('Only a reminder: you get a message in Telegram three days before.')}>
          <DatePicker showTime={{ format: 'HH:mm' }} format="YYYY-MM-DD HH:mm" style={{ width: '100%' }} />
        </Form.Item>
        <Form.Item name="note" label={t('Note')} extra={t('Only visible here.')}>
          <Input.TextArea autoSize={{ minRows: 2, maxRows: 6 }} />
        </Form.Item>
        <Form.Item name="enabled" label={t('In use')} valuePropName="checked">
          <Switch />
        </Form.Item>
      </Form>
      {exit.checks.length > 0 && (
        <>
          <b>{t('What the servers found out')}</b>
          <div className="lines">
            {exit.checks.map((c) => (
              <div key={c.node_id}>
                <span style={{ flex: '0 0 30%' }} className="cut">
                  {c.node}
                </span>
                <span className="grow">
                  {c.error ? translateError('', c.error) : [`${c.latency_ms} ms`, c.udp !== null && (c.udp ? 'UDP' : t('without UDP'))].filter(Boolean).join(' · ')}
                </span>
                <span className="soft small">
                  <Ago time={c.checked_at} />
                </span>
              </div>
            ))}
          </div>
        </>
      )}
    </Sheet>
  )
}

/** New SOCKS5 servers behind exits that customers use already, for when some went bad or ran out. */
function Replace({ exits, onClose }: { exits: Exit[]; onClose: (done: boolean) => void }) {
  const action = useAction()
  const pasted = usePasted()
  const [until, setUntil] = useState<Dayjs | null>(null)
  const { usable, waiting } = pasted
  const fits = usable.length === exits.length && !waiting
  return (
    <Modal
      open
      width={680}
      title={
        exits.length === 1
          ? t('Another SOCKS5 server behind {name}', { name: exits[0]?.title ?? '' })
          : t('Other SOCKS5 servers behind {n} exit IPs', { n: exits.length })
      }
      okText={t('Replace')}
      okButtonProps={{ disabled: !fits }}
      confirmLoading={action.busy}
      mask={{ closable: false }}
      onCancel={() => onClose(false)}
      onOk={async () => {
        const input = {
          ids: exits.map((e) => e.id),
          servers: usable.map(({ server, name }) => ({ server, name })),
          expires_at: until ? fromPicker(until) : null,
        }
        if (await action.run(() => api.post('exits/replace', input), t('Replaced'))) onClose(true)
      }}
    >
      <Hint>
        {t('Customers keep their links and QR codes. Within seconds they leave through the new server.')}{' '}
        {exits.length > 1 && t('Paste {n} lines: the first one takes the place of the first exit IP below, and so on.', { n: exits.length })}
      </Hint>
      <PasteList pasted={pasted} rows={exits.length === 1 ? 2 : 6} />
      {exits.length > 1 && (
        <div style={{ marginBottom: 16 }}>
          <Paged rows={exits} className="lines" style={{ maxHeight: 260, overflow: 'auto' }}>
            {(e, place) => {
              const server = usable[place]?.server
              return (
                <div key={e.id}>
                  <span className="grow cut">{e.title}</span>
                  <SwapOutlined className="soft" />
                  <span className="grow cut numbers">{server ? `${server.host}:${server.port}` : '…'}</span>
                </div>
              )
            }}
          </Paged>
        </div>
      )}
      {!waiting && usable.length > 0 && !fits && (
        <Hint>{t('{wanted} are needed, {given} are there.', { wanted: exits.length, given: usable.length })}</Hint>
      )}
      <div className="row wrap">
        {t('Rented until')}
        <DatePicker value={until} onChange={setUntil} placeholder={t('Not known')} />
      </div>
    </Modal>
  )
}

function Move({ exit, onClose }: { exit: Exit; onClose: () => void }) {
  const action = useAction()
  const [to, setTo] = useState<number>()
  return (
    <Modal
      open
      title={t('Move the customers of {name}', { name: exit.title })}
      okText={t('Move')}
      okButtonProps={{ disabled: to === undefined }}
      confirmLoading={action.busy}
      onCancel={onClose}
      onOk={async () => {
        if (await action.run(() => api.post(`exits/${exit.id}/move`, { to }), t('Moved'))) onClose()
      }}
    >
      <p>
        {t('{n} {n|customer|customers}', { n: exit.customers.length })}: {exit.customers.map((c) => c.name).join(', ')}
      </p>
      <Hint>{t('They keep their links and QR codes, and leave through the other exit IP within seconds.')}</Hint>
      <ExitSelect value={to} onChange={setTo} taken={new Set([exit.id])} placeholder={t('Choose an exit IP')} />
    </Modal>
  )
}
