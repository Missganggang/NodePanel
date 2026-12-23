import { Checkbox, Form, Input, InputNumber, Modal, Select } from 'antd'
import { useEffect } from 'react'
import { useMe } from '../App'
import { type Customer, api } from '../api'
import { Amount, Hint, useAction, usePlans } from '../components/ui'
import { bytes, date, money } from '../format'
import { t } from '../i18n'

interface Fields {
  plan_id: number
  days: number
  reset_usage: boolean
  paid: boolean
  amount: number | null
  note?: string
}

/** Extends one customer or many at once. */
export function RenewModal(props: { customers: Customer[]; onClose: (done: boolean) => void }) {
  const { customers } = props
  const me = useMe()
  const plans = usePlans()
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const first = customers[0]
  const samePlan = customers.every((c) => c.plan_id === first?.plan_id) ? (first?.plan_id ?? 0) : 0
  const values = Form.useWatch([], form) as Fields | undefined
  const plan = plans.data?.find((p) => p.id === values?.plan_id)

  // Once the plans are known, start from the one these customers already have.
  useEffect(() => {
    const current = plans.data?.find((p) => p.id === samePlan)
    if (current) form.setFieldsValue({ plan_id: current.id, amount: current.price_cents / 100, paid: true })
  }, [plans.data, samePlan, form])

  const days = plan ? plan.duration_days : (values?.days ?? 0)
  const endless = plan?.duration_days === 0
  let outcome = ''
  if (customers.length === 1 && first) {
    const now = Date.now() / 1000
    if (endless || (!plan && first.expires_at === null && first.start_days === null)) {
      outcome = t('Has no end date afterwards.')
    } else if (first.expires_at === null && first.start_days !== null) {
      outcome = t('Has {n} {n|day|days} from first use afterwards.', { n: first.start_days + days })
    } else {
      outcome = t('Ends on {date} afterwards.', {
        date: date(Math.max(first.expires_at ?? now, now) + days * 86400),
      })
    }
  }

  async function save() {
    const fields = await action.fields()
    if (!fields) return
    const renewal = {
      plan_id: fields.plan_id || null,
      days: fields.plan_id ? 0 : (fields.days ?? 0),
      reset_usage: fields.reset_usage,
      amount_cents: fields.paid ? Math.round((fields.amount ?? 0) * 100) : null,
      note: fields.note ?? '',
    }
    const done = await action.run(
      () =>
        customers.length === 1 && first
          ? api.post(`customers/${first.id}/renew`, renewal)
          : api.post('customers/bulk', { ids: customers.map((c) => c.id), action: { type: 'renew', ...renewal } }),
      t('Renewed'),
    )
    if (done) props.onClose(true)
  }

  return (
    <Modal
      open
      title={
        customers.length === 1
          ? t('Renew {name}', { name: first?.name ?? '' })
          : t('Renew {n} customers', { n: customers.length })
      }
      okText={t('Renew')}
      confirmLoading={action.busy}
      onOk={save}
      onCancel={() => props.onClose(false)}
    >
      <Form
        form={form}
        layout="vertical"
        initialValues={{ plan_id: 0, days: 30, reset_usage: true, paid: false, amount: null }}
        style={{ marginTop: 16 }}
      >
        <Form.Item name="plan_id" label={t('Plan')}>
          <Select
            onChange={(id: number) => {
              const chosen = plans.data?.find((p) => p.id === id)
              if (chosen) form.setFieldsValue({ amount: chosen.price_cents / 100, paid: true })
            }}
            options={[
              { value: 0, label: t('Keep the present limits') },
              ...(plans.data ?? [])
                .filter((p) => p.enabled || p.id === samePlan)
                .map((p) => ({
                  value: p.id,
                  label: `${p.name} · ${p.quota_bytes ? bytes(p.quota_bytes, 0) : t('unlimited')} · ${
                    p.duration_days ? t('{n} {n|day|days}', { n: p.duration_days }) : t('no end')
                  } · ${money(p.price_cents)}`,
                })),
            ]}
          />
        </Form.Item>
        {!plan && (
          <Form.Item name="days" label={t('Add time')} rules={[{ required: true, message: t('Enter a number') }]}>
            <Amount unit={t('days')} max={36500} precision={0} />
          </Form.Item>
        )}
        <Form.Item name="reset_usage" valuePropName="checked" style={{ marginBottom: 6 }}>
          <Checkbox>{t('Set the used traffic back to zero')}</Checkbox>
        </Form.Item>
        <Form.Item name="paid" valuePropName="checked" style={{ marginBottom: 12 }}>
          <Checkbox>{t('Record a payment')}</Checkbox>
        </Form.Item>
        {values?.paid && (
          <div className="row" style={{ alignItems: 'flex-start' }}>
            <Form.Item name="amount" label={t('Amount')} rules={[{ required: true, message: t('Enter a number') }]}>
              <InputNumber<number> min={0} precision={2} suffix={me.currency} style={{ width: 150 }} />
            </Form.Item>
            <Form.Item name="note" label={t('Note')} className="grow">
              <Input placeholder={t('How it was paid, for example')} maxLength={200} />
            </Form.Item>
          </div>
        )}
        {customers.length > 1 && values?.paid && (
          <Hint>{t('The amount is recorded for each of the {n} customers.', { n: customers.length })}</Hint>
        )}
        <Hint>
          {outcome} {t('Time that is left is kept.')}
        </Hint>
      </Form>
    </Modal>
  )
}
