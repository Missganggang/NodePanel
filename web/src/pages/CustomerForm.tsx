import { Alert, Checkbox, Collapse, DatePicker, Form, Input, InputNumber, Segmented, Select } from 'antd'
import type { Dayjs } from 'dayjs'
import { useMe } from '../App'
import { type Customer, type CustomerDetail, type Plan, api } from '../api'
import {
  Amount,
  GroupInput,
  Hint,
  Limit,
  Sheet,
  fromPicker,
  inboundOptions,
  resetOptions,
  toPicker,
  useAction,
  useInbounds,
  usePlans,
} from '../components/ui'
import { GB, bytes, money } from '../format'
import { t } from '../i18n'

interface Fields {
  name: string
  count: number
  plan_id: number
  quota: number
  lasts: 'days' | 'first_use' | 'date' | 'forever'
  days: number
  first_use: boolean
  until: Dayjs | null
  reset_period: Customer['reset_period']
  ip_limit: number
  access: Customer['access']
  inbound_ids: number[]
  group_name: string
  contact: string
  note: string
  telegram_id: number | null
  uuid: string
  sub_token: string
  paid: boolean
  amount: number | null
  payment_note: string
}

const EMPTY: Partial<Fields> = {
  count: 1,
  plan_id: 0,
  quota: 0,
  lasts: 'days',
  days: 30,
  first_use: false,
  reset_period: 'never',
  ip_limit: 0,
  access: 'all',
  inbound_ids: [],
  paid: false,
}

function fromCustomer(c: CustomerDetail): Partial<Fields> {
  return {
    ...EMPTY,
    name: c.name,
    plan_id: c.plan_id ?? 0,
    quota: c.quota_bytes / GB,
    lasts: c.expires_at !== null ? 'date' : c.start_days !== null ? 'first_use' : 'forever',
    until: c.expires_at === null ? null : toPicker(c.expires_at),
    days: c.start_days ?? 30,
    reset_period: c.reset_period,
    ip_limit: c.ip_limit,
    access: c.access,
    inbound_ids: c.inbound_ids,
    group_name: c.group_name,
    contact: c.contact,
    note: c.note,
    telegram_id: c.telegram_id,
    uuid: c.uuid,
    sub_token: c.sub_token,
  }
}

const describe = (plan: Plan) =>
  [
    plan.quota_bytes ? bytes(plan.quota_bytes, 0) : t('unlimited traffic'),
    plan.duration_days ? t('{n} {n|day|days}', { n: plan.duration_days }) : t('no end'),
    plan.ip_limit ? t('{n} {n|device|devices}', { n: plan.ip_limit }) : t('any number of devices'),
  ].join(', ')

export function CustomerForm(props: {
  /** Without one, a new customer is created. */
  customer?: CustomerDetail
  groups: string[]
  open: boolean
  onClose: () => void
  onCreated?: (ids: number[]) => void
}) {
  const { customer } = props
  const me = useMe()
  const plans = usePlans()
  const inbounds = useInbounds()
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const values = (Form.useWatch([], form) ?? EMPTY) as Partial<Fields>
  const plan = plans.data?.find((p) => p.id === values.plan_id)
  // A new customer takes everything from the plan; an existing one shows what applies to them.
  const byPlan = !customer && !!plan

  async function save() {
    const f = await action.fields()
    if (!f) return
    const all = form.getFieldsValue(true) as Fields
    const input = {
      name: f.name,
      uuid: all.uuid?.trim() || null,
      sub_token: all.sub_token?.trim() || null,
      quota_bytes: Math.round((all.quota ?? 0) * GB),
      expires_at:
        all.lasts === 'date' && all.until
          ? fromPicker(all.until)
          : all.lasts === 'days'
            ? Math.floor(Date.now() / 1000) + all.days * 86400
            : null,
      start_days: byPlan ? (all.first_use ? 1 : null) : all.lasts === 'first_use' ? all.days : null,
      reset_period: all.reset_period,
      ip_limit: all.ip_limit ?? 0,
      plan_id: all.plan_id || null,
      access: byPlan ? 'plan' : all.access,
      inbound_ids: all.inbound_ids ?? [],
      group_name: all.group_name ?? '',
      contact: all.contact ?? '',
      note: all.note ?? '',
      telegram_id: all.telegram_id ?? null,
    }
    let ids: number[] = []
    const done = await action.run(
      async () => {
        if (customer) {
          await api.put(`customers/${customer.id}`, input)
        } else {
          const reply = await api.post<{ ids: number[] }>('customers', {
            customer: input,
            count: all.count,
            use_plan: byPlan,
            amount_cents: all.paid ? Math.round((all.amount ?? 0) * 100) : null,
            payment_note: all.payment_note ?? '',
          })
          ids = reply.ids
        }
      },
      customer ? t('Saved') : t('Created'),
    )
    if (done) {
      props.onClose()
      props.onCreated?.(ids)
    }
  }

  const limits = (
    <>
      <div className="row" style={{ alignItems: 'flex-start' }}>
        <Form.Item name="quota" label={t('Traffic')} className="grow">
          <Limit unit="GB" precision={2} />
        </Form.Item>
        <Form.Item name="reset_period" label={t('Traffic resets')} className="grow">
          <Select options={resetOptions()} />
        </Form.Item>
      </div>
      <Form.Item name="lasts" label={t('Ends')} style={{ marginBottom: 10 }}>
        <Segmented
          options={[
            ...(customer ? [] : [{ value: 'days', label: t('In days') }]),
            { value: 'first_use', label: t('From first use') },
            { value: 'date', label: t('On a date') },
            { value: 'forever', label: t('Never') },
          ]}
        />
      </Form.Item>
      {(values.lasts === 'days' || values.lasts === 'first_use') && (
        <Form.Item
          name="days"
          rules={[{ required: true, message: t('Enter a number') }]}
          extra={values.lasts === 'first_use' && t('The time starts when the customer connects for the first time.')}
        >
          <Amount unit={t('days')} min={1} max={36500} precision={0} />
        </Form.Item>
      )}
      {values.lasts === 'date' && (
        <Form.Item name="until" rules={[{ required: true, message: t('Choose a date') }]}>
          <DatePicker showTime={{ format: 'HH:mm' }} format="YYYY-MM-DD HH:mm" style={{ width: '100%' }} />
        </Form.Item>
      )}
      <Form.Item
        name="ip_limit"
        label={t('Devices at the same time')}
        extra={t('Counted by IP address: devices behind one router count as one.')}
      >
        <Limit unit={t('devices')} precision={0} />
      </Form.Item>
      <Form.Item name="access" label={t('Servers')} style={{ marginBottom: values.access === 'custom' ? 10 : undefined }}>
        <Select
          options={[
            { value: 'all', label: t('All servers, new ones too') },
            ...(plan ? [{ value: 'plan', label: t('Those of the plan {name}', { name: plan.name }) }] : []),
            { value: 'custom', label: t('Only chosen ones') },
          ]}
        />
      </Form.Item>
      {values.access === 'custom' && (
        <Form.Item name="inbound_ids" rules={[{ required: true, message: t('Choose at least one') }]}>
          <Select mode="multiple" options={inboundOptions(inbounds.data)} optionFilterProp="label" />
        </Form.Item>
      )}
    </>
  )

  return (
    <Sheet
      title={customer ? t('Edit {name}', { name: customer.name }) : t('New customer')}
      open={props.open}
      onClose={props.onClose}
      onSave={save}
      busy={action.busy}
      save={customer ? undefined : t('Create')}
    >
      <Form form={form} layout="vertical" initialValues={customer ? fromCustomer(customer) : EMPTY}>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="name"
            label={t('Name')}
            className="grow"
            rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
          >
            <Input maxLength={64} autoFocus={!customer} />
          </Form.Item>
          {!customer && (
            <Form.Item name="count" label={t('How many')} tooltip={t('More than one creates name-1, name-2 and so on.')}>
              <InputNumber min={1} max={500} precision={0} style={{ width: 90 }} />
            </Form.Item>
          )}
        </div>
        <Form.Item name="plan_id" label={t('Plan')} extra={byPlan && plan ? describe(plan) : undefined}>
          <Select
            onChange={(id: number) => {
              const chosen = plans.data?.find((p) => p.id === id)
              if (!customer) {
                form.setFieldsValue({ amount: (chosen?.price_cents ?? 0) / 100, paid: !!chosen?.price_cents })
              }
              if (!chosen && values.access === 'plan') form.setFieldValue('access', 'all')
            }}
            options={[
              { value: 0, label: customer ? t('None') : t('None, set own limits') },
              ...(plans.data ?? [])
                .filter((p) => p.enabled || p.id === customer?.plan_id)
                .map((p) => ({ value: p.id, label: `${p.name} · ${money(p.price_cents)}` })),
            ]}
          />
        </Form.Item>
        {customer && values.plan_id !== (customer.plan_id ?? 0) && (
          <Alert
            type="info"
            showIcon
            style={{ marginBottom: 20 }}
            title={t('This only changes the name of the plan. To apply its limits and time, use Renew.')}
          />
        )}
        {byPlan ? (
          <Form.Item name="first_use" valuePropName="checked">
            <Checkbox>{t('Start the time at first use')}</Checkbox>
          </Form.Item>
        ) : (
          limits
        )}
        {!customer && (
          <>
            <Form.Item name="paid" valuePropName="checked" style={{ marginBottom: 12 }}>
              <Checkbox>{t('Record a payment')}</Checkbox>
            </Form.Item>
            {values.paid && (
              <div className="row" style={{ alignItems: 'flex-start' }}>
                <Form.Item
                  name="amount"
                  label={t('Amount')}
                  rules={[{ required: true, message: t('Enter a number') }]}
                >
                  <InputNumber<number> min={0} precision={2} suffix={me.currency} style={{ width: 150 }} />
                </Form.Item>
                <Form.Item name="payment_note" label={t('Note')} className="grow">
                  <Input placeholder={t('How it was paid, for example')} maxLength={200} />
                </Form.Item>
              </div>
            )}
          </>
        )}
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item name="group_name" label={t('Group')} className="grow">
            <GroupInput groups={props.groups} />
          </Form.Item>
          <Form.Item name="contact" label={t('Contact')} className="grow">
            <Input placeholder={t('E-mail, WeChat, phone …')} maxLength={200} />
          </Form.Item>
        </div>
        <Form.Item name="note" label={t('Note')}>
          <Input.TextArea autoSize={{ minRows: 2, maxRows: 6 }} maxLength={1000} />
        </Form.Item>
        <Collapse
          ghost
          items={[
            {
              key: 'more',
              forceRender: true,
              label: t('More'),
              children: (
                <>
                  <Form.Item name="uuid" label="UUID" extra={!customer && t('Leave empty for a new one.')}>
                    <Input className="numbers" disabled={(values.count ?? 1) > 1} />
                  </Form.Item>
                  <Form.Item
                    name="sub_token"
                    label={t('Subscription id')}
                    extra={!customer && t('Leave empty for a new one.')}
                  >
                    <Input disabled={(values.count ?? 1) > 1} />
                  </Form.Item>
                  <Form.Item name="telegram_id" label={t('Telegram id')}>
                    <InputNumber controls={false} precision={0} style={{ width: '100%' }} />
                  </Form.Item>
                  <Hint>
                    {t('Filled in by itself when the customer opens the Telegram link shown on their page.')}
                  </Hint>
                </>
              ),
            },
          ]}
        />
      </Form>
    </Sheet>
  )
}
