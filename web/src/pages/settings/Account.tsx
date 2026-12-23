import { DeleteOutlined } from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, Form, Input, Modal, Select, Tag } from 'antd'
import { useState } from 'react'
import { useMe } from '../../App'
import { api } from '../../api'
import { Ago, CopyField, Hint, Panel, useAction } from '../../components/ui'
import { dateTime } from '../../format'
import { t } from '../../i18n'

const CurrentPassword = () => (
  <Form.Item
    name="current_password"
    label={t('Your current password')}
    rules={[{ required: true, message: t('Enter the password') }]}
  >
    <Input.Password autoComplete="current-password" />
  </Form.Item>
)

export function Account() {
  return (
    <div className="stack">
      <Login />
      <TwoFactor />
      <Sessions />
      <Tokens />
    </div>
  )
}

function Login() {
  const me = useMe()
  const [form] = Form.useForm<{ username: string; new_password?: string; repeat?: string; current_password: string }>()
  const action = useAction(form)
  return (
    <Panel title={t('User name and password')}>
      <Form
        form={form}
        layout="vertical"
        style={{ maxWidth: 420 }}
        initialValues={{ username: me.name }}
        onFinish={async ({ username, new_password = '', current_password }) => {
          const done = await action.run(
            () => api.put('me', { username, new_password, current_password }),
            t('Saved. Other devices were signed out if the password changed.'),
          )
          if (done) form.resetFields(['new_password', 'repeat', 'current_password'])
        }}
      >
        <Form.Item name="username" label={t('User name')} rules={[{ required: true, message: t('Enter a name') }]}>
          <Input autoComplete="username" maxLength={64} />
        </Form.Item>
        <Form.Item name="new_password" label={t('New password')} extra={t('Empty keeps the present one.')}>
          <Input.Password autoComplete="new-password" />
        </Form.Item>
        <Form.Item
          name="repeat"
          label={t('New password again')}
          dependencies={['new_password']}
          rules={[
            {
              validator: async (_, value: string | undefined) => {
                if ((value ?? '') !== (form.getFieldValue('new_password') ?? '')) {
                  throw new Error(t('The two passwords differ'))
                }
              },
            },
          ]}
        >
          <Input.Password autoComplete="new-password" />
        </Form.Item>
        <CurrentPassword />
        <Button type="primary" htmlType="submit" loading={action.busy}>
          {t('Save')}
        </Button>
      </Form>
    </Panel>
  )
}

function TwoFactor() {
  const me = useMe()
  const [form] = Form.useForm<{ code: string; current_password: string }>()
  const action = useAction(form)
  const [setup, setSetup] = useState<{ secret: string; qr: string }>()
  const [disabling, setDisabling] = useState(false)
  const close = () => {
    setSetup(undefined)
    setDisabling(false)
    form.resetFields()
  }
  return (
    <Panel
      title={t('Two-factor sign-in')}
      extra={me.two_factor ? <Tag color="success">{t('On')}</Tag> : <Tag>{t('Off')}</Tag>}
    >
      <Hint>{t('Signing in then also takes a code from an app on your phone. A stolen password alone is useless.')}</Hint>
      {me.two_factor ? (
        <Button onClick={() => setDisabling(true)}>{t('Turn off …')}</Button>
      ) : (
        <Button
          type="primary"
          loading={action.busy}
          onClick={() => action.run(async () => setSetup(await api.post('me/totp')))}
        >
          {t('Turn on …')}
        </Button>
      )}
      <Modal
        open={setup !== undefined || disabling}
        title={t('Two-factor sign-in')}
        okText={disabling ? t('Turn off') : t('Turn on')}
        confirmLoading={action.busy}
        onCancel={close}
        destroyOnHidden
        onOk={async () => {
          const fields = await action.fields()
          if (!fields) return
          const done = await action.run(
            () =>
              disabling
                ? api.delete('me/totp', { current_password: fields.current_password })
                : api.put('me/totp', { ...fields, secret: setup?.secret }),
            disabling ? t('Turned off') : t('Turned on'),
          )
          if (done) close()
        }}
      >
        <Form form={form} layout="vertical" autoComplete="off">
          {setup && (
            <>
              <p>{t('Scan this with an authenticator app, then enter the code it shows.')}</p>
              <div style={{ textAlign: 'center', marginBottom: 14 }}>
                <img
                  className="qr"
                  width={190}
                  height={190}
                  alt={t('QR code')}
                  src={`data:image/svg+xml;utf8,${encodeURIComponent(setup.qr)}`}
                />
              </div>
              <Form.Item label={t('Or type this key')}>
                <CopyField text={setup.secret} />
              </Form.Item>
              <Form.Item name="code" label={t('Code')} rules={[{ required: true, message: t('Enter the code') }]}>
                <Input inputMode="numeric" autoComplete="one-time-code" maxLength={7} />
              </Form.Item>
            </>
          )}
          <CurrentPassword />
        </Form>
      </Modal>
    </Panel>
  )
}

interface Session {
  current: boolean
  created_at: number
  seen_at: number
  ip: string
  user_agent: string
}

/** Enough to recognise one's own devices. */
function device(agent: string): string {
  const system = /Windows|Android|iPhone|iPad|Mac OS X|CrOS|Linux/.exec(agent)?.[0].replace('Mac OS X', 'macOS')
  const browser = [
    ['Edg', 'Edge'],
    ['OPR', 'Opera'],
    ['Firefox', 'Firefox'],
    ['Chrome', 'Chrome'],
    ['Safari', 'Safari'],
  ].find(([mark = '']) => agent.includes(mark))?.[1]
  return [browser, system].filter(Boolean).join(', ') || agent.slice(0, 40) || '?'
}

function Sessions() {
  const action = useAction()
  const sessions = useQuery({ queryKey: ['sessions'], queryFn: () => api.get<Session[]>('sessions') })
  return (
    <Panel
      title={t('Signed-in devices')}
      extra={
        <Button
          size="small"
          disabled={(sessions.data?.length ?? 0) < 2}
          loading={action.busy}
          onClick={() => action.run(() => api.delete('sessions'), t('The others were signed out'))}
        >
          {t('Sign out all others')}
        </Button>
      }
    >
      <div className="lines">
        {sessions.data?.map((s) => (
          <div key={`${s.created_at}${s.seen_at}${s.ip}`}>
            <span className="grow cut">
              {device(s.user_agent)} <span className="soft numbers">· {s.ip}</span>
            </span>
            {s.current ? <Tag color="success">{t('This one')}</Tag> : <Ago time={s.seen_at} />}
          </div>
        ))}
      </div>
    </Panel>
  )
}

interface Token {
  id: number
  name: string
  read_only: boolean
  created_at: number
  used_at: number | null
}

function Tokens() {
  const { modal } = App.useApp()
  const [form] = Form.useForm<{ name: string; read_only: boolean; current_password: string }>()
  const action = useAction(form)
  const tokens = useQuery({ queryKey: ['tokens'], queryFn: () => api.get<Token[]>('tokens') })
  const [creating, setCreating] = useState(false)
  const [created, setCreated] = useState<string>()
  const close = () => {
    setCreating(false)
    setCreated(undefined)
    form.resetFields()
  }
  return (
    <Panel
      title={t('API tokens')}
      extra={
        <Button size="small" onClick={() => setCreating(true)}>
          {t('New token')}
        </Button>
      }
    >
      <Hint>
        {t('For your own scripts, a shop or a bot: they can do everything this interface can, with the same addresses.')}
      </Hint>
      {tokens.data?.length === 0 && <div className="soft">{t('None yet')}</div>}
      <div className="lines">
        {tokens.data?.map((token) => (
          <div key={token.id}>
            <span className="grow cut">
              <b>{token.name}</b>{' '}
              <span className="soft small">{t('created {date}', { date: dateTime(token.created_at) })}</span>
            </span>
            {token.read_only && <Tag>{t('Read only')}</Tag>}
            <span className="soft small nowrap">
              {t('Last used:')} <Ago time={token.used_at} />
            </span>
            <Button
              type="text"
              icon={<DeleteOutlined />}
              aria-label={t('Delete')}
              onClick={() =>
                modal.confirm({
                  title: t('Delete the token {name}?', { name: token.name }),
                  content: t('Whatever uses it stops working at once.'),
                  okText: t('Delete'),
                  okButtonProps: { danger: true },
                  onOk: () => action.run(() => api.delete(`tokens/${token.id}`), t('Deleted')),
                })
              }
            />
          </div>
        ))}
      </div>
      <Modal
        open={creating}
        title={t('New token')}
        okText={created ? t('Close') : t('Create')}
        cancelButtonProps={{ style: created ? { display: 'none' } : undefined }}
        confirmLoading={action.busy}
        onCancel={close}
        destroyOnHidden
        onOk={async () => {
          if (created) return close()
          const fields = await action.fields()
          if (!fields) return
          await action.run(async () => setCreated((await api.post<{ token: string }>('tokens', fields)).token))
        }}
      >
        {created ? (
          <>
            <Alert
              type="success"
              showIcon
              style={{ marginBottom: 14 }}
              title={t('Copy it now. It is not shown again.')}
            />
            <CopyField text={created} />
            <p className="soft small">{t('Send it with every request:')}</p>
            <div className="code">{`curl -H 'Authorization: Bearer ${created}' ${location.origin}${location.pathname}api/customers`}</div>
          </>
        ) : (
          <Form form={form} layout="vertical" initialValues={{ read_only: false }} autoComplete="off">
            <Form.Item
              name="name"
              label={t('Name')}
              rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
            >
              <Input maxLength={64} />
            </Form.Item>
            <Form.Item name="read_only" label={t('May')}>
              <Select
                options={[
                  { value: false, label: t('read and change everything') },
                  { value: true, label: t('only read') },
                ]}
              />
            </Form.Item>
            <CurrentPassword />
          </Form>
        )}
      </Modal>
    </Panel>
  )
}
