import { CheckCircleFilled, LoadingOutlined } from '@ant-design/icons'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Alert, App, Button, Checkbox, Form, Input, InputNumber, Modal, Segmented, Steps, Tabs } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { type Inbound, type Node, api } from '../api'
import { DestinationField } from '../components/Destination'
import { DnsRecord, DomainState, isIp } from '../components/Domain'
import { CopyButton, Hint, PROTOCOLS, portError, useAction, useInbounds, useNodes } from '../components/ui'
import { t, translateError } from '../i18n'

/** Adds a server in three steps, installs one that is already listed again, or moves it elsewhere. */
export function InstallWizard(props: { node?: Node; moving?: boolean; onClose: () => void }) {
  const [id, setId] = useState(props.node?.id)
  const [joined, setJoined] = useState(false)
  const step = id === undefined ? 0 : joined ? 2 : 1
  const { node } = props
  return (
    <Modal
      open
      width={680}
      title={
        node
          ? props.moving
            ? t('Move {name} to another machine', { name: node.name })
            : t('Install {name}', { name: node.name })
          : t('Add a server')
      }
      footer={null}
      onCancel={props.onClose}
      mask={{ closable: false }}
    >
      {node && props.moving && !joined && <Moving node={node} />}
      {!node && (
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

/** What happens when a server moves, before it is started. */
function Moving({ node }: { node: Node }) {
  return (
    <div style={{ margin: '12px 0 4px' }}>
      <p style={{ marginTop: 0 }}>
        {t(
          'The new machine takes over everything: name, keys, customers and settings. Install it with its login or with the same command as before. The old one goes on for 7 days, so nobody is cut off in the meantime.',
        )}
      </p>
      {!isIp(node.host) ? (
        <Hint>
          {node.address
            ? t('Afterwards, let {name} lead to the new machine. All links and QR codes stay valid.', { name: node.host })
            : t(
                'Links of this server contain the domain of the panel, {name}. They stay valid if the panel moves to the new machine as well.',
                { name: node.host },
              )}
        </Hint>
      ) : (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 12 }}
          title={t('This server has no domain, so its links contain an IP address')}
          description={t(
            'On a machine with another IP address, customers need new links and QR codes; only subscriptions update themselves. If you set a domain under “Edit” now, this is the last time.',
          )}
        />
      )}
    </div>
  )
}

function Describe({ onCreated }: { onCreated: (id: number) => void }) {
  const [form] = Form.useForm<{ name: string; port: number; dest?: string; address?: string; hysteria: boolean }>()
  const action = useAction(form)
  return (
    <Form
      form={form}
      layout="vertical"
      initialValues={{ port: 443, hysteria: true }}
      onFinish={(fields) =>
        action.run(async () => {
          const dest = fields.dest?.trim() ?? ''
          // Hysteria2 only needs a name to go by, so a site on another port is of no use to it.
          const site = /^[^:]+(:443)?$/.test(dest) ? dest : ''
          const { id } = await api.post<{ id: number }>('nodes', {
            node: { name: fields.name, address: fields.address?.trim() ?? '' },
            inbounds: [
              { protocol: 'vless', port: fields.port, dest },
              ...(fields.hysteria ? [{ protocol: 'hysteria2', port: fields.port, dest: site }] : []),
            ],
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
      <DomainField />
      <DestinationField nodeId={0} />
      <div className="row" style={{ alignItems: 'flex-start', gap: 20 }}>
        <Form.Item name="port" label={t('Port')} rules={[{ required: true, message: t('Enter a number') }]}>
          <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 100 }} />
        </Form.Item>
        <Form.Item
          name="hysteria"
          label={t('Protocols')}
          valuePropName="checked"
          extra={t('VLESS over TCP with REALITY is always there. Hysteria2 is often faster on bad lines. Keys are created for you.')}
        >
          <Checkbox>{t('Also offer Hysteria2 over UDP')}</Checkbox>
        </Form.Item>
      </div>
      <div style={{ textAlign: 'right' }}>
        <Button type="primary" htmlType="submit" loading={action.busy}>
          {t('Continue')}
        </Button>
      </div>
    </Form>
  )
}

/** The name customers connect to. Expects `address` in the form. */
export function DomainField({ node }: { node?: Node }) {
  return (
    <Form.Item
      name="address"
      label={t('Domain (recommended)')}
      extra={t(
        'Links and QR codes then contain this name instead of the IP address. If you ever move to another machine, you only change where the domain leads, and nobody needs a new code. Empty means the IP address.',
      )}
    >
      <Input spellCheck={false} placeholder={node?.ip || 'tokyo.example.com'} />
    </Form.Item>
  )
}

function Connect({ id, onJoined }: { id: number; onJoined: () => void }) {
  const nodes = useQuery({
    queryKey: ['nodes'],
    queryFn: () => api.get<Node[]>('nodes'),
    refetchInterval: 2000,
  })
  const node = nodes.data?.find((n) => n.id === id)
  // A server that is installed again was perhaps never offline: then another machine in its place
  // is what counts, and one that is the same as before cannot be told from here.
  const before = useRef<Node | undefined>(undefined)
  if (node && !before.current) before.current = node
  const wasOnline = before.current?.state === 'online'
  const moved = node?.previous !== null && node?.previous?.until !== before.current?.previous?.until
  const arrived = node?.state === 'online' && (!wasOnline || moved)
  useEffect(() => {
    if (arrived) onJoined()
  }, [arrived, onJoined])

  return (
    <Tabs
      items={[
        {
          key: 'ssh',
          label: t('With the server’s login'),
          children: <Login id={id} domain={node?.address ?? ''} onDone={onJoined} />,
        },
        { key: 'command', label: t('With a command'), children: <Command id={id} waiting={!wasOnline} /> },
      ]}
    />
  )
}

function Command({ id, waiting }: { id: number; waiting: boolean }) {
  const { modal } = App.useApp()
  const action = useAction()
  const [bbr, setBbr] = useState(true)
  const join = useQuery({
    queryKey: ['join', id, bbr],
    queryFn: () => api.post<{ command: string }>(`nodes/${id}/join`, { bbr }),
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  })
  return (
    <>
      <p style={{ marginTop: 0 }}>{t('Run this on the server, as root or as a user who may use sudo:')}</p>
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
        {t(
          'The command stays the same and never expires. Keep it: run it again on this machine to repair or update it, or on another one, which then takes this server’s place. Whoever has it can do that, so do not show it to others.',
        )}{' '}
        <Button
          type="link"
          size="small"
          style={{ padding: 0 }}
          loading={action.busy}
          onClick={() =>
            modal.confirm({
              title: t('Replace the command?'),
              content: t('For when others have seen it. The one so far stops working; the server itself goes on.'),
              okText: t('Replace'),
              onOk: () => action.run(() => api.post(`nodes/${id}/join`, { bbr, renew: true }), t('Replaced')),
            })
          }
        >
          {t('Replace it …')}
        </Button>
      </Hint>
      <Hint>{t('Debian, Ubuntu, Rocky, Alma and Fedora are supported, on Intel, AMD and ARM.')}</Hint>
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

function Login({ id, domain, onDone }: { id: number; domain: string; onDone: () => void }) {
  const { modal } = App.useApp()
  const client = useQueryClient()
  const [form] = Form.useForm<SshFields>()
  const action = useAction(form)
  const method = Form.useWatch('with', form) ?? 'password'
  const user = Form.useWatch('user', form)
  const host = Form.useWatch('host', form)?.trim() ?? ''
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
      <Hint>{t('The panel signs in, installs everything and opens the ports in the server’s firewall. You do not have to do anything on the server.')}</Hint>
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
      {domain && !isIp(domain) && isIp(host) && !state && (
        <Alert
          type="info"
          showIcon
          title={t('Meanwhile, let the domain lead to this server')}
          description={<DnsRecord name={domain} ip={host} />}
        />
      )}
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
  /** The panel is on the same machine, so nothing came from outside. */
  local: boolean
  /** The address that was tested. */
  host: string
  /** The domain does not lead to the server, so its IP address was tested instead. */
  astray: boolean
  /** There is no such name. */
  nowhere: boolean
  error: string | null
  latency_ms: number
}

/** Result of connecting to an inbound from outside. */
export function ReachResult({ inbound, result }: { inbound: Inbound; result: Reach }) {
  const node = useNodes().data?.find((n) => n.id === inbound.node_id)
  // The server knows best, for example that another program uses the port already.
  const reason = node?.status?.xray.inbound_errors.find((e) => e.tag === `in-${inbound.id}`)?.error
  const udp = inbound.protocol === 'hysteria2'
  const port = `${inbound.public_port ?? inbound.port} (${PROTOCOLS[inbound.protocol]})`
  const tested = result.astray && node && (
    <div className="soft small">
      {t('Tested at {ip}, because {name} does not lead to this server yet.', { ip: result.host, name: node.address })}
    </div>
  )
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
        description={!result.local && tested}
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
        ) : result.nowhere ? (
          t('{name} does not lead anywhere yet', { name: result.host })
        ) : (
          <>
            {udp
              ? t(
                  'Open UDP port {port} in the firewall, both on the server and at your hosting provider. On the server, “Install again” does it. If the provider does not let UDP through at all, customers can still use VLESS.',
                  { port: inbound.public_port ?? inbound.port },
                )
              : t('Open TCP port {port} in the firewall, both on the server and at your hosting provider.', {
                  port: inbound.public_port ?? inbound.port,
                })}
            {tested}
            <div className="soft small">{result.error && translateError('', result.error)}</div>
          </>
        )
      }
    />
  )
}

function Done({ id, onClose }: { id: number; onClose: () => void }) {
  const node = useNodes().data?.find((n) => n.id === id)
  const inbounds = useInbounds().data?.filter((i) => i.node_id === id && i.enabled) ?? []
  const running = node?.status?.xray.state === 'running'
  // Xray is downloaded first; testing the ports before it runs would only raise a false alarm.
  const reach = useQuery({
    queryKey: ['reach', inbounds.map((i) => i.id)],
    queryFn: () =>
      Promise.all(
        inbounds.map(async (inbound) => ({ inbound, result: await api.post<Reach>(`inbounds/${inbound.id}/check`) })),
      ),
    enabled: running && inbounds.length > 0,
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
      {!reach.isFetching &&
        reach.data?.map(({ inbound, result }) => <ReachResult key={inbound.id} inbound={inbound} result={result} />)}
      {node && <DomainState node={node} />}
      {node && isIp(node.host) && (
        <Alert
          type="info"
          showIcon
          title={t('Links of this server contain its IP address')}
          description={t('Set a domain under “Edit” before you hand out links, and they survive a move to another machine.')}
        />
      )}
      <div className="row" style={{ justifyContent: 'flex-end' }}>
        {reach.data?.some(({ result }) => !result.ok) && (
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
