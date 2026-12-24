import {
  CheckCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  GlobalOutlined,
  LoadingOutlined,
  MoreOutlined,
  PlusOutlined,
  RedoOutlined,
  WarningOutlined,
} from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import {
  Alert,
  App,
  Button,
  Checkbox,
  Collapse,
  Dropdown,
  Empty,
  Form,
  Input,
  InputNumber,
  Modal,
  Segmented,
  Select,
  Space,
  Switch,
  Table,
  type TableProps,
  Tooltip,
} from 'antd'
import { useState } from 'react'
import { type Inbound, type Node, type Protocol, api } from '../api'
import { DEFAULT_DEST, DestinationField } from '../components/Destination'
import {
  Hint,
  PROTOCOLS,
  Page,
  ProtocolTag,
  Sheet,
  Waiting,
  useAction,
  useInbounds,
  useNodes,
} from '../components/ui'
import { bytes } from '../format'
import { t } from '../i18n'
import { type Reach, ReachResult } from './Install'

export function Inbounds() {
  const inbounds = useInbounds()
  const nodes = useNodes()
  const { modal } = App.useApp()
  const action = useAction()
  const [editing, setEditing] = useState<Inbound | { node_id?: number; protocol?: Protocol }>()
  const [testing, setTesting] = useState<{ inbound: Inbound; fresh: boolean }>()
  // Servers from before this panel knew Hysteria2, and those that were added without it.
  const without = (nodes.data ?? []).filter(
    (n) => inbounds.data && !inbounds.data.some((i) => i.node_id === n.id && i.protocol === 'hysteria2'),
  )

  const columns: TableProps<Inbound>['columns'] = [
    {
      title: t('Server'),
      render: (_, i) => (
        <>
          <button type="button" className="link" onClick={() => setEditing(i)}>
            {i.node_name}
          </button>
          {i.remark && <div className="soft small">{i.remark}</div>}
        </>
      ),
    },
    { title: t('Protocol'), render: (_, i) => <ProtocolTag protocol={i.protocol} /> },
    {
      title: t('Port'),
      render: (_, i) => (
        <span className="numbers nowrap">
          {i.port} <span className="soft small">{i.protocol === 'vless' ? 'TCP' : 'UDP'}</span>
          {i.public_port && i.public_port !== i.port && <span className="soft"> ← {i.public_port}</span>}
        </span>
      ),
    },
    {
      title: t('Destination site'),
      render: (_, i) => (
        <span className="row">
          {i.dest.replace(/:443$/, '')}
          {(i.discouraged || (i.protocol === 'vless' && i.port !== 443)) && (
            <Tooltip
              title={t('Xray itself warns that this raises the risk of the IP address being blocked in China')}
            >
              <WarningOutlined style={{ color: 'var(--warning)' }} aria-label={t('Warning')} />
            </Tooltip>
          )}
        </span>
      ),
    },
    { title: t('Customers'), align: 'right', render: (_, i) => <span className="numbers">{i.customers}</span> },
    {
      title: t('Traffic'),
      align: 'right',
      render: (_, i) => (
        <Tooltip title={t('Download {down}, upload {up}', { down: bytes(i.down), up: bytes(i.up) })}>
          <span className="numbers nowrap">{bytes(i.up + i.down)}</span>
        </Tooltip>
      ),
    },
    {
      title: t('In use'),
      render: (_, i) => (
        <Switch
          size="small"
          checked={i.enabled}
          loading={action.busy}
          aria-label={t('In use')}
          onChange={(enabled) => action.run(() => api.put(`inbounds/${i.id}`, { ...toInput(i), enabled }))}
        />
      ),
    },
    {
      align: 'right',
      render: (_, i) => (
        <span className="nowrap">
          <Button size="small" icon={<GlobalOutlined />} onClick={() => setTesting({ inbound: i, fresh: false })}>
            {t('Test')}
          </Button>{' '}
          <Dropdown
            trigger={['click']}
            menu={{
              items: [
                { key: 'edit', icon: <EditOutlined />, label: t('Edit') },
                { key: 'reset', icon: <RedoOutlined />, label: t('Set the traffic count back to zero') },
                { type: 'divider' },
                { key: 'delete', icon: <DeleteOutlined />, danger: true, label: t('Delete …') },
              ],
              onClick: ({ key }) => {
                if (key === 'edit') setEditing(i)
                if (key === 'reset') action.run(() => api.post(`inbounds/${i.id}/reset`), t('Set to zero'))
                if (key === 'delete') {
                  modal.confirm({
                    title: t('Delete the inbound on port {port} of {name}?', { port: i.port, name: i.node_name }),
                    content: t('Customers lose the connection through it.'),
                    okText: t('Delete'),
                    okButtonProps: { danger: true },
                    onOk: () => action.run(() => api.delete(`inbounds/${i.id}`), t('Deleted')),
                  })
                }
              },
            }}
          >
            <Button size="small" type="text" icon={<MoreOutlined />} aria-label={t('More')} />
          </Dropdown>
        </span>
      ),
    },
  ]

  return (
    <Page
      title={t('Inbounds')}
      actions={
        <Button type="primary" icon={<PlusOutlined />} disabled={!nodes.data?.length} onClick={() => setEditing({})}>
          {t('Add an inbound')}
        </Button>
      }
    >
      <Hint>
        {t(
          'An inbound is a port on a server that customers connect to: VLESS over TCP with REALITY, or Hysteria2 over UDP. One of each per server is enough.',
        )}
      </Hint>
      {without.length > 0 && <AddHysteria nodes={without} onAdd={(node_id) => setEditing({ node_id, protocol: 'hysteria2' })} />}
      {inbounds.data ? (
        <div className="panel flush">
          <Table<Inbound>
            rowKey="id"
            columns={columns}
            dataSource={inbounds.data}
            pagination={false}
            scroll={{ x: 'max-content' }}
            locale={{
              emptyText: (
                <Empty
                  image={Empty.PRESENTED_IMAGE_SIMPLE}
                  description={nodes.data?.length ? t('No inbounds yet') : t('Add a server first')}
                />
              ),
            }}
          />
        </div>
      ) : (
        <Waiting error={inbounds.error} retry={inbounds.refetch} />
      )}
      {editing && (
        <InboundForm
          inbound={'id' in editing ? editing : undefined}
          start={editing}
          onClose={(moved) => {
            setEditing(undefined)
            if (moved) setTesting({ inbound: moved, fresh: true })
          }}
        />
      )}
      {testing && <ReachTest {...testing} onClose={() => setTesting(undefined)} />}
    </Page>
  )
}

/** Offers Hysteria2 to servers that do not have it. */
function AddHysteria({ nodes, onAdd }: { nodes: Node[]; onAdd: (nodeId: number) => void }) {
  return (
    <Alert
      type="info"
      showIcon
      style={{ marginBottom: 16 }}
      title={t('Without Hysteria2 so far: {names}', { names: nodes.map((n) => n.name).join(', ') })}
      description={
        <>
          <p style={{ margin: '0 0 8px' }}>
            {t(
              'It runs over UDP beside VLESS and is often faster on bad lines. Customers get it with the next update of their subscription. Afterwards, run “Install again” for the server once: that opens the UDP port in its firewall.',
            )}
          </p>
          <Space wrap>
            {nodes.map((n) => (
              <Button key={n.id} size="small" onClick={() => onAdd(n.id)}>
                {t('Add it to {name}', { name: n.name })}
              </Button>
            ))}
          </Space>
        </>
      }
    />
  )
}

/** Connects to an inbound from outside. A `fresh` one was saved a moment ago. */
function ReachTest(props: { inbound: Inbound; fresh: boolean; onClose: () => void }) {
  const { inbound, fresh, onClose } = props
  const reach = useQuery({
    queryKey: ['reach', inbound.id, 'dialog'],
    queryFn: async () => {
      const started = Date.now()
      for (;;) {
        // The server needs a moment to open a new port.
        if (fresh) await new Promise((done) => setTimeout(done, 1500))
        const result = await api.post<Reach>(`inbounds/${inbound.id}/check`)
        if (result.ok || !fresh || Date.now() - started > 6000) return result
      }
    },
    gcTime: 0,
    staleTime: Infinity,
    refetchOnWindowFocus: false,
  })
  return (
    <Modal open title={t('Test from outside')} footer={null} onCancel={onClose}>
      {reach.data ? (
        <ReachResult inbound={inbound} result={reach.data} />
      ) : reach.error ? (
        <Waiting error={reach.error} retry={reach.refetch} />
      ) : (
        <div className="row">
          <LoadingOutlined /> {t('Testing the port from outside …')}
        </div>
      )}
    </Modal>
  )
}

function toInput(i: Inbound) {
  return {
    node_id: i.node_id,
    protocol: i.protocol,
    remark: i.remark,
    enabled: i.enabled,
    listen: i.listen,
    port: i.port,
    dest: i.dest,
    server_names: i.server_names,
    private_key: i.private_key,
    short_ids: i.short_ids,
    fingerprint: i.fingerprint,
    flow: i.flow,
    obfs: i.obfs,
    public_host: i.public_host,
    public_port: i.public_port,
  }
}

type Fields = ReturnType<typeof toInput>

/** Letters and digits that nobody mixes up when typing them. */
function randomPassword(): string {
  const letters = 'abcdefghjkmnpqrstuvwxyz23456789'
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (n) => letters[n % letters.length]).join('')
}

/** Closes with the inbound if customers now have to reach it at another place than before. */
function InboundForm(props: {
  inbound?: Inbound
  /** What a new one starts with. */
  start: { node_id?: number; protocol?: Protocol }
  onClose: (moved?: Inbound) => void
}) {
  const { inbound, start, onClose } = props
  const nodes = useNodes()
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const nodeId = Form.useWatch('node_id', form) ?? 0
  const key = Form.useWatch('private_key', form)
  const protocol = Form.useWatch('protocol', form) ?? inbound?.protocol ?? start.protocol ?? 'vless'
  const vless = protocol === 'vless'
  // Whoever has VLESS on the same server probably wants a new Hysteria2 inbound as well.
  const all = useInbounds().data ?? []
  const beside = inbound || vless ? [] : all.filter((i) => i.node_id === nodeId && i.protocol === 'vless')
  const [share, setShare] = useState(true)

  async function save() {
    if (!(await action.fields())) return
    const fields = form.getFieldsValue(true) as Fields
    const input = {
      ...fields,
      remark: fields.remark ?? '',
      listen: fields.listen ?? '',
      dest: fields.dest ?? '',
      private_key: fields.private_key?.trim() ?? '',
      obfs: fields.obfs?.trim() ?? '',
      public_host: fields.public_host?.trim() ?? '',
      public_port: fields.public_port ?? null,
    }
    // A new destination brings its own name; keeping the old one would only break the disguise.
    if (inbound && input.dest !== inbound.dest && String(input.server_names) === String(inbound.server_names)) {
      input.server_names = []
    }
    let saved: Inbound | undefined
    const done = await action.run(async () => {
      saved = await (inbound
        ? api.put<Inbound>(`inbounds/${inbound.id}`, input)
        : api.post<Inbound>('inbounds', { ...input, like: share ? beside.map((i) => i.id) : [] }))
    }, t('Saved'))
    if (!done || !saved) return
    const online = nodes.data?.some((n) => n.id === saved?.node_id && n.state === 'online')
    const places = (['port', 'public_host', 'public_port', 'enabled'] as const).filter(
      (field) => saved?.[field] !== inbound?.[field],
    )
    onClose(online && saved.enabled && places.length > 0 ? saved : undefined)
  }

  return (
    <Sheet
      open
      title={inbound ? t('Edit the inbound of {name}', { name: inbound.node_name }) : t('Add an inbound')}
      onClose={() => onClose()}
      onSave={save}
      busy={action.busy}
    >
      <Form<Fields>
        form={form}
        layout="vertical"
        initialValues={
          inbound
            ? { ...toInput(inbound), dest: inbound.dest.replace(/:443$/, '') }
            : {
                node_id: start.node_id ?? nodes.data?.[0]?.id,
                protocol: start.protocol ?? 'vless',
                enabled: true,
                port: 443,
                server_names: [],
                short_ids: [],
                fingerprint: 'chrome',
                flow: 'xtls-rprx-vision',
                public_port: null,
              }
        }
      >
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="node_id"
            label={t('Server')}
            className="grow"
            rules={[{ required: true, message: t('Choose a server') }]}
          >
            <Select options={nodes.data?.map((n) => ({ value: n.id, label: n.name }))} disabled={!!inbound} />
          </Form.Item>
          <Form.Item name="port" label={t('Port')} rules={[{ required: true, message: t('Enter a number') }]}>
            <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 110 }} />
          </Form.Item>
        </div>
        {!inbound && (
          <Form.Item name="protocol" label={t('Protocol')}>
            <Segmented
              options={[
                { value: 'vless', label: `${PROTOCOLS.vless} (TCP + REALITY)` },
                { value: 'hysteria2', label: `${PROTOCOLS.hysteria2} (UDP)` },
              ]}
            />
          </Form.Item>
        )}
        <Form.Item
          name="remark"
          label={t('Name for customers')}
          extra={t('Shown in their apps. Empty means the name of the server.')}
        >
          <Input maxLength={64} />
        </Form.Item>
        {vless ? (
          <DestinationField nodeId={nodeId} />
        ) : (
          <>
            <Form.Item
              name="dest"
              label={t('Disguise as the site')}
              extra={t('Whoever probes the port sees this site. Empty means {name}.', { name: DEFAULT_DEST })}
            >
              <Input spellCheck={false} placeholder={DEFAULT_DEST} />
            </Form.Item>
            <Form.Item
              name="obfs"
              label={t('Obfuscation password')}
              extra={t(
                'Usually not needed. With one, packets look like noise (Salamander): for networks that slow down or block this kind of traffic. Everyone gets new links with it.',
              )}
            >
              <Obfuscation />
            </Form.Item>
          </>
        )}
        {inbound && (
          <Hint>
            {t(
              'The port, the site and the keys are part of the links. After a change, subscriptions follow with their next update; single links and QR codes have to be handed out again.',
            )}
          </Hint>
        )}
        {beside.length > 0 && (
          <Form.Item extra={t('Otherwise only plans and customers with all servers get it.')}>
            <Checkbox checked={share} onChange={(event) => setShare(event.target.checked)}>
              {t('Give it to everyone who has VLESS on this server')}
            </Checkbox>
          </Form.Item>
        )}
        {!inbound && !vless && (
          <Hint>
            {t(
              'The UDP port has to be open in the firewall. After saving, the panel tests it from outside and tells you what to do.',
            )}
          </Hint>
        )}
        <Collapse
          ghost
          items={[
            {
              key: 'more',
              forceRender: true,
              label: t('More'),
              children: (
                <>
                  {vless && <VlessDetails inbound={inbound} ownKey={!!inbound && key === inbound.private_key} />}
                  <Form.Item
                    name="public_host"
                    label={t('Address for customers')}
                    extra={t('When customers connect through a relay or a forwarded port. Empty means the server itself.')}
                  >
                    <Input spellCheck={false} />
                  </Form.Item>
                  <Form.Item name="public_port" label={t('Port for customers')}>
                    <InputNumber
                      min={1}
                      max={65535}
                      precision={0}
                      controls={false}
                      placeholder={t('The same')}
                      style={{ width: 140 }}
                    />
                  </Form.Item>
                  <Form.Item name="listen" label={t('Listen on')} extra={t('Empty means all addresses of the server.')}>
                    <Input spellCheck={false} />
                  </Form.Item>
                </>
              ),
            },
          ]}
        />
        {!inbound && (
          <div className="row soft small">
            <CheckCircleOutlined />
            {t('Keys are created for you.')}
          </div>
        )}
      </Form>
    </Sheet>
  )
}

function Obfuscation(props: { id?: string; value?: string; onChange?: (value: string) => void }) {
  return (
    <Space.Compact block>
      <Input
        id={props.id}
        value={props.value}
        onChange={(event) => props.onChange?.(event.target.value)}
        placeholder={t('None')}
        spellCheck={false}
        allowClear
      />
      <Button onClick={() => props.onChange?.(randomPassword())}>{t('Create one')}</Button>
    </Space.Compact>
  )
}

/** What only VLESS with REALITY has. */
function VlessDetails({ inbound, ownKey }: { inbound?: Inbound; ownKey: boolean }) {
  return (
    <>
      <Form.Item
        name="server_names"
        label={t('Server names (SNI)')}
        extra={t('Empty means the name of the destination site.')}
      >
        <Select mode="tags" open={false} suffix={null} tokenSeparators={[',', ' ']} />
      </Form.Item>
      <Form.Item
        name="private_key"
        label={t('Private key')}
        extra={ownKey ? `${t('Public key')}: ${inbound?.public_key}` : t('Empty means a new key.')}
      >
        <Input.Password autoComplete="off" />
      </Form.Item>
      <Form.Item name="short_ids" label={t('Short ids')} extra={t('Empty means a new one.')}>
        <Select mode="tags" open={false} suffix={null} tokenSeparators={[',', ' ']} />
      </Form.Item>
      <div className="row" style={{ alignItems: 'flex-start' }}>
        <Form.Item name="flow" label={t('Flow')} className="grow">
          <Select
            options={[
              { value: 'xtls-rprx-vision', label: 'xtls-rprx-vision' },
              { value: '', label: t('None') },
            ]}
          />
        </Form.Item>
        <Form.Item
          name="fingerprint"
          label={t('Fingerprint')}
          className="grow"
          tooltip={t(
            'Which browser the apps of customers imitate. Chrome works with the most apps; the others need recent ones.',
          )}
        >
          <Select options={['chrome', 'firefox', 'safari', 'random'].map((value) => ({ value }))} />
        </Form.Item>
      </div>
    </>
  )
}
