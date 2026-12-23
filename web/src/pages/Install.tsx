import { CheckCircleFilled, LoadingOutlined } from '@ant-design/icons'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Alert, App, Button, Checkbox, Collapse, Form, Input, InputNumber, Modal, Segmented, Steps, Tabs } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { type Inbound, type Node, api } from '../api'
import { DestinationField } from '../components/Destination'
import { CopyButton, Hint, portError, useAction, useInbounds, useNodes } from '../components/ui'
import { dateTime } from '../format'
import { t, translateError } from '../i18n'

/** Adds a server in three steps, or installs one that is already listed again. */
export function InstallWizard(props: { node?: Node; onClose: () => void }) {
  const [id, setId] = useState(props.node?.id)
  const [joined, setJoined] = useState(false)
  const step = id === undefined ? 0 : joined ? 2 : 1
  return (
    <Modal
      open
      width={680}
      title={props.node ? t('Install {name}', { name: props.node.name }) : t('Add a server')}
      footer={null}
      onCancel={props.onClose}
      mask={{ closable: false }}
    >
      {!props.node && (
        <Steps
          size="small"
          responsive={false}
          current={step}
          style={{ margin: '18px 0 24px' }}
          items={[{ title: t('Server') }, { title: t('Install') }, { title: t('Done') }]}
        />
      )}
      {id === undefined ? (
        <Describe onCreated={setId} />
      ) : joined ? (
        <Done id={id} onClose={props.onClose} />
      ) : (
        <Connect id={id} onJoined={() => setJoined(true)} />
      )}
    </Modal>
  )
}

function Describe({ onCreated }: { onCreated: (id: number) => void }) {
  const [form] = Form.useForm<{ name: string; port: number; dest?: string; address?: string }>()
  const action = useAction(form)
  return (
    <Form
      form={form}
      layout="vertical"
      initialValues={{ port: 443 }}
      onFinish={(fields) =>
        action.run(async () => {
          const { id } = await api.post<{ id: number }>('nodes', {
            node: { name: fields.name, address: fields.address ?? '' },
            inbound: { port: fields.port, dest: fields.dest ?? '' },
          })
          onCreated(id)
        })
      }
    >
      <Form.Item
        name="name"
        label={t('Name')}
        extra={t('Customers see it in their app, for example “Tokyo 1”.')}
        rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
      >
        <Input autoFocus maxLength={64} />
      </Form.Item>
      <Form.Item name="port" label={t('Port')} rules={[{ required: true, message: t('Enter a number') }]}>
        <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 140 }} />
      </Form.Item>
      <DestinationField nodeId={0} />
      <Hint>{t('The connection is VLESS over TCP with REALITY and Vision. Keys are created for you.')}</Hint>
      <Collapse
        ghost
        style={{ marginBottom: 12 }}
        items={[
          {
            key: 'more',
            forceRender: true,
            label: t('More'),
            children: (
              <Form.Item
                name="address"
                label={t('Address for customers')}
                extra={t('A domain or IP address. Empty means the address the server connects from.')}
              >
                <Input spellCheck={false} />
              </Form.Item>
            ),
          },
        ]}
      />
      <div style={{ textAlign: 'right' }}>
        <Button type="primary" htmlType="submit" loading={action.busy}>
          {t('Continue')}
        </Button>
      </div>
    </Form>
  )
}

function Connect({ id, onJoined }: { id: number; onJoined: () => void }) {
  const nodes = useQuery({
    queryKey: ['nodes'],
    queryFn: () => api.get<Node[]>('nodes'),
    refetchInterval: 2000,
  })
  const node = nodes.data?.find((n) => n.id === id)
  // A server that is installed again was perhaps never offline: what counts is a new agent.
  const before = useRef<Node | undefined>(undefined)
  if (node && !before.current) before.current = node
  const since = before.current?.state === 'online' ? Infinity : 0
  useEffect(() => {
    if (node?.state === 'online' && since === 0) onJoined()
  }, [node?.state, since, onJoined])

  return (
    <Tabs
      items={[
        { key: 'command', label: t('With a command'), children: <Command id={id} waiting={since === 0} /> },
        { key: 'ssh', label: t('With the server’s login'), children: <Login id={id} onDone={onJoined} /> },
      ]}
    />
  )
}

function Command({ id, waiting }: { id: number; waiting: boolean }) {
  const [bbr, setBbr] = useState(true)
  const join = useQuery({
    queryKey: ['join', id, bbr],
    queryFn: () => api.post<{ command: string; expires_at: number }>(`nodes/${id}/join`, { bbr }),
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  })
  return (
    <>
      <p style={{ marginTop: 0 }}>{t('Run this on the new server, as root or as a user who may use sudo:')}</p>
      <div className="code" style={{ marginBottom: 12, minHeight: 64 }}>
        {join.data?.command ?? join.error?.message ?? '…'}
      </div>
      <div className="row wrap" style={{ marginBottom: 16 }}>
        {join.data && <CopyButton type="primary" text={join.data.command} label={t('Copy the command')} />}
        <Checkbox checked={bbr} onChange={(event) => setBbr(event.target.checked)}>
          {t('Turn on BBR (faster on long routes)')}
        </Checkbox>
      </div>
      <Hint>
        {join.data && t('Works once, until {time}.', { time: dateTime(join.data.expires_at) })}{' '}
        {t('Debian, Ubuntu, Rocky, Alma and Fedora are supported, on Intel, AMD and ARM.')}
      </Hint>
      {waiting && (
        <div className="row">
          <LoadingOutlined /> {t('Waiting for the server to connect …')}
        </div>
      )}
    </>
  )
}

interface SshFields {
  host: string
  port: number
  user: string
  with: 'password' | 'key'
  password?: string
  private_key?: string
  passphrase?: string
  bbr: boolean
}

interface Progress {
  lines: string[]
  done: boolean
  error: { code: string; message: string } | null
}

function Login({ id, onDone }: { id: number; onDone: () => void }) {
  const { modal } = App.useApp()
  const client = useQueryClient()
  const [form] = Form.useForm<SshFields>()
  const action = useAction(form)
  const method = Form.useWatch('with', form) ?? 'password'
  const user = Form.useWatch('user', form)
  const [job, setJob] = useState<string>()
  const progress = useQuery({
    queryKey: ['deploy', job],
    queryFn: () => api.get<Progress>(`deploys/${job}`),
    enabled: job !== undefined,
    refetchInterval: (query) => (query.state.data?.done ? false : 700),
  })
  const state = job ? progress.data : undefined
  const running = job !== undefined && !state?.done

  const start = (accept_new_identity: boolean) =>
    action.run(async () => {
      const f = form.getFieldsValue(true) as SshFields
      const { id: started } = await api.post<{ id: string }>(`nodes/${id}/deploy`, {
        host: f.host.trim(),
        port: f.port,
        user: f.user.trim(),
        password: f.password ?? '',
        private_key: f.with === 'key' ? (f.private_key ?? '') : '',
        passphrase: f.with === 'key' ? (f.passphrase ?? '') : '',
        bbr: f.bbr,
        accept_new_identity,
      })
      setJob(started)
    })

  // Every result is handled once, also when React renders this twice.
  const handled = useRef<string>(undefined)
  useEffect(() => {
    if (!job || !state?.done || handled.current === job) return
    handled.current = job
    if (!state.error) {
      client.invalidateQueries({ queryKey: ['nodes'] }).then(onDone)
    } else if (state.error.code === 'ssh_identity') {
      modal.confirm({
        title: t('This is not the same server as last time'),
        content: translateError(state.error.code, state.error.message),
        okText: t('It was reinstalled, continue'),
        okButtonProps: { danger: true },
        onOk: () => start(true),
      })
    }
  })

  return (
    <Form
      form={form}
      layout="vertical"
      disabled={running}
      initialValues={{ port: 22, user: 'root', with: 'password', bbr: true }}
      onFinish={() => start(false)}
      autoComplete="off"
    >
      <div className="row wrap" style={{ alignItems: 'flex-start' }}>
        <Form.Item
          name="host"
          label={t('IP address or domain')}
          style={{ flex: '1 1 230px' }}
          rules={[{ required: true, whitespace: true, message: t('Enter an address') }]}
        >
          <Input spellCheck={false} />
        </Form.Item>
        <Form.Item name="port" label={t('SSH port')} rules={[{ required: true, message: t('Enter a number') }]}>
          <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 90 }} />
        </Form.Item>
        <Form.Item name="user" label={t('User name')} rules={[{ required: true, message: t('Enter a name') }]}>
          <Input style={{ width: 130 }} spellCheck={false} autoComplete="off" />
        </Form.Item>
      </div>
      <Form.Item name="with" style={{ marginBottom: 12 }}>
        <Segmented
          options={[
            { value: 'password', label: t('Password') },
            { value: 'key', label: t('Private key') },
          ]}
        />
      </Form.Item>
      {method === 'password' ? (
        <Form.Item name="password" rules={[{ required: true, message: t('Enter the password') }]}>
          <Input.Password autoComplete="new-password" placeholder={t('Password')} />
        </Form.Item>
      ) : (
        <>
          <Form.Item name="private_key" rules={[{ required: true, message: t('Paste the key') }]}>
            <Input.TextArea
              autoSize={{ minRows: 4, maxRows: 8 }}
              spellCheck={false}
              placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
              className="numbers"
            />
          </Form.Item>
          <Form.Item name="passphrase">
            <Input.Password autoComplete="new-password" placeholder={t('Passphrase of the key, if it has one')} />
          </Form.Item>
          {user !== undefined && user.trim() !== 'root' && (
            <Form.Item name="password">
              <Input.Password
                autoComplete="new-password"
                placeholder={t('Password for sudo, if the server asks for one')}
              />
            </Form.Item>
          )}
        </>
      )}
      <Form.Item name="bbr" valuePropName="checked">
        <Checkbox>{t('Turn on BBR (faster on long routes)')}</Checkbox>
      </Form.Item>
      <div className="row wrap" style={{ marginBottom: 14 }}>
        <Button type="primary" htmlType="submit" loading={action.busy || running}>
          {running ? t('Installing …') : state?.error ? t('Try again') : t('Install now')}
        </Button>
        <span className="soft small grow">{t('The login is used once and not stored.')}</span>
      </div>
      {state && <Log lines={state.lines} />}
      {state?.error && (
        <Alert
          type="error"
          showIcon
          style={{ marginTop: 12 }}
          title={translateError(state.error.code, state.error.message)}
        />
      )}
    </Form>
  )
}

export function Log({ lines, height = 200 }: { lines: string[]; height?: number | string }) {
  const box = useRef<HTMLDivElement>(null)
  const last = lines.at(-1)
  // Follows new lines unless someone has scrolled up to read.
  const follow = useRef(true)
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when a line was added
  useEffect(() => {
    if (follow.current && box.current) box.current.scrollTop = box.current.scrollHeight
  }, [lines.length, last])
  return (
    <div
      ref={box}
      className="code"
      style={{ height }}
      onScroll={(event) => {
        const { scrollTop, scrollHeight, clientHeight } = event.currentTarget
        follow.current = scrollHeight - scrollTop - clientHeight < 30
      }}
    >
      {lines.map((line, i) => (
        <div key={`${i}${line}`}>{line || ' '}</div>
      ))}
    </div>
  )
}

export interface Reach {
  ok: boolean
  local: boolean
  error: string | null
  latency_ms: number
}

/** Result of connecting to an inbound from outside. */
export function ReachResult({ inbound, result }: { inbound: Inbound; result: Reach }) {
  const node = useNodes().data?.find((n) => n.id === inbound.node_id)
  // The server knows best, for example that another program uses the port already.
  const reason = node?.status?.xray.inbound_errors.find((e) => e.tag === `in-${inbound.id}`)?.error
  const port = inbound.public_port ?? inbound.port
  if (result.ok) {
    return (
      <Alert
        type="success"
        showIcon
        title={
          result.local
            ? t('Port {port} works on this server itself. Whether it is open to the internet cannot be tested from here.', {
                port,
              })
            : t('Port {port} is reachable from outside. Answer in {n} ms.', { port, n: result.latency_ms })
        }
      />
    )
  }
  return (
    <Alert
      type="error"
      showIcon
      title={t('Port {port} does not answer from outside', { port })}
      description={
        reason !== undefined ? (
          portError(reason)
        ) : (
          <>
            {t('Open TCP port {port} in the firewall, both on the server and at your hosting provider.', { port })}
            <div className="soft small">{result.error}</div>
          </>
        )
      }
    />
  )
}

function Done({ id, onClose }: { id: number; onClose: () => void }) {
  const node = useNodes().data?.find((n) => n.id === id)
  const inbound = useInbounds().data?.find((i) => i.node_id === id)
  const running = node?.status?.xray.state === 'running'
  // Xray is downloaded first; testing the port before it runs would only raise a false alarm.
  const reach = useQuery({
    queryKey: ['reach', inbound?.id],
    queryFn: () => api.post<Reach>(`inbounds/${inbound?.id}/check`),
    enabled: running && inbound !== undefined,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  })
  const xray = node?.status?.xray
  const trouble = xray?.installing?.error
  return (
    <div className="stack">
      <div className="row" style={{ fontSize: 16 }}>
        <CheckCircleFilled style={{ color: 'var(--good)', fontSize: 22 }} />
        {t('{name} is connected.', { name: node?.name ?? '' })}
      </div>
      {!running &&
        (xray?.state === 'error' ? (
          <Alert type="error" showIcon title={xray.error} />
        ) : (
          <div>
            <LoadingOutlined /> {t('Xray is being installed …')}
            {trouble && <div className="soft small">{t('The last attempt failed: {error}', { error: trouble })}</div>}
          </div>
        ))}
      {running && reach.isFetching && (
        <div className="row">
          <LoadingOutlined /> {t('Testing the port from outside …')}
        </div>
      )}
      {inbound && reach.data && !reach.isFetching && <ReachResult inbound={inbound} result={reach.data} />}
      <div className="row" style={{ justifyContent: 'flex-end' }}>
        {reach.data && !reach.data.ok && (
          <Button onClick={() => reach.refetch()} loading={reach.isFetching}>
            {t('Test again')}
          </Button>
        )}
        <Button type="primary" onClick={onClose}>
          {t('Close')}
        </Button>
      </div>
    </div>
  )
}
