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
  App,
  Button,
  Collapse,
  Dropdown,
  Empty,
  Form,
  Input,
  InputNumber,
  Modal,
  Select,
  Switch,
  Table,
  type TableProps,
  Tooltip,
} from 'antd'
import { useState } from 'react'
import { type Inbound, api } from '../api'
import { DestinationField } from '../components/Destination'
import { Hint, Page, Sheet, Waiting, useAction, useInbounds, useNodes } from '../components/ui'
import { bytes } from '../format'
import { t } from '../i18n'
import { type Reach, ReachResult } from './Install'

export function Inbounds() {
  const inbounds = useInbounds()
  const nodes = useNodes()
  const { modal } = App.useApp()
  const action = useAction()
  const [editing, setEditing] = useState<Inbound | 'new'>()
  const [testing, setTesting] = useState<{ inbound: Inbound; fresh: boolean }>()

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
    {
      title: t('Port'),
      render: (_, i) => (
        <span className="numbers nowrap">
          {i.port}
          {i.public_port && i.public_port !== i.port && <span className="soft"> ← {i.public_port}</span>}
        </span>
      ),
    },
    {
      title: t('Destination site'),
      render: (_, i) => (
        <span className="row">
          {i.dest.replace(/:443$/, '')}
          {(i.discouraged || i.port !== 443) && (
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
        <Button type="primary" icon={<PlusOutlined />} disabled={!nodes.data?.length} onClick={() => setEditing('new')}>
          {t('Add an inbound')}
        </Button>
      }
    >
      <Hint>
        {t(
          'An inbound is a port on a server that customers connect to, with VLESS over TCP and REALITY. Usually one per server is enough.',
        )}
      </Hint>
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
          inbound={editing === 'new' ? undefined : editing}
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
    public_host: i.public_host,
    public_port: i.public_port,
  }
}

type Fields = ReturnType<typeof toInput>

/** Closes with the inbound if customers now have to reach it at another place than before. */
function InboundForm({ inbound, onClose }: { inbound?: Inbound; onClose: (moved?: Inbound) => void }) {
  const nodes = useNodes()
  const [form] = Form.useForm<Fields>()
  const action = useAction(form)
  const nodeId = Form.useWatch('node_id', form) ?? 0
  const key = Form.useWatch('private_key', form)

  async function save() {
    if (!(await action.fields())) return
    const fields = form.getFieldsValue(true) as Fields
    const input = {
      ...fields,
      remark: fields.remark ?? '',
      listen: fields.listen ?? '',
      dest: fields.dest ?? '',
      private_key: fields.private_key?.trim() ?? '',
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
        : api.post<Inbound>('inbounds', input))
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
                node_id: nodes.data?.[0]?.id,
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
        <Form.Item
          name="remark"
          label={t('Name for customers')}
          extra={t('Shown in their apps. Empty means the name of the server.')}
        >
          <Input maxLength={64} />
        </Form.Item>
        <DestinationField nodeId={nodeId} />
        {inbound && (
          <Hint>
            {t('Changes to port, destination or keys reach customers with the next update of their subscription.')}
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
                    extra={
                      inbound && key === inbound.private_key
                        ? `${t('Public key')}: ${inbound.public_key}`
                        : t('Empty means a new key.')
                    }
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
