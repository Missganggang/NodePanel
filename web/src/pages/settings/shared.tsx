import { useQuery } from '@tanstack/react-query'
import { App, Button, Form, type FormInstance } from 'antd'
import { type ReactNode, useRef } from 'react'
import { type CountMode, api } from '../../api'
import { CopyField, Panel, useAction } from '../../components/ui'
import { t } from '../../i18n'

export interface PanelSettings {
  public_host: string
  port: number
  public_port: number
  admin_path: string
  sub_path: string
  sub_port: number
  tls: 'self_signed' | 'lets_encrypt' | 'files' | 'off'
  cert_file: string
  key_file: string
  brand: string
  language: 'en' | 'zh'
  support_url: string
  sub_update_hours: number
  sub_direct: string[]
  sub_show_usage: boolean
  currency: string
  utc_offset_minutes: number
  count_mode: CountMode
  xray_version: string
  update_agents: boolean
  telegram_token: string | null
  telegram_token_set: boolean
  telegram_bot: string | null
  telegram_error: string | null
  telegram_admins: number[]
  telegram_api: string
  telegram_daily_report: boolean
  telegram_backup: boolean
  remind_days: number
  backups_to_keep: number
  certificate: {
    pin: string
    names: string[]
    issuer: string
    starts_at: number
    expires_at: number
    trusted: boolean
  } | null
  admin_url: string
}

export const useSettings = () =>
  useQuery({
    queryKey: ['settings'],
    queryFn: () => api.get<PanelSettings>('settings'),
    // A refresh would throw away what is being typed.
    refetchOnWindowFocus: false,
  })

/** Leads to the panel's address after a restart. */
export function useMove() {
  const { modal } = App.useApp()
  return (before: string, after: string) => {
    // Whoever came in another way, such as through a tunnel, is not sent to an address that may
    // not work for them.
    const follow = location.origin + location.pathname === before
    if (follow) setTimeout(() => location.assign(after + location.hash), 5000)
    modal.info({
      title: t('The panel is restarting'),
      width: 520,
      okText: t('Open the panel'),
      onOk: () => location.assign(after + location.hash),
      content: (
        <>
          <p>
            {follow
              ? t('You are taken to its address in a few seconds. Please keep the address:')
              : t('Afterwards you find it here. Please keep the address:')}
          </p>
          <CopyField text={after} />
        </>
      ),
    })
  }
}

export function useSave(form?: FormInstance) {
  const action = useAction(form)
  const move = useMove()
  async function save(before: PanelSettings, changes: Partial<PanelSettings>): Promise<boolean> {
    let moved: string | undefined
    const done = await action.run(async () => {
      const reply = await api.put<{ restart: boolean; admin_url: string }>('settings', changes)
      if (reply.restart) moved = reply.admin_url
    }, t('Saved'))
    if (moved) move(before.admin_url, moved)
    return done
  }
  return { busy: action.busy, save }
}

/** One group of settings with its own save button. */
export function Group<T extends object>(props: {
  title: string
  settings: PanelSettings
  /** Turns the fields into settings, where they differ. */
  convert?: (fields: T) => Partial<PanelSettings>
  initial: T
  extra?: ReactNode
  children: ReactNode
}) {
  const [form] = Form.useForm()
  const { busy, save } = useSave(form)
  return (
    <Panel title={props.title} extra={props.extra}>
      <Form
        form={form}
        layout="vertical"
        style={{ maxWidth: 560 }}
        initialValues={props.initial}
        onFinish={async () => {
          const fields = form.getFieldsValue(true) as T
          await save(props.settings, props.convert ? props.convert(fields) : (fields as Partial<PanelSettings>))
        }}
      >
        {props.children}
        <Button type="primary" htmlType="submit" loading={busy}>
          {t('Save')}
        </Button>
      </Form>
    </Panel>
  )
}

export function FileButton(props: {
  accept: string
  children: ReactNode
  loading?: boolean
  onFile: (file: File) => void
}) {
  const input = useRef<HTMLInputElement>(null)
  return (
    <>
      <input
        ref={input}
        type="file"
        accept={props.accept}
        hidden
        onChange={(event) => {
          const file = event.target.files?.[0]
          // Choosing the same file again must work too.
          event.target.value = ''
          if (file) props.onFile(file)
        }}
      />
      <Button loading={props.loading} onClick={() => input.current?.click()}>
        {props.children}
      </Button>
    </>
  )
}
