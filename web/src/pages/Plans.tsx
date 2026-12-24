import { DeleteOutlined, EditOutlined, PlusOutlined } from '@ant-design/icons'
import { Alert, App, Button, Empty, Form, Input, InputNumber, Radio, Select, Switch, Tag } from 'antd'
import { useState } from 'react'
import { useNavigate } from 'react-router'
import { useMe } from '../App'
import { type CountMode, type Plan, api } from '../api'
import {
  Hint,
  Limit,
  Page,
  Sheet,
  Waiting,
  countModeName,
  countModeOptions,
  inboundOptions,
  resetOptions,
  useAction,
  useInbounds,
  usePlans,
} from '../components/ui'
import { GB, bytes, money } from '../format'
import { t } from '../i18n'

export function Plans() {
  const plans = usePlans()
  const inbounds = useInbounds()
  const navigate = useNavigate()
  const { modal } = App.useApp()
  const action = useAction()
  const [editing, setEditing] = useState<Plan | 'new'>()
  return (
    <Page
      title={t('Plans')}
      actions={
        <Button type="primary" icon={<PlusOutlined />} onClick={() => setEditing('new')}>
          {t('New plan')}
        </Button>
      }
    >
      <Hint>
        {t('A plan holds price, traffic, time and servers, so that creating and renewing a customer takes one click.')}
      </Hint>
      {!plans.data && <Waiting error={plans.error} retry={plans.refetch} />}
      {plans.data?.length === 0 && (
        <div className="panel">
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('No plans yet')} />
        </div>
      )}
      <div
        style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(min(100%, 290px), 1fr))', gap: 16 }}
      >
        {plans.data?.map((p) => (
          <section key={p.id} className="panel" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <div className="row">
              <b className="grow cut" style={{ fontSize: 16 }}>
                {p.name}
              </b>
              {!p.enabled && <Tag>{t('Not offered')}</Tag>}
            </div>
            <div style={{ fontSize: 22, fontWeight: 600 }}>
              {money(p.price_cents)}
              <span className="soft" style={{ fontSize: 14, fontWeight: 400 }}>
                {' '}
                / {p.duration_days ? t('{n} {n|day|days}', { n: p.duration_days }) : t('no end')}
              </span>
            </div>
            <dl className="facts small">
              <dt>{t('Traffic')}</dt>
              <dd>
                {p.quota_bytes ? bytes(p.quota_bytes, 0) : t('unlimited')}
                {p.reset_period !== 'never' && (
                  <span className="soft">
                    {' '}
                    · {resetOptions().find((o) => o.value === p.reset_period)?.label.toLowerCase()}
                  </span>
                )}
                {p.count_mode && <div className="soft">{countModeName(p.count_mode)}</div>}
              </dd>
              <dt>{t('Devices')}</dt>
              <dd>{p.ip_limit || t('No limit')}</dd>
              <dt>{t('Servers')}</dt>
              <dd>
                {p.all_inbounds
                  ? t('All servers')
                  : inboundOptions(inbounds.data?.filter((i) => p.inbound_ids.includes(i.id)))
                      .map((o) => o.label)
                      .join(', ') || t('None')}
              </dd>
            </dl>
            {p.note && <div className="soft small">{p.note}</div>}
            <div className="row" style={{ marginTop: 'auto' }}>
              <Button size="small" type="link" style={{ padding: 0 }} onClick={() => navigate(`/customers?plan_id=${p.id}`)}>
                {t('{n} {n|customer|customers}', { n: p.customers })}
              </Button>
              <span className="grow" />
              <Button type="text" icon={<EditOutlined />} aria-label={t('Edit')} onClick={() => setEditing(p)} />
              <Button
                type="text"
                icon={<DeleteOutlined />}
                aria-label={t('Delete')}
                onClick={() =>
                  modal.confirm({
                    title: t('Delete the plan {name}?', { name: p.name }),
                    content: t('Its customers keep what they have: traffic, time and servers.'),
                    okText: t('Delete'),
                    okButtonProps: { danger: true },
                    onOk: () => action.run(() => api.delete(`plans/${p.id}`), t('Deleted')),
                  })
                }
              />
            </div>
          </section>
        ))}
      </div>
      {editing && <PlanForm plan={editing === 'new' ? undefined : editing} onClose={() => setEditing(undefined)} />}
    </Page>
  )
}

interface Fields {
  name: string
  price: number
  quota: number
  duration_days: number
  reset_period: Plan['reset_period']
  count_mode: CountMode | ''
  ip_limit: number
  all_inbounds: boolean
  inbound_ids: number[]
  enabled: boolean
  note: string
}

function PlanForm({ plan, onClose }: { plan?: Plan; onClose: () => void }) {
  const me = useMe()
  const inbounds = useInbounds()
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const all = Form.useWatch('all_inbounds', form) ?? plan?.all_inbounds ?? true

  async function save() {
    const f = await action.fields()
    if (!f) return
    const input = {
      name: f.name,
      price_cents: Math.round((f.price ?? 0) * 100),
      quota_bytes: Math.round((f.quota ?? 0) * GB),
      duration_days: f.duration_days ?? 0,
      reset_period: f.reset_period,
      count_mode: f.count_mode || null,
      ip_limit: f.ip_limit ?? 0,
      all_inbounds: f.all_inbounds,
      inbound_ids: f.inbound_ids ?? [],
      enabled: f.enabled,
      note: f.note ?? '',
    }
    const done = await action.run(
      () => (plan ? api.put(`plans/${plan.id}`, input) : api.post('plans', input)),
      t('Saved'),
    )
    if (done) onClose()
  }

  return (
    <Sheet
      open
      title={plan ? t('Edit {name}', { name: plan.name }) : t('New plan')}
      onClose={onClose}
      onSave={save}
      busy={action.busy}
    >
      <Form<Fields>
        form={form}
        layout="vertical"
        initialValues={
          plan
            ? {
                ...plan,
                price: plan.price_cents / 100,
                quota: plan.quota_bytes / GB,
                count_mode: plan.count_mode ?? '',
              }
            : {
                quota: 100,
                duration_days: 30,
                reset_period: 'never',
                count_mode: '',
                ip_limit: 0,
                all_inbounds: true,
                inbound_ids: [],
                enabled: true,
              }
        }
      >
        {plan && plan.customers > 0 && (
          <Alert
            type="info"
            showIcon
            style={{ marginBottom: 20 }}
            title={t('Servers change for all customers of this plan at once. Everything else applies from their next renewal.')}
          />
        )}
        <Form.Item
          name="name"
          label={t('Name')}
          rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
        >
          <Input maxLength={64} autoFocus={!plan} />
        </Form.Item>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="price"
            label={t('Price')}
            className="grow"
            rules={[{ required: true, message: t('Enter a number') }]}
          >
            <InputNumber<number> min={0} precision={2} suffix={me.currency} style={{ width: '100%' }} />
          </Form.Item>
          <Form.Item name="duration_days" label={t('Time')} className="grow">
            <Limit unit={t('days')} precision={0} max={36500} />
          </Form.Item>
        </div>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item name="quota" label={t('Traffic')} className="grow">
            <Limit unit="GB" precision={2} />
          </Form.Item>
          <Form.Item name="reset_period" label={t('Traffic resets')} className="grow">
            <Select options={resetOptions()} />
          </Form.Item>
        </div>
        <Form.Item name="count_mode" label={t('What counts')}>
          <Select options={countModeOptions(me.count_mode)} />
        </Form.Item>
        <Form.Item
          name="ip_limit"
          label={t('Devices at the same time')}
          extra={t('Counted by IP address: devices behind one router count as one.')}
        >
          <Limit unit={t('devices')} precision={0} />
        </Form.Item>
        <Form.Item name="all_inbounds" label={t('Servers')} style={{ marginBottom: 12 }}>
          <Radio.Group
            options={[
              { value: true, label: t('All servers, new ones too') },
              { value: false, label: t('Only chosen ones') },
            ]}
          />
        </Form.Item>
        {!all && (
          <Form.Item name="inbound_ids" rules={[{ required: true, message: t('Choose at least one') }]}>
            <Select mode="multiple" options={inboundOptions(inbounds.data)} optionFilterProp="label" />
          </Form.Item>
        )}
        <Form.Item name="note" label={t('Note')} extra={t('Only visible here.')}>
          <Input.TextArea autoSize={{ minRows: 2, maxRows: 6 }} />
        </Form.Item>
        <Form.Item
          name="enabled"
          label={t('Offered')}
          valuePropName="checked"
          extra={t('A plan that is not offered can still be renewed by those who have it.')}
        >
          <Switch />
        </Form.Item>
      </Form>
    </Sheet>
  )
}
