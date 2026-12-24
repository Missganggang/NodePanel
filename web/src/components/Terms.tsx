import { Alert, Checkbox, DatePicker, Form, Input, InputNumber, Segmented, Select } from 'antd'
import type { Dayjs } from 'dayjs'
import { useMe } from '../App'
import type { CountMode, Customer, CustomerDetail, Plan } from '../api'
import { GB, bytes, money } from '../format'
import { t } from '../i18n'
import {
  Amount,
  Limit,
  countModeName,
  countModeOptions,
  fromPicker,
  inboundOptions,
  resetOptions,
  toPicker,
  useInbounds,
  usePlans,
} from './ui'

/** What a customer gets, for how long, and what they paid. */
export interface Terms {
  plan_id: number
  quota: number
  count_mode: CountMode | ''
  lasts: 'days' | 'first_use' | 'date' | 'forever'
  days: number
  first_use: boolean
  until: Dayjs | null
  reset_period: Customer['reset_period']
  ip_limit: number
  access: Customer['access']
  inbound_ids: number[]
  paid: boolean
  amount: number | null
  payment_note: string
}

export const NEW_TERMS: Partial<Terms> = {
  plan_id: 0,
  quota: 0,
  count_mode: '',
  lasts: 'days',
  days: 30,
  first_use: false,
  reset_period: 'never',
  ip_limit: 0,
  access: 'all',
  inbound_ids: [],
  paid: false,
}

export const termsOf = (c: CustomerDetail): Partial<Terms> => ({
  ...NEW_TERMS,
  plan_id: c.plan_id ?? 0,
  quota: c.quota_bytes / GB,
  count_mode: c.count_mode ?? '',
  lasts: c.expires_at !== null ? 'date' : c.start_days !== null ? 'first_use' : 'forever',
  until: c.expires_at === null ? null : toPicker(c.expires_at),
  days: c.start_days ?? 30,
  reset_period: c.reset_period,
  ip_limit: c.ip_limit,
  access: c.access,
  inbound_ids: c.inbound_ids,
})

/** A new customer takes everything from the plan; an existing one shows what applies to them. */
const followsPlan = (terms: Partial<Terms>, isNew: boolean) => isNew && !!terms.plan_id

/** As the panel wants to have it. */
export function termsInput(terms: Terms, isNew: boolean) {
  const byPlan = followsPlan(terms, isNew)
  return {
    quota_bytes: Math.round((terms.quota ?? 0) * GB),
    count_mode: terms.count_mode || null,
    expires_at:
      terms.lasts === 'date' && terms.until
        ? fromPicker(terms.until)
        : terms.lasts === 'days'
          ? Math.floor(Date.now() / 1000) + terms.days * 86400
          : null,
    start_days: byPlan ? (terms.first_use ? 1 : null) : terms.lasts === 'first_use' ? terms.days : null,
    reset_period: terms.reset_period,
    ip_limit: terms.ip_limit ?? 0,
    plan_id: terms.plan_id || null,
    access: byPlan ? 'plan' : terms.access,
    inbound_ids: terms.inbound_ids ?? [],
  }
}

export const paymentInput = (terms: Terms) => ({
  use_plan: followsPlan(terms, true),
  amount_cents: terms.paid ? Math.round((terms.amount ?? 0) * 100) : null,
  payment_note: terms.payment_note ?? '',
})

const describe = (plan: Plan) =>
  [
    plan.quota_bytes ? bytes(plan.quota_bytes, 0) : t('unlimited traffic'),
    plan.count_mode && countModeName(plan.count_mode),
    plan.duration_days ? t('{n} {n|day|days}', { n: plan.duration_days }) : t('no end'),
    plan.ip_limit ? t('{n} {n|device|devices}', { n: plan.ip_limit }) : t('any number of devices'),
  ]
    .filter(Boolean)
    .join(', ')

/** The fields of [`Terms`], for the form around it. */
export function TermsFields({ customer }: { customer?: CustomerDetail }) {
  const me = useMe()
  const plans = usePlans()
  const inbounds = useInbounds()
  const form = Form.useFormInstance<Terms>()
  const values = (Form.useWatch([], form) ?? NEW_TERMS) as Partial<Terms>
  const plan = plans.data?.find((p) => p.id === values.plan_id)
  const byPlan = followsPlan(values, !customer)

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
      <Form.Item name="count_mode" label={t('What counts')}>
        <Select options={countModeOptions(me.count_mode)} />
      </Form.Item>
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
    <>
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
              <Form.Item name="amount" label={t('Amount')} rules={[{ required: true, message: t('Enter a number') }]}>
                <InputNumber<number> min={0} precision={2} suffix={me.currency} style={{ width: 150 }} />
              </Form.Item>
              <Form.Item name="payment_note" label={t('Note')} className="grow">
                <Input placeholder={t('How it was paid, for example')} maxLength={200} />
              </Form.Item>
            </div>
          )}
        </>
      )}
    </>
  )
}
