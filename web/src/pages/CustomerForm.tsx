import { Collapse, Form, Input, InputNumber } from 'antd'
import { type CustomerDetail, type Line, api } from '../api'
import { NEW_TERMS, type Terms, TermsFields, paymentInput, termsInput, termsOf } from '../components/Terms'
import { LinesInput } from '../components/exits'
import { GroupInput, Hint, Sheet, useAction } from '../components/ui'
import { t } from '../i18n'

interface Fields extends Terms {
  name: string
  count: number
  lines: Line[]
  group_name: string
  contact: string
  note: string
  telegram_id: number | null
  uuid: string
  sub_token: string
}

const EMPTY: Partial<Fields> = { ...NEW_TERMS, count: 1, lines: [{ slot: null, exit_id: null }] }

const fromCustomer = (c: CustomerDetail): Partial<Fields> => ({
  ...EMPTY,
  ...termsOf(c),
  name: c.name,
  lines: c.lines.length > 0 ? c.lines : [{ slot: 1, exit_id: null }],
  group_name: c.group_name,
  contact: c.contact,
  note: c.note,
  telegram_id: c.telegram_id,
  uuid: c.uuid,
  sub_token: c.sub_token,
})

/** Exists only while it is open: a form that is opened again would still have its old values. */
export function CustomerForm(props: {
  /** Without one, a new customer is created. */
  customer?: CustomerDetail
  groups: string[]
  onClose: () => void
  onCreated?: (ids: number[]) => void
}) {
  const { customer } = props
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const several = (Form.useWatch('count', form) ?? 1) > 1

  async function save() {
    const f = await action.fields()
    if (!f) return
    const all = form.getFieldsValue(true) as Fields
    const input = {
      ...termsInput(all, !customer),
      name: f.name,
      uuid: all.uuid?.trim() || null,
      sub_token: all.sub_token?.trim() || null,
      lines: all.lines,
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
            ...paymentInput(all),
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

  return (
    <Sheet
      title={customer ? t('Edit {name}', { name: customer.name }) : t('New customer')}
      open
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
              <InputNumber min={1} max={2000} precision={0} style={{ width: 90 }} />
            </Form.Item>
          )}
        </div>
        <TermsFields customer={customer} />
        <Form.Item
          name="lines"
          label={t('Exit IPs')}
          tooltip={t(
            'The IP address that websites see. Each one has links of its own, and the customer chooses in the app. Links that stay in this list never change, even if you put another exit IP behind them.',
          )}
          extra={several && t('All of them share these exit IPs. For one each, use the page “Exit IPs”.')}
        >
          <LinesInput />
        </Form.Item>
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
                    <Input className="numbers" disabled={several} />
                  </Form.Item>
                  <Form.Item
                    name="sub_token"
                    label={t('Subscription id')}
                    extra={!customer && t('Leave empty for a new one.')}
                  >
                    <Input disabled={several} />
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
