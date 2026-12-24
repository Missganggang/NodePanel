import {
  DeleteOutlined,
  EditOutlined,
  ExportOutlined,
  KeyOutlined,
  MoreOutlined,
  PoweroffOutlined,
  RedoOutlined,
} from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import {
  Alert,
  App,
  Button,
  Checkbox,
  Collapse,
  Drawer,
  Dropdown,
  Form,
  Input,
  InputNumber,
  Modal,
  Tooltip,
} from 'antd'
import { useState } from 'react'
import { useMe } from '../App'
import { type CustomerDetail, api } from '../api'
import { AddressLines } from '../components/Addresses'
import { TrafficChart } from '../components/charts'
import { ExitState } from '../components/exits'
import {
  Ago,
  CopyButton,
  CopyField,
  CustomerStatus,
  Ends,
  Hint,
  Panel,
  Qr,
  Usage,
  Waiting,
  countModeName,
  resetOptions,
  useAction,
  useExits,
  useInbounds,
  useNodes,
} from '../components/ui'
import { bytes, date, dateTime, money } from '../format'
import { t } from '../i18n'
import { CustomerForm } from './CustomerForm'
import { RenewModal } from './Renew'

export function CustomerDrawer(props: { id: number | null; groups: string[]; onClose: () => void }) {
  const detail = useQuery({
    queryKey: ['customer', props.id],
    queryFn: () => api.get<CustomerDetail>(`customers/${props.id}`),
    enabled: props.id !== null,
    refetchInterval: 5000,
  })
  return (
    <Drawer
      open={props.id !== null}
      onClose={props.onClose}
      size={760}
      destroyOnHidden
      title={detail.data?.name ?? t('Customer')}
      styles={{ wrapper: { maxWidth: '100vw' }, body: { background: 'var(--page)' } }}
    >
      {detail.data && detail.data.id === props.id ? (
        <Detail customer={detail.data} groups={props.groups} onClose={props.onClose} />
      ) : (
        <Waiting error={detail.error} retry={detail.refetch} />
      )}
    </Drawer>
  )
}

function Detail({ customer: c, ...props }: { customer: CustomerDetail; groups: string[]; onClose: () => void }) {
  const me = useMe()
  const { modal } = App.useApp()
  const action = useAction()
  const nodes = useNodes()
  const inbounds = useInbounds()
  const exits = useExits()
  const [editing, setEditing] = useState(false)
  const [renewing, setRenewing] = useState(false)
  const [paying, setPaying] = useState(false)
  const [rotating, setRotating] = useState(false)
  const path = `customers/${c.id}`
  const nodeName = (id: number) => nodes.data?.find((n) => n.id === id)?.name ?? '–'
  const access = {
    all: t('All servers'),
    plan: t('Those of the plan'),
    custom: c.inbound_ids
      .map((id) => inbounds.data?.find((i) => i.id === id))
      .filter((i) => i !== undefined)
      .map((i) => `${i.node_name}:${i.port}`)
      .join(', '),
  }[c.access]

  const bulk = (type: string, done: string) =>
    action.run(() => api.post('customers/bulk', { ids: [c.id], action: { type } }), done)

  return (
    <div className="stack">
      <div className="row wrap">
        <CustomerStatus status={c.status} />
        {c.active_devices.length > 0 && (
          <span className="row">
            <i className="dot on" />
            {t('{n} {n|device|devices} online', { n: c.active_devices.length })}
          </span>
        )}
        <span className="grow" />
        <Button type="primary" onClick={() => setRenewing(true)}>
          {t('Renew')}
        </Button>
        <Button icon={<EditOutlined />} onClick={() => setEditing(true)}>
          {t('Edit')}
        </Button>
        <Dropdown
          trigger={['click']}
          menu={{
            items: [
              { key: 'reset', icon: <RedoOutlined />, label: t('Set the used traffic back to zero') },
              { key: 'rotate', icon: <KeyOutlined />, label: t('New access data …') },
              {
                key: 'toggle',
                icon: <PoweroffOutlined />,
                label: c.enabled ? t('Disable') : t('Enable'),
              },
              { type: 'divider' },
              { key: 'delete', icon: <DeleteOutlined />, danger: true, label: t('Delete …') },
            ],
            onClick: ({ key }) => {
              if (key === 'reset') action.run(() => api.post(`${path}/reset`), t('Set to zero'))
              if (key === 'rotate') setRotating(true)
              if (key === 'toggle') bulk(c.enabled ? 'disable' : 'enable', c.enabled ? t('Disabled') : t('Enabled'))
              if (key === 'delete') {
                modal.confirm({
                  title: t('Delete {name}?', { name: c.name }),
                  content: t('Their connection stops at once. Payments stay in the books.'),
                  okText: t('Delete'),
                  okButtonProps: { danger: true },
                  onOk: async () => {
                    if (await action.run(() => api.delete(path), t('Deleted'))) props.onClose()
                  },
                })
              }
            },
          }}
        >
          <Button icon={<MoreOutlined />} aria-label={t('More')} loading={action.busy} />
        </Dropdown>
      </div>

      <Panel title={t('Subscription')}>
        <div className="row wrap" style={{ alignItems: 'flex-start', gap: 20 }}>
          <Qr text={c.sub_url} size={150} />
          <div className="grow" style={{ minWidth: 260 }}>
            <Hint>
              {t('One link for all servers. The app of the customer keeps itself up to date when servers change.')}
            </Hint>
            <CopyField text={c.sub_url} />
            <div className="row wrap" style={{ marginTop: 12 }}>
              <Button icon={<ExportOutlined />} href={c.sub_url} target="_blank" rel="noreferrer">
                {t("Customer's page")}
              </Button>
              {me.telegram && (
                <CopyButton
                  text={`https://t.me/${me.telegram}?start=${c.sub_token}`}
                  label={t('Copy Telegram link')}
                />
              )}
            </div>
          </div>
        </div>
        {c.links.length === 0 && (
          <Alert
            type="warning"
            showIcon
            style={{ marginTop: 16 }}
            title={t('There is no server this customer may use yet.')}
          />
        )}
        {c.links.length > 0 && (
          <Collapse
            ghost
            style={{ marginTop: 12 }}
            defaultActiveKey={c.links.length <= 6 ? ['links'] : []}
            items={[
              {
                key: 'links',
                label: t('Single links ({n})', { n: c.links.length }),
                children: <AddressLines links={c.links} />,
              },
            ]}
          />
        )}
      </Panel>

      <Panel>
        <dl className="facts">
          <dt>{t('Traffic')}</dt>
          <dd>
            <Usage customer={c} />
            {c.count_mode && <div className="soft small">{countModeName(c.count_mode)}</div>}
          </dd>
          <dt>{t('Ends')}</dt>
          <dd>
            <Ends customer={c} />
          </dd>
          <dt>{t('Traffic resets')}</dt>
          <dd>
            {resetOptions().find((o) => o.value === c.reset_period)?.label}
            {c.next_reset_at && (
              <span className="soft"> · {t('next on {date}', { date: date(c.next_reset_at) })}</span>
            )}
          </dd>
          <dt>{t('Devices')}</dt>
          <dd>{c.ip_limit ? t('{n} at the same time', { n: c.ip_limit }) : t('No limit')}</dd>
          <dt>{t('Plan')}</dt>
          <dd>{c.plan_name ?? '–'}</dd>
          <dt>{t('Servers')}</dt>
          <dd>{access || '–'}</dd>
          {c.lines.length > 0 && (
            <>
              <dt>{t('Exit IPs')}</dt>
              <dd style={{ display: 'grid', gap: 4 }}>
                {c.lines.map((line) => {
                  const exit = exits.data?.find((e) => e.id === line.exit_id)
                  return (
                    <div key={line.slot} className="row">
                      {line.exit_id === null ? t('The server’s own address') : (exit?.title ?? '…')}
                      {exit && exit.state !== 'works' && <ExitState exit={exit} />}
                    </div>
                  )
                })}
              </dd>
            </>
          )}
          {c.group_name && (
            <>
              <dt>{t('Group')}</dt>
              <dd>{c.group_name}</dd>
            </>
          )}
          {c.contact && (
            <>
              <dt>{t('Contact')}</dt>
              <dd>{c.contact}</dd>
            </>
          )}
          {c.note && (
            <>
              <dt>{t('Note')}</dt>
              <dd style={{ whiteSpace: 'pre-wrap' }}>{c.note}</dd>
            </>
          )}
          <dt>{t('Last online')}</dt>
          <dd>
            <Ago time={c.online_at} />
            {c.online_at === null && (
              <div className="soft small">
                {t('Not connected yet. If it does not work, the customer should update the app first.')}
              </div>
            )}
          </dd>
          <dt>{t('Created')}</dt>
          <dd>{dateTime(c.created_at)}</dd>
          <dt>{t('Traffic in total')}</dt>
          <dd>
            {t('Download {down}, upload {up}', { down: bytes(c.total_down), up: bytes(c.total_up) })}
          </dd>
        </dl>
      </Panel>

      <TrafficChart title={t('Last 30 days')} points={c.usage} />

      <Panel title={t('Devices')}>
        {c.active_devices.length === 0 && c.refused_devices.length === 0 && (
          <div className="soft">{t('None online right now')}</div>
        )}
        <div className="lines">
          {c.active_devices.map((d) => (
            <div key={d.ip + d.node_id}>
              <i className="dot on" />
              <span className="grow cut numbers">{d.ip}</span>
              <span className="soft">{nodeName(d.node_id)}</span>
              <span className="soft small nowrap">
                {t('since')} <Ago time={d.since} />
              </span>
            </div>
          ))}
          {c.refused_devices.map((d) => (
            <div key={`x${d.ip}${d.node_id}`}>
              <Tooltip title={t('More devices than allowed: this one was turned away for now.')}>
                <i className="dot" style={{ background: 'var(--critical)' }} />
              </Tooltip>
              <span className="grow cut numbers">{d.ip}</span>
              <span className="soft">{t('turned away')}</span>
            </div>
          ))}
        </div>
        {c.addresses.length > 0 && (
          <Collapse
            ghost
            items={[
              {
                key: 'addresses',
                label: t('Earlier addresses'),
                children: (
                  <div className="lines">
                    {c.addresses.map((a) => (
                      <div key={a.ip + a.node}>
                        <span className="grow cut numbers">{a.ip}</span>
                        <span className="soft">{a.node ?? '–'}</span>
                        <Ago time={a.last_at} />
                      </div>
                    ))}
                  </div>
                ),
              },
            ]}
          />
        )}
      </Panel>

      <Panel
        title={t('Payments')}
        extra={
          <Button size="small" onClick={() => setPaying(true)}>
            {t('Add')}
          </Button>
        }
      >
        {c.payments.length === 0 && <div className="soft">{t('None yet')}</div>}
        <div className="lines">
          {c.payments.map((p) => (
            <div key={p.id}>
              <span className="numbers nowrap">{dateTime(p.created_at)}</span>
              <span className="grow cut soft">{[p.plan_name, p.note].filter(Boolean).join(' · ')}</span>
              <b className="numbers nowrap">{money(p.amount_cents)}</b>
            </div>
          ))}
        </div>
      </Panel>

      {editing && <CustomerForm customer={c} groups={props.groups} onClose={() => setEditing(false)} />}
      {renewing && <RenewModal customers={[c]} onClose={() => setRenewing(false)} />}
      {paying && <PaymentModal customer={c} onClose={() => setPaying(false)} />}
      {rotating && <RotateModal customer={c} onClose={() => setRotating(false)} />}
    </div>
  )
}

export function PaymentModal(props: { customer: { id: number; name: string }; onClose: () => void }) {
  const me = useMe()
  const [form] = Form.useForm<{ amount: number; note?: string }>()
  const action = useAction(form)
  return (
    <Modal
      open
      title={t('Payment from {name}', { name: props.customer.name })}
      okText={t('Save')}
      confirmLoading={action.busy}
      onCancel={props.onClose}
      onOk={async () => {
        const fields = await action.fields()
        if (!fields) return
        const { amount, note = '' } = fields
        const payment = { user_id: props.customer.id, amount_cents: Math.round(amount * 100), note }
        if (await action.run(() => api.post('payments', payment), t('Saved'))) props.onClose()
      }}
    >
      <Form form={form} layout="vertical" style={{ marginTop: 16 }}>
        <Form.Item
          name="amount"
          label={t('Amount')}
          extra={t('A negative amount is a refund. This does not extend the customer.')}
          rules={[{ required: true, message: t('Enter a number') }]}
        >
          <InputNumber<number> autoFocus precision={2} suffix={me.currency} style={{ width: '100%' }} />
        </Form.Item>
        <Form.Item name="note" label={t('Note')}>
          <Input maxLength={200} />
        </Form.Item>
      </Form>
    </Modal>
  )
}

function RotateModal(props: { customer: CustomerDetail; onClose: () => void }) {
  const [what, setWhat] = useState<string[]>(['uuid', 'subscription'])
  const action = useAction()
  return (
    <Modal
      open
      title={t('New access data for {name}', { name: props.customer.name })}
      okText={t('Replace')}
      okButtonProps={{ disabled: what.length === 0, danger: true }}
      confirmLoading={action.busy}
      onCancel={props.onClose}
      onOk={async () => {
        const choice = { uuid: what.includes('uuid'), subscription: what.includes('subscription') }
        const done = await action.run(() => api.post(`customers/${props.customer.id}/rotate`, choice), t('Replaced'))
        if (done) props.onClose()
      }}
    >
      <p>{t('For when a link was passed on to others. What you replace stops working at once.')}</p>
      <Checkbox.Group
        value={what}
        onChange={setWhat}
        style={{ display: 'grid', gap: 10 }}
        options={[
          { value: 'uuid', label: t('Key (UUID): every device has to update its subscription') },
          { value: 'subscription', label: t('Subscription link: the customer needs the new link') },
        ]}
      />
    </Modal>
  )
}
