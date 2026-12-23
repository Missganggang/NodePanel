import { Alert, Button, Form, Input } from 'antd'
import { useState } from 'react'
import { LookAndLanguage, Logo } from '../App'
import { api } from '../api'
import { type Language, t } from '../i18n'

interface Fields {
  username: string
  password: string
  code?: string
}

export function Login(props: {
  brand: string
  onDone: () => Promise<void>
  onLanguage: (language: Language) => void
}) {
  const [needsCode, setNeedsCode] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')

  async function submit(fields: Fields) {
    setBusy(true)
    setError('')
    try {
      const reply = await api.post<{ ok: boolean }>('login', { ...fields, code: fields.code?.trim() || undefined })
      if (reply.ok) await props.onDone()
      else setNeedsCode(true)
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  return (
    <div className="welcome">
      <div className="panel">
        <div className="brand" style={{ justifyContent: 'center', marginBottom: 24, fontSize: 19 }}>
          <Logo />
          <span>{props.brand}</span>
        </div>
        <Form<Fields> layout="vertical" requiredMark={false} onFinish={submit}>
          <Form.Item name="username" label={t('User name')} rules={[{ required: true, message: '' }]}>
            <Input autoFocus autoComplete="username" size="large" />
          </Form.Item>
          <Form.Item name="password" label={t('Password')} rules={[{ required: true, message: '' }]}>
            <Input.Password autoComplete="current-password" size="large" />
          </Form.Item>
          {needsCode && (
            <Form.Item
              name="code"
              label={t('Code from your authenticator app')}
              rules={[{ required: true, message: '' }]}
            >
              <Input autoFocus inputMode="numeric" autoComplete="one-time-code" maxLength={7} size="large" />
            </Form.Item>
          )}
          {error && <Alert type="error" showIcon title={error} style={{ marginBottom: 20 }} />}
          <Button type="primary" htmlType="submit" size="large" block loading={busy}>
            {t('Sign in')}
          </Button>
        </Form>
        <div className="row" style={{ justifyContent: 'center', marginTop: 14 }}>
          <LookAndLanguage onLanguage={props.onLanguage} />
        </div>
      </div>
    </div>
  )
}
