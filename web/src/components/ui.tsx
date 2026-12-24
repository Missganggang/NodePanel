import {
  CheckCircleOutlined,
  CheckOutlined,
  ClockCircleOutlined,
  CopyOutlined,
  ExclamationCircleOutlined,
  FieldTimeOutlined,
  MinusCircleOutlined,
  QrcodeOutlined,
  StopOutlined,
} from '@ant-design/icons'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Alert,
  App,
  AutoComplete,
  type AutoCompleteProps,
  Button,
  Drawer,
  type FormInstance,
  Input,
  InputNumber,
  type InputNumberProps,
  Pagination,
  Popover,
  QRCode,
  Result,
  Space,
  Spin,
  Tag,
  Tooltip,
} from 'antd'
import dayjs, { type Dayjs } from 'dayjs'
import { type CSSProperties, type ReactNode, useEffect, useRef, useState } from 'react'
import {
  ApiError,
  type CountMode,
  type Customer,
  type Exit,
  type Inbound,
  type Node,
  type Plan,
  type Protocol,
  type Status,
  api,
} from '../api'
import { ago, at, bytes, copy, date, dateTime, locale } from '../format'
import { t } from '../i18n'

export const useNodes = () =>
  useQuery({ queryKey: ['nodes'], queryFn: () => api.get<Node[]>('nodes'), refetchInterval: 5000 })
export const useInbounds = () => useQuery({ queryKey: ['inbounds'], queryFn: () => api.get<Inbound[]>('inbounds') })
export const usePlans = () => useQuery({ queryKey: ['plans'], queryFn: () => api.get<Plan[]>('plans') })
export const useExits = () =>
  useQuery({
    queryKey: ['exits'],
    queryFn: () => api.get<Exit[]>('exits'),
    // Whoever waits for a check wants to see its result right away.
    refetchInterval: (query) => (query.state.data?.some((e) => e.checking) ? 1500 : 15_000),
  })
export const useExitFigures = () =>
  useQuery({
    queryKey: ['exit-figures'],
    queryFn: () => api.get<{ total: number; free: number; trouble: number }>('exits/figures'),
    refetchInterval: 30_000,
  })

export function Page(props: { title: string; actions?: ReactNode; children: ReactNode }) {
  return (
    <main className="page">
      <div className="page-head">
        <h1>{props.title}</h1>
        {props.actions}
      </div>
      {props.children}
    </main>
  )
}

/** Rows below each other, a page at a time: thousands of them at once bring a browser to a standstill. */
export function Paged<Row>(props: {
  rows: Row[]
  size?: number
  className?: string
  style?: CSSProperties
  /** Draws a row; `place` counts through all pages. */
  children: (row: Row, place: number) => ReactNode
}) {
  const { rows, size = 50 } = props
  const [wanted, setWanted] = useState(1)
  // There can be fewer rows than a moment ago.
  const page = Math.min(wanted, Math.max(1, Math.ceil(rows.length / size)))
  const first = (page - 1) * size
  return (
    <>
      {/* With a key of its own, each page starts at its top. */}
      <div key={page} className={props.className} style={props.style}>
        {rows.slice(first, first + size).map((row, i) => props.children(row, first + i))}
      </div>
      <Pagination
        current={page}
        pageSize={size}
        total={rows.length}
        onChange={setWanted}
        showSizeChanger={false}
        hideOnSinglePage
        align="end"
        style={{ marginTop: 12 }}
      />
    </>
  )
}

export function Panel(props: { title?: ReactNode; extra?: ReactNode; children: ReactNode }) {
  return (
    <section className="panel">
      {props.title && (
        <div className="panel-head">
          <h2>{props.title}</h2>
          {props.extra}
        </div>
      )}
      {props.children}
    </section>
  )
}

/** What a page shows until its data is there, or when it does not come. */
export function Waiting(props: { error: Error | null; retry: () => void }) {
  if (!props.error) return <Spin style={{ display: 'block', margin: '80px auto' }} />
  return (
    <Result
      status="warning"
      title={props.error.message}
      extra={<Button onClick={props.retry}>{t('Try again')}</Button>}
    />
  )
}

const FIELDS: Record<string, string[]> = {
  name_invalid: ['name', 'username', 'brand'],
  name_taken: ['name', 'username'],
  uuid_invalid: ['uuid'],
  uuid_taken: ['uuid'],
  sub_token_invalid: ['sub_token'],
  sub_token_taken: ['sub_token'],
  address_invalid: ['address', 'public_host'],
  rate_invalid: ['traffic_rate'],
  port_taken: ['port'],
  port_invalid: ['port'],
  dest_invalid: ['dest'],
  key_invalid: ['private_key'],
  obfs_invalid: ['obfs'],
  exit_invalid: ['host'],
  exit_known: ['host'],
  password_short: ['new_password'],
  password_wrong: ['current_password'],
  code: ['code'],
  url_invalid: ['support_url'],
  ssh_host: ['host'],
}

/** Runs something that changes data: busy state, message, error at the right field, fresh data. */
export function useAction<Fields = unknown>(form?: FormInstance<Fields>) {
  const { message } = App.useApp()
  const client = useQueryClient()
  const [busy, setBusy] = useState(false)
  const running = useRef(false)

  /** Leads to a field with a problem. In a section that is closed nobody would see it. */
  function show(field: string, problem: string) {
    form?.scrollToField(field, { block: 'center' })
    if (!document.getElementById(field)?.offsetParent) message.error(problem, 6)
  }

  /** What the form holds, or nothing while something in it is missing or wrong. */
  async function fields(): Promise<Fields | undefined> {
    try {
      return await form?.validateFields()
    } catch (problem) {
      const [first] = (problem as { errorFields?: { name: (string | number)[]; errors: string[] }[] }).errorFields ?? []
      if (first) show(first.name.join('_'), first.errors[0] ?? '')
      return undefined
    }
  }

  async function run(work: () => Promise<unknown>, done?: string): Promise<boolean> {
    // A double click must not create or charge anything twice.
    if (running.current) return false
    running.current = true
    setBusy(true)
    try {
      await work()
      if (done) message.success(done)
      await client.invalidateQueries()
      return true
    } catch (error) {
      const text = error instanceof Error ? error.message : String(error)
      const names = error instanceof ApiError ? FIELDS[error.code] : undefined
      const field = names?.find((name) => form?.getFieldInstance(name))
      if (field) {
        // The names of the fields above are not known to the type of this form.
        ;(form as FormInstance | undefined)?.setFields([{ name: field, errors: [text] }])
        show(field, text)
      } else {
        message.error(text, 6)
      }
      return false
    } finally {
      running.current = false
      setBusy(false)
    }
  }
  return { busy, run, fields }
}

/** What someone typed, once they pause. */
export function useSettled(text: string): string {
  const [settled, setSettled] = useState(text)
  useEffect(() => {
    const timer = setTimeout(() => setSettled(text), 350)
    return () => clearTimeout(timer)
  }, [text])
  return settled
}

/** Drawer with a form and its two buttons. */
export function Sheet(props: {
  title: string
  open: boolean
  onClose: () => void
  onSave: () => void
  busy?: boolean
  save?: string
  size?: number
  children: ReactNode
}) {
  return (
    <Drawer
      title={props.title}
      open={props.open}
      onClose={props.onClose}
      size={props.size ?? 520}
      destroyOnHidden
      styles={{ wrapper: { maxWidth: '100vw' } }}
      footer={
        <Space style={{ justifyContent: 'flex-end', width: '100%' }}>
          <Button onClick={props.onClose}>{t('Cancel')}</Button>
          <Button type="primary" loading={props.busy} onClick={props.onSave}>
            {props.save ?? t('Save')}
          </Button>
        </Space>
      }
    >
      {props.children}
    </Drawer>
  )
}

export function CopyButton(props: {
  text: string
  /** Shown on the button. */
  label?: string
  /** Shown when pointing at a button without label. */
  hint?: string
  type?: 'primary' | 'text' | 'default'
}) {
  const [done, setDone] = useState(false)
  const name = props.label ?? props.hint ?? t('Copy')
  const button = (
    <Button
      type={props.type ?? (props.label ? 'default' : 'text')}
      icon={done ? <CheckOutlined /> : <CopyOutlined />}
      aria-label={name}
      onClick={async (event) => {
        event.stopPropagation()
        await copy(props.text)
        setDone(true)
        setTimeout(() => setDone(false), 1500)
      }}
    >
      {props.label && (done ? t('Copied') : props.label)}
    </Button>
  )
  return props.label ? button : <Tooltip title={done ? t('Copied') : name}>{button}</Tooltip>
}

/** Black on white in both themes: many scanners cannot read it the other way round. */
export function Qr(props: { text: string; size?: number }) {
  return (
    <span className="qr">
      <QRCode
        value={props.text}
        size={props.size ?? 180}
        type="svg"
        bordered={false}
        errorLevel="M"
        color="#000000"
        bgColor="#ffffff"
        style={{ padding: 0 }}
      />
    </span>
  )
}

export function CopyField(props: { text: string; qr?: boolean }) {
  return (
    <Space.Compact block>
      <Input value={props.text} readOnly onFocus={(event) => event.target.select()} />
      {props.qr && (
        <Popover content={<Qr text={props.text} size={220} />} trigger="click" placement="bottomRight">
          <Button icon={<QrcodeOutlined />} aria-label={t('QR code')} />
        </Popover>
      )}
      <CopyButton text={props.text} type="default" />
    </Space.Compact>
  )
}

export function statusName(status: Status): string {
  return {
    active: t('Active'),
    waiting: t('Not started'),
    expired: t('Expired'),
    depleted: t('Out of traffic'),
    disabled: t('Disabled'),
  }[status]
}

export function CustomerStatus({ status }: { status: Status }) {
  const [color, icon] = {
    active: ['success', <CheckCircleOutlined key="i" />],
    waiting: ['processing', <FieldTimeOutlined key="i" />],
    expired: ['error', <ClockCircleOutlined key="i" />],
    depleted: ['warning', <ExclamationCircleOutlined key="i" />],
    disabled: ['default', <StopOutlined key="i" />],
  }[status] as [string, ReactNode]
  return (
    <Tag color={color} icon={icon}>
      {statusName(status)}
    </Tag>
  )
}

/** Why a server cannot open a port, in its own words unless they are well known. */
export function portError(error: string): string {
  const port = /^port (\d+) is already used by another program/.exec(error)?.[1]
  return port ? t('Port {port} is already used by another program on this server', { port }) : error
}

/** What is wrong with a connected server, in the server's own words. */
export function troubles(node: Node): string[] {
  const xray = node.state === 'online' && node.enabled ? node.status?.xray : undefined
  if (!xray) return []
  const { error, installing, inbound_errors } = xray
  return [
    installing?.error && t('Xray {version} could not be installed yet: {error}', { ...installing, error: installing.error }),
    error && (xray.state === 'running' ? `${error} – ${t('The previous settings stay in use.')}` : error),
    ...inbound_errors.map((e) => portError(e.error)),
  ].filter((text) => typeof text === 'string')
}

export function NodeState({ node }: { node: Node }) {
  if (!node.enabled) {
    return <Tag icon={<StopOutlined />}>{t('Disabled')}</Tag>
  }
  if (node.state === 'new') {
    return (
      <Tag color="processing" icon={<FieldTimeOutlined />}>
        {t('Not installed yet')}
      </Tag>
    )
  }
  if (node.state === 'offline') {
    return (
      <Tag color="error" icon={<MinusCircleOutlined />}>
        {t('Offline')}
      </Tag>
    )
  }
  if (troubles(node).length > 0) {
    return (
      <Tag color="warning" icon={<ExclamationCircleOutlined />}>
        {t('Needs attention')}
      </Tag>
    )
  }
  return (
    <Tag color="success" icon={<CheckCircleOutlined />}>
      {t('Online')}
    </Tag>
  )
}

export function Meter(props: { value: number; max: number; warnAt?: number }) {
  const share = props.max > 0 ? props.value / props.max : 0
  const level = share >= 1 ? ' full' : share >= (props.warnAt ?? 0.85) ? ' high' : ''
  return (
    <div className={`meter${level}`} aria-hidden>
      <i style={{ width: `${Math.min(100, share * 100)}%` }} />
    </div>
  )
}

export function Usage({ customer }: { customer: Pick<Customer, 'used_bytes' | 'quota_bytes'> }) {
  const { used_bytes: used, quota_bytes: quota } = customer
  if (quota === 0) {
    return (
      <span className="numbers nowrap">
        {bytes(used)} <span className="soft">/ {t('unlimited')}</span>
      </span>
    )
  }
  return (
    <div style={{ minWidth: 130 }}>
      <div className="numbers nowrap" style={{ marginBottom: 4 }}>
        {bytes(used)} <span className="soft">/ {bytes(quota)}</span>
      </div>
      <Meter value={used} max={quota} />
    </div>
  )
}

export function Ends({ customer }: { customer: Pick<Customer, 'expires_at' | 'start_days'> }) {
  if (customer.expires_at !== null) {
    return (
      <Tooltip title={dateTime(customer.expires_at)}>
        <span className="nowrap">
          {date(customer.expires_at)} <span className="soft small">{ago(customer.expires_at)}</span>
        </span>
      </Tooltip>
    )
  }
  if (customer.start_days !== null) {
    return <span>{t('{n} {n|day|days} from first use', { n: customer.start_days })}</span>
  }
  return <span className="soft">{t('Never')}</span>
}

export function Ago({ time }: { time: number | null }) {
  if (time === null) return <span className="soft">{t('Never')}</span>
  return (
    <Tooltip title={dateTime(time)}>
      <span className="nowrap">{ago(time)}</span>
    </Tooltip>
  )
}

/** Number with its unit behind it. */
export function Amount({ unit, ...props }: InputNumberProps<number> & { unit: string }) {
  return (
    <Space.Compact block>
      <InputNumber<number> min={0} {...props} style={{ width: '100%' }} />
      <Space.Addon>{unit}</Space.Addon>
    </Space.Compact>
  )
}

/** For devices: `0` is stored for "no limit", which people should not have to know. */
export function Limit({ value, onChange, unit, ...props }: InputNumberProps<number> & { unit: string }) {
  return (
    <Amount
      {...props}
      unit={unit}
      value={value === 0 ? null : value}
      placeholder={t('No limit')}
      onChange={(next) => onChange?.(next ?? 0)}
    />
  )
}

/** Which group a customer belongs to: one that exists or a new name. */
export function GroupInput({ groups, ...props }: { groups: string[] } & Pick<AutoCompleteProps, 'id' | 'value' | 'onChange'>) {
  const matches = (typed: string, name: unknown) => String(name).toLowerCase().includes(typed.trim().toLowerCase())
  return (
    <AutoComplete
      {...props}
      allowClear
      maxLength={64}
      options={groups.map((value) => ({ value }))}
      showSearch={{ filterOption: (typed, option) => matches(typed, option?.value) }}
      style={{ width: '100%' }}
    />
  )
}

// Date pickers work in the browser's time zone; the panel has its own. Both directions keep what
// the clock on the wall says.
export const toPicker = (unix: number): Dayjs => dayjs(at(unix).format('YYYY-MM-DDTHH:mm:ss'))
export const fromPicker = (value: Dayjs): number =>
  dayjs.utc(value.format('YYYY-MM-DDTHH:mm:ss')).unix() - locale.offset * 60

export const PROTOCOLS: Record<Protocol, string> = { vless: 'VLESS', hysteria2: 'Hysteria2' }

export const ProtocolTag = ({ protocol }: { protocol: Protocol }) => (
  <Tag variant="filled" color={protocol === 'vless' ? 'blue' : 'purple'} style={{ marginInlineEnd: 0 }}>
    {PROTOCOLS[protocol]}
  </Tag>
)

/** Inbounds to choose from, by server. */
export function inboundOptions(inbounds: Inbound[] = []) {
  return inbounds.map((i) => ({
    value: i.id,
    label: `${i.node_name}${i.remark ? ` · ${i.remark}` : ''} · ${PROTOCOLS[i.protocol]} ${i.port}`,
  }))
}

export const countModeName = (mode: CountMode): string =>
  ({ both: t('Upload + download'), down: t('Download only'), up: t('Upload only') })[mode]

/** For plans and customers, who follow the settings unless something else is chosen. */
export function countModeOptions(general: CountMode | undefined) {
  return [
    {
      value: '',
      label: general ? t('As in the settings ({mode})', { mode: countModeName(general) }) : t('As in the settings'),
    },
    ...(['both', 'down', 'up'] as const).map((value) => ({ value, label: countModeName(value) })),
  ]
}

export function resetOptions() {
  return [
    { value: 'never', label: t('Never') },
    { value: 'daily', label: t('Every day') },
    { value: 'weekly', label: t('Every week') },
    { value: 'monthly', label: t('Every month') },
  ]
}

export function Discouraged(props: { apple: boolean; port: boolean; /** Leads to better choices. */ onChoose?: () => void }) {
  if (!props.apple && !props.port) return null
  return (
    <Alert
      type="warning"
      showIcon
      style={{ marginBottom: 16 }}
      title={t('Xray itself warns that this raises the risk of the IP address being blocked in China')}
      description={
        <>
          {[
            props.apple && t('Destinations of Apple, iCloud and Microsoft are watched more closely.'),
            props.port && t('Sites use port 443; another port stands out.'),
          ]
            .filter(Boolean)
            .join(' ')}
          {props.apple && props.onChoose && (
            <div style={{ marginTop: 8 }}>
              <Button size="small" onClick={props.onChoose}>
                {t('Show recommended sites')}
              </Button>
            </div>
          )}
        </>
      }
    />
  )
}

export const Hint = ({ children }: { children: ReactNode }) => (
  <p className="soft small" style={{ margin: '0 0 16px' }}>
    {children}
  </p>
)
