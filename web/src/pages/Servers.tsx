import {
  ArrowDownOutlined,
  ArrowUpOutlined,
  DeleteOutlined,
  EditOutlined,
  FileTextOutlined,
  LoadingOutlined,
  MoreOutlined,
  PlusOutlined,
  RedoOutlined,
  SwapOutlined,
  ToolOutlined,
} from '@ant-design/icons'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import {
  Alert,
  App,
  Button,
  Checkbox,
  Collapse,
  Drawer,
  Dropdown,
  Empty,
  Form,
  Input,
  InputNumber,
  Modal,
  Switch,
  Tooltip,
} from 'antd'
import { useState } from 'react'
import { useMe } from '../App'
import { type Node, api, query } from '../api'
import {
  Ago,
  CopyButton,
  Hint,
  Meter,
  NodeState,
  Page,
  Sheet,
  Waiting,
  troubles,
  useAction,
  useNodes,
  useSettled,
} from '../components/ui'
import { DomainState, DomainWarning } from '../components/Domain'
import { bytes, dateTime, duration } from '../format'
import { t } from '../i18n'
import { DomainField, InstallWizard, Log } from './Install'

type Kind = 'install' | 'move' | 'edit' | 'logs' | 'delete'
type Open = { kind: Kind; node: Node } | { kind: 'add' }

export function Servers() {
  const nodes = useNodes()
  const [open, setOpen] = useState<Open>()
  const close = () => setOpen(undefined)
  return (
    <Page
      title={t('Servers')}
      actions={
        <Button type="primary" icon={<PlusOutlined />} onClick={() => setOpen({ kind: 'add' })}>
          {t('Add a server')}
        </Button>
      }
    >
      {!nodes.data && <Waiting error={nodes.error} retry={nodes.refetch} />}
      {nodes.data?.length === 0 && (
        <div className="panel">
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('No servers yet')} />
        </div>
      )}
      <div
        style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(min(100%, 370px), 1fr))', gap: 16 }}
      >
        {nodes.data?.map((node) => (
          <Card key={node.id} node={node} onOpen={(kind) => setOpen({ kind, node })} />
        ))}
      </div>
      {open?.kind === 'add' && <InstallWizard onClose={close} />}
      {(open?.kind === 'install' || open?.kind === 'move') && (
        <InstallWizard node={open.node} moving={open.kind === 'move'} onClose={close} />
      )}
      {open?.kind === 'edit' && <NodeForm node={open.node} onClose={close} />}
      {open?.kind === 'logs' && <Logs node={open.node} onClose={close} />}
      {open?.kind === 'delete' && <Remove node={open.node} onClose={close} />}
    </Page>
  )
}

function Gauge(props: { name: string; value: number; max: number; details: string }) {
  const percent = props.max > 0 ? Math.round((props.value / props.max) * 100) : 0
  return (
    <Tooltip title={props.details}>
      <div>
        <div className="row small" style={{ justifyContent: 'space-between', marginBottom: 4 }}>
          <span className="soft">{props.name}</span>
          <span className="numbers">{percent}%</span>
        </div>
        <Meter value={props.value} max={props.max} />
      </div>
    </Tooltip>
  )
}

function Card({ node, onOpen }: { node: Node; onOpen: (kind: Kind) => void }) {
  const { modal } = App.useApp()
  const me = useMe()
  const action = useAction()
  const online = node.state === 'online'
  const { system, xray, agent } = node.status ?? {}
  const outdated = online && agent && agent.version !== me.version
  return (
    <section className="panel" style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      <div className="row">
        <div className="grow">
          <div className="cut" style={{ fontWeight: 600, fontSize: 16 }}>
            {node.name}
          </div>
          <div className="soft small cut numbers">
            {node.host || t('Address not known yet')}
          </div>
        </div>
        <NodeState node={node} />
        <Dropdown
          trigger={['click']}
          menu={{
            items: [
              { key: 'edit', icon: <EditOutlined />, label: t('Edit') },
              { key: 'logs', icon: <FileTextOutlined />, label: t('Logs'), disabled: !online },
              { key: 'restart', icon: <RedoOutlined />, label: t('Restart Xray'), disabled: !online },
              {
                key: 'install',
                icon: <ToolOutlined />,
                label: node.state === 'new' ? t('Install') : t('Install again'),
              },
              ...(node.state === 'new'
                ? []
                : [{ key: 'move', icon: <SwapOutlined />, label: t('Move to another machine …') }]),
              { type: 'divider' },
              { key: 'delete', icon: <DeleteOutlined />, danger: true, label: t('Delete …') },
            ],
            onClick: ({ key }) => {
              if (key === 'restart') {
                action.run(() => api.post(`nodes/${node.id}/restart`), t('Xray was restarted'))
              } else {
                onOpen(key as Kind)
              }
            },
          }}
        >
          <Button type="text" icon={<MoreOutlined />} aria-label={t('More')} loading={action.busy} />
        </Dropdown>
      </div>

      {node.state === 'new' && (
        <Button type="primary" onClick={() => onOpen('install')}>
          {t('Install')}
        </Button>
      )}
      {node.state === 'offline' && (
        <Alert
          type="error"
          showIcon
          title={
            <>
              {t('Last heard from:')} <Ago time={node.seen_at} />
            </>
          }
          description={t('Customers can still be connected: a server keeps working while the panel is out of reach.')}
        />
      )}
      {troubles(node).map((text) => (
        <Alert key={text} type="error" showIcon title={text} />
      ))}
      {node.state !== 'new' && <DomainWarning node={node} />}
      {node.previous && (
        <Alert
          type="info"
          showIcon
          title={
            <>
              {t('The previous machine {ip} goes on until {time}', {
                ip: node.previous.ip,
                time: dateTime(node.previous.until),
              })}{' '}
              ·{' '}
              <button
                type="button"
                className="link inline"
                onClick={() =>
                  modal.confirm({
                    title: t('Stop the previous machine {ip}?', { ip: node.previous?.ip ?? '' }),
                    content: (
                      <>
                        <p>
                          {t('It still serves customers whose apps know the old address. After that it stops by itself.')}
                        </p>
                        {t('Customers who are still connected through it have to connect again, to the new one.')}
                      </>
                    ),
                    okText: t('Stop it now'),
                    okButtonProps: { danger: true },
                    onOk: () => action.run(() => api.post(`nodes/${node.id}/retire`), t('It stops within seconds')),
                  })
                }
              >
                {t('Stop it now')}
              </button>
            </>
          }
        />
      )}

      {online && system && (
        <>
          <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: 16 }}>
            <Gauge
              name={t('Processor')}
              value={system.cpu_percent}
              max={100}
              details={t('{n} {n|core|cores}, load {load}', { n: system.cpu_cores, load: system.load1.toFixed(2) })}
            />
            <Gauge
              name={t('Memory')}
              value={system.mem_used}
              max={system.mem_total}
              details={t('{used} of {total}', { used: bytes(system.mem_used), total: bytes(system.mem_total) })}
            />
            <Gauge
              name={t('Disk')}
              value={system.disk_used}
              max={system.disk_total}
              details={t('{used} of {total}', { used: bytes(system.disk_used), total: bytes(system.disk_total) })}
            />
          </div>
          <dl className="facts small">
            <dt>{t('Network')}</dt>
            <dd className="numbers">
              <ArrowDownOutlined aria-label={t('Received')} /> {bytes(system.net_rx_rate)}/s &nbsp;{' '}
              <ArrowUpOutlined aria-label={t('Sent')} /> {bytes(system.net_tx_rate)}/s
            </dd>
            <dt>Xray</dt>
            <dd>
              {xray?.state === 'running'
                ? t('{version}, running for {time}', { version: xray.version, time: duration(xray.uptime_secs) })
                : !xray?.installing && t('Not running')}
              {xray?.installing && (
                <div>
                  <LoadingOutlined /> {t('{version} is being installed …', { version: xray.installing.version })}
                </div>
              )}
            </dd>
            <dt>{t('System')}</dt>
            <dd>
              {[agent?.hostname, agent?.os, agent?.arch].filter(Boolean).join(' · ')},{' '}
              {t('up for {time}', { time: duration(system.uptime_secs) })}
            </dd>
          </dl>
        </>
      )}
      <div className="row wrap small soft numbers" style={{ marginTop: 'auto', justifyContent: 'space-between' }}>
        <span>{t('Today: {amount}', { amount: bytes(node.traffic_today) })}</span>
        <span>{t('30 days: {amount}', { amount: bytes(node.traffic_month) })}</span>
        <span>{t('{n} {n|inbound|inbounds}', { n: node.inbounds })}</span>
      </div>
      {outdated && (
        <Button
          size="small"
          loading={action.busy}
          onClick={() => action.run(() => api.post(`nodes/${node.id}/upgrade`), t('The agent restarts with the new version. Connections are back in a few seconds.'))}
        >
          {t('Update the agent from {old} to {new}', { old: agent.version, new: me.version })}
        </Button>
      )}
    </section>
  )
}

const JSON_FIELDS = ['custom_outbounds', 'custom_rules'] as const

function NodeForm({ node, onClose }: { node: Node; onClose: () => void }) {
  const [form] = Form.useForm()
  const action = useAction(form)
  const address = Form.useWatch('address', form) ?? node.address
  // What is found out about the domain in the meantime shows up, too.
  const current = useNodes().data?.find((n) => n.id === node.id) ?? node
  const list = {
    validator: async (_: unknown, value: string) => {
      if (!value?.trim()) return
      let parsed: unknown
      try {
        parsed = JSON.parse(value)
      } catch (e) {
        throw new Error((e as Error).message)
      }
      if (!Array.isArray(parsed)) throw new Error(t('This must be a list: [ … ]'))
    },
  }
  const text = (value: unknown[]) => (value.length > 0 ? JSON.stringify(value, null, 2) : '')
  async function save() {
    if (!(await action.fields())) return
    const fields = form.getFieldsValue(true)
    const input = {
      name: fields.name,
      address: fields.address ?? '',
      enabled: fields.enabled,
      sort: fields.sort ?? 0,
      traffic_rate: fields.traffic_rate,
      block_private: fields.block_private,
      block_bittorrent: fields.block_bittorrent,
      log_connections: fields.log_connections,
      note: fields.note ?? '',
      ...Object.fromEntries(JSON_FIELDS.map((name) => [name, JSON.parse(fields[name]?.trim() || '[]')])),
    }
    if (await action.run(() => api.put(`nodes/${node.id}`, input), t('Saved'))) onClose()
  }
  return (
    <Sheet title={t('Edit {name}', { name: node.name })} open onClose={onClose} onSave={save} busy={action.busy}>
      <Form
        form={form}
        layout="vertical"
        initialValues={{
          ...node,
          custom_outbounds: text(node.custom_outbounds),
          custom_rules: text(node.custom_rules),
        }}
      >
        <Form.Item
          name="name"
          label={t('Name')}
          rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
        >
          <Input maxLength={64} />
        </Form.Item>
        <DomainField node={node} />
        {address !== node.address ? (
          node.state !== 'new' && (
            <Hint>
              {t(
                'Subscriptions get the new address by themselves. Single links and QR codes that were handed out before keep the old one.',
              )}
            </Hint>
          )
        ) : (
          <div style={{ marginBottom: 20 }}>
            <DomainState node={current} />
          </div>
        )}
        <Form.Item name="enabled" label={t('In use')} valuePropName="checked">
          <Switch />
        </Form.Item>
        <div className="row" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="traffic_rate"
            label={t('Traffic counts')}
            className="grow"
            tooltip={t('2 counts every gigabyte twice, for expensive servers. 0 makes the traffic free.')}
            rules={[{ required: true, message: t('Enter a number') }]}
          >
            <InputNumber min={0} max={100} step={0.1} prefix="×" style={{ width: '100%' }} />
          </Form.Item>
          <Form.Item
            name="sort"
            label={t('Position in lists')}
            className="grow"
            tooltip={t('Smaller numbers come first, here and in the apps of customers.')}
          >
            <InputNumber precision={0} style={{ width: '100%' }} />
          </Form.Item>
        </div>
        <Form.Item name="block_bittorrent" valuePropName="checked" style={{ marginBottom: 6 }}>
          <Checkbox>{t('Block BitTorrent (avoids abuse complaints)')}</Checkbox>
        </Form.Item>
        <Form.Item name="block_private" valuePropName="checked" style={{ marginBottom: 6 }}>
          <Checkbox>{t('Block access to private networks')}</Checkbox>
        </Form.Item>
        <Form.Item
          name="log_connections"
          valuePropName="checked"
          extra={t('Answers complaints about abuse. Changing this restarts Xray once.')}
        >
          <Checkbox>{t('Log which customer connects where')}</Checkbox>
        </Form.Item>
        <Form.Item name="note" label={t('Note')} extra={t('Only visible here.')}>
          <Input.TextArea autoSize={{ minRows: 2, maxRows: 6 }} />
        </Form.Item>
        <Collapse
          ghost
          items={[
            {
              key: 'routing',
              forceRender: true,
              label: t('Own outbounds and routing rules'),
              children: (
                <>
                  <Hint>
                    {t(
                      'In the format of Xray’s configuration. The server tests them before they are saved. What is blocked above stays blocked.',
                    )}
                  </Hint>
                  <Hint>
                    {t(
                      'For customers with an exit IP, only rules that block something count. Rules with IP addresses do not apply to names there, because the exit looks them up.',
                    )}
                  </Hint>
                  <Form.Item name="custom_outbounds" label={t('Outbounds')} rules={[list]}>
                    <Input.TextArea
                      autoSize={{ minRows: 4, maxRows: 16 }}
                      spellCheck={false}
                      placeholder={'[\n  { "tag": "warp", "protocol": "socks", "settings": { … } }\n]'}
                      style={{ fontFamily: 'ui-monospace, Consolas, monospace', fontSize: 13 }}
                    />
                  </Form.Item>
                  <Form.Item name="custom_rules" label={t('Rules')} rules={[list]}>
                    <Input.TextArea
                      autoSize={{ minRows: 4, maxRows: 16 }}
                      spellCheck={false}
                      placeholder={'[\n  { "domain": ["domain:openai.com"], "outboundTag": "warp" }\n]'}
                      style={{ fontFamily: 'ui-monospace, Consolas, monospace', fontSize: 13 }}
                    />
                  </Form.Item>
                </>
              ),
            },
          ]}
        />
      </Form>
    </Sheet>
  )
}

function Logs({ node, onClose }: { node: Node; onClose: () => void }) {
  const [filter, setFilter] = useState('')
  const [follow, setFollow] = useState(true)
  const find = useSettled(filter.trim())
  const logs = useQuery({
    queryKey: ['logs', node.id, find],
    queryFn: () => api.get<string[]>(`nodes/${node.id}/logs${query({ lines: 1000, find })}`),
    placeholderData: keepPreviousData,
    refetchInterval: follow ? 3000 : false,
    gcTime: 0,
  })
  const lines = logs.data ?? []
  return (
    <Drawer
      open
      onClose={onClose}
      size={900}
      title={t('Logs of {name}', { name: node.name })}
      styles={{ wrapper: { maxWidth: '100vw' }, body: { display: 'flex', flexDirection: 'column', gap: 12 } }}
    >
      <div className="row wrap">
        <Input
          allowClear
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
          placeholder={t('Customer, address or other text')}
          aria-label={t('Search')}
          style={{ width: 260 }}
        />
        <Checkbox checked={follow} onChange={(event) => setFollow(event.target.checked)}>
          {t('Refresh every 3 seconds')}
        </Checkbox>
        <span className="grow" />
        <CopyButton text={lines.join('\n')} label={t('Copy')} />
      </div>
      <Hint>
        {node.log_connections
          ? t('The newest entries. The server itself keeps older ones: {command}', {
              command: 'journalctl -u nodepanel-agent',
            })
          : t('Messages of Xray. Which customer connects where is only logged if you turn it on under “Edit”.')}
      </Hint>
      {logs.data ? (
        lines.length > 0 ? (
          <Log lines={lines} height="calc(100vh - 210px)" />
        ) : (
          <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('No lines')} />
        )
      ) : (
        <Waiting error={logs.error} retry={logs.refetch} />
      )}
    </Drawer>
  )
}

const UNINSTALL =
  'systemctl disable --now nodepanel-agent; rm -rf /etc/systemd/system/nodepanel-agent.service /opt/nodepanel-agent /var/lib/nodepanel-agent; systemctl daemon-reload'

function Remove({ node, onClose }: { node: Node; onClose: () => void }) {
  const { modal } = App.useApp()
  const action = useAction()
  return (
    <Modal
      open
      title={t('Delete {name}?', { name: node.name })}
      okText={t('Delete')}
      okButtonProps={{ danger: true }}
      confirmLoading={action.busy}
      onCancel={onClose}
      onOk={async () => {
        let stopped = true
        const done = await action.run(async () => {
          stopped = (await api.delete<{ stopped: boolean }>(`nodes/${node.id}`)).stopped
        }, t('Deleted'))
        if (!done) return
        onClose()
        if (!stopped) {
          modal.warning({
            title: t('{name} may still be running', { name: node.name }),
            width: 560,
            content: (
              <>
                <p>
                  {t(
                    'It could not be told to stop. It will stop by itself once it reaches the panel again; until then customers can go on using it. To be sure, run this on the server as root, or cancel the server:',
                  )}
                </p>
                <div className="code">{UNINSTALL}</div>
                <CopyButton text={UNINSTALL} label={t('Copy')} />
              </>
            ),
          })
        }
      }}
    >
      <p>{t('Its inbounds are deleted too, and customers lose the connection through it.')}</p>
      {node.state === 'offline' && (
        <Alert
          type="warning"
          showIcon
          title={t('The server is offline and cannot be told to stop. You will get a command to run on it.')}
        />
      )}
    </Modal>
  )
}
