import { DownloadOutlined, UploadOutlined } from '@ant-design/icons'
import { Alert, App, Button, Checkbox, Form, Select } from 'antd'
import { useState } from 'react'
import { useNavigate } from 'react-router'
import { api } from '../../api'
import { Amount, CopyButton, Hint, Panel, Waiting, useAction, useInbounds, useNodes } from '../../components/ui'
import { dateTime } from '../../format'
import { t } from '../../i18n'
import { FileButton, Group, type PanelSettings, useMove, useSave, useSettings } from './shared'

export function Data() {
  const settings = useSettings()
  const s = settings.data
  if (!s) return <Waiting error={settings.error} retry={settings.refetch} />
  return (
    <div className="stack">
      <Backup settings={s} />
      <Group title={t('Automatic backups')} settings={s} initial={{ backups_to_keep: s.backups_to_keep }}>
        <Hint>
          {t('Every night the panel stores a backup in its data directory. Copy them elsewhere from time to time.')}
        </Hint>
        <Form.Item name="backups_to_keep" label={t('How many to keep')}>
          <Amount unit={t('backups')} min={1} max={365} precision={0} />
        </Form.Item>
      </Group>
      <Import settings={s} />
    </div>
  )
}

function Backup({ settings }: { settings: PanelSettings }) {
  const { modal } = App.useApp()
  const action = useAction()
  const move = useMove()
  return (
    <Panel title={t('Backup')}>
      <Hint>
        {t(
          'One file with everything: customers, servers, keys, payments and settings. Keep it safe. Restored on a new machine, the panel goes on as before.',
        )}
      </Hint>
      <div className="row wrap">
        <Button type="primary" icon={<DownloadOutlined />} href="api/backup">
          {t('Download a backup')}
        </Button>
        <FileButton
          accept=".db,.sqlite,.sqlite3"
          loading={action.busy}
          onFile={(file) =>
            modal.confirm({
              title: t('Restore {name}?', { name: file.name }),
              content: t('This replaces everything in this panel. The present data is kept as a file next to it.'),
              okText: t('Restore'),
              okButtonProps: { danger: true },
              onOk: () =>
                action.run(async () => {
                  const { admin_url } = await api.post<{ admin_url: string }>('restore', file)
                  move(settings.admin_url, admin_url)
                }),
            })
          }
        >
          <UploadOutlined /> {t('Restore a backup …')}
        </FileButton>
      </div>
    </Panel>
  )
}

interface Preview {
  id: string
  found: {
    inbounds: { id: number; remark: string; port: number; clients: number; problem: string | null }[]
    customers: number
    /** SOCKS5 servers that customers leave through. */
    exits: number
    /** Time of the latest change or connection. */
    newest: number | null
    sub_port: number | null
    sub_path: string | null
  }
}

interface Outcome {
  inbounds: number
  customers: number
  exits: number
  notes: Record<string, string[]>
}

const STOP_3X_UI = 'sudo systemctl disable --now x-ui'

function problemText(problem: string): string {
  return (
    {
      not_vless: t('not VLESS'),
      not_tcp: t('not TCP'),
      not_reality: t('without REALITY'),
      incomplete: t('incomplete'),
    }[problem] ?? problem
  )
}

function noteText(code: string): string {
  return (
    {
      renamed: t('Got another name, because theirs was taken:'),
      new_uuid: t('Had no usable UUID and got a new one. They need their new subscription link:'),
      skipped: t('Already here. They may use these inbounds as well now, and everything else stays as it was:'),
      plan_without: t(
        'Already here, but their plan does not include these inbounds. Add them to the plan, or they cannot use them:',
      ),
      new_subscription: t('Their subscription id is used by someone else or does not work here. They need their new link:'),
      flow_changed: t('Used other flow settings. They have to update their subscription once:'),
      fingerprint_changed: t(
        'These inbounds had a browser fingerprint that current Xray versions refuse. Their customers have to update their subscription once:',
      ),
      renews_forever: t('Renewed themselves in 3x-ui. Here they never end and only their traffic starts again:'),
      unknown_interval: t('Renewed or reset at an interval that does not exist here. Please check them:'),
      left_out: t('Left out, because they only use inbounds that were not taken over:'),
      inbound_limits: t('These inbounds had an end date or a traffic limit of their own, which does not exist here:'),
      several_exits: t(
        'Left through several exit IPs, one for each inbound. The links they have now all use the first one; their subscription has the others:',
      ),
      other_exit: t(
        'Left through something other than a SOCKS5 server. Here they leave from the server itself, until you give them an exit IP:',
      ),
    }[code] ?? code
  )
}

function Import({ settings }: { settings: PanelSettings }) {
  const nodes = useNodes()
  const inbounds = useInbounds()
  const navigate = useNavigate()
  const action = useAction()
  const adopt = useSave()
  const [preview, setPreview] = useState<Preview>()
  const [chosen, setChosen] = useState<number[]>([])
  const [node, setNode] = useState<number>()
  const [outcome, setOutcome] = useState<Outcome>()
  const target = node ?? nodes.data?.[0]?.id
  const server = nodes.data?.find((n) => n.id === target)
  // Without a running Xray nobody could connect once 3x-ui is off.
  const ready = server?.state === 'online' && server.status?.xray.state === 'running'
  const found = preview?.found
  const ports = found?.inbounds.filter((i) => chosen.includes(i.id)).map((i) => i.port) ?? []
  const there = inbounds.data?.filter((i) => i.node_id === target) ?? []
  // Every server gets an inbound on port 443 when it is added, and 3x-ui mostly brings one, too.
  const replaced = there.filter((i) => i.protocol === 'vless' && ports.includes(i.port))
  const oldAddress = found?.sub_port && found.sub_path && (found.sub_port !== settings.sub_port || found.sub_path !== settings.sub_path)

  return (
    <Panel title={t('Move over from 3x-ui')}>
      <Hint>
        {t(
          'Takes over VLESS + TCP + REALITY inbounds and their customers with keys, UUIDs, limits, used traffic and SOCKS5 exit IPs. Customers do not have to change anything. In 3x-ui, get the file with Backup & Restore → Back Up. A copy of x-ui.db is not enough: the latest changes are in another file.',
        )}
      </Hint>
      {!preview && (
        <FileButton
          accept=".db"
          loading={action.busy}
          onFile={(file) =>
            action.run(async () => {
              const reply = await api.post<Preview>('import/preview', file)
              setPreview(reply)
              setOutcome(undefined)
              setChosen(reply.found.inbounds.filter((i) => !i.problem).map((i) => i.id))
            })
          }
        >
          <UploadOutlined /> {t('Choose the file …')}
        </FileButton>
      )}
      {found && !outcome && (
        <div style={{ maxWidth: 620 }}>
          {found.newest && (
            <Alert
              type={Date.now() / 1000 - found.newest > 3600 ? 'warning' : 'info'}
              showIcon
              style={{ marginBottom: 14 }}
              title={t('The file is from {time}. Whatever happened in 3x-ui after that is missing.', {
                time: dateTime(found.newest),
              })}
            />
          )}
          <p>
            {found.exits > 0 &&
              `${t('{n} SOCKS5 {n|server|servers} found, and who leaves through which one. They become exit IPs.', { n: found.exits })} `}
            {t('{n} {n|customer|customers} found. Choose the inbounds to take over:', { n: found.customers })}
          </p>
          <Checkbox.Group
            value={chosen}
            onChange={setChosen}
            style={{ display: 'grid', gap: 8, marginBottom: 18 }}
            options={found.inbounds.map((i) => ({
              value: i.id,
              disabled: i.problem !== null,
              label: `${i.remark || t('Without name')} · ${t('port {port}', { port: i.port })} · ${t(
                '{n} {n|customer|customers}',
                { n: i.clients },
              )}${i.problem ? ` · ${problemText(i.problem)}` : ''}`,
            }))}
          />
          <div className="row wrap" style={{ marginBottom: 14 }}>
            {t('To the server')}
            <Select
              value={target}
              onChange={setNode}
              style={{ width: 220 }}
              placeholder={t('Add a server first')}
              options={nodes.data?.map((n) => ({ value: n.id, label: n.name }))}
            />
          </div>
          {replaced.length > 0 && (
            <Alert
              type={replaced.some((i) => i.customers > 0) ? 'warning' : 'info'}
              showIcon
              style={{ marginBottom: 14 }}
              title={t(
                'This server already has {n|an inbound on port|inbounds on ports} {ports}. The keys and settings from 3x-ui replace {n|its|their} own.',
                { n: replaced.length, ports: replaced.map((i) => i.port).join(', ') },
              )}
              description={
                replaced.some((i) => i.customers > 0) &&
                t('Customers who already use it have to update their subscription once.')
              }
            />
          )}
          {there.some((i) => i.protocol === 'hysteria2') && (
            <Hint>{t('Customers also get Hysteria2 on this server, as a second entry in their apps.')}</Hint>
          )}
          <Hint>
            {t(
              '3x-ui can keep running until this is done. When the server has another IP address, customers with single links need new ones; subscriptions update themselves.',
            )}
          </Hint>
          <Hint>
            {t(
              'If 3x-ui ran an Xray version before 26.9.9, some customers may have apps that are too old now: they need Xray 25.6.8, mihomo 1.19.10 or sing-box 1.14.5 inside, or later. Have them update first.',
            )}
          </Hint>
          <div className="row">
            <Button
              type="primary"
              loading={action.busy}
              disabled={chosen.length === 0 || !target}
              onClick={() =>
                action.run(async () => {
                  const choice = {
                    id: preview.id,
                    node_id: target,
                    inbound_ids: chosen,
                    replace: replaced.length > 0,
                  }
                  setOutcome(await api.post<Outcome>('import/apply', choice))
                }, t('Taken over'))
              }
            >
              {t('Take over')}
            </Button>
            <Button onClick={() => setPreview(undefined)}>{t('Cancel')}</Button>
          </div>
        </div>
      )}
      {outcome && (
        <div className="stack" style={{ maxWidth: 620 }}>
          <Alert
            type="success"
            showIcon
            title={t('{inbounds} {inbounds|inbound|inbounds} and {customers} {customers|customer|customers} were taken over.', {
              inbounds: outcome.inbounds,
              customers: outcome.customers,
            })}
            description={
              outcome.exits > 0 &&
              t('{n} {n|exit IP was|exit IPs were} added to the pool and given to those who used them before.', {
                n: outcome.exits,
              })
            }
          />
          {Object.entries(outcome.notes).map(([code, names]) => (
            <Alert
              key={code}
              type="info"
              showIcon
              title={noteText(code)}
              description={names.slice(0, 60).join(', ') + (names.length > 60 ? ` … (${names.length})` : '')}
            />
          ))}
          {ready ? (
            <Alert
              type="info"
              showIcon
              title={t('Now switch off 3x-ui')}
              description={
                <>
                  <p style={{ marginTop: 0 }}>
                    {t(
                      'If it runs on “{server}”, it still serves the customers. Run this there, and NodePanel takes over the ports within seconds:',
                      { server: server.name },
                    )}
                  </p>
                  <div className="code">{STOP_3X_UI}</div>
                  <CopyButton text={STOP_3X_UI} label={t('Copy')} />
                </>
              }
            />
          ) : (
            <Alert
              type="warning"
              showIcon
              title={t('Leave 3x-ui running for now')}
              description={t(
                '“{server}” cannot serve customers yet. As soon as Xray runs there, the command that switches off 3x-ui appears here.',
                { server: server?.name ?? '' },
              )}
            />
          )}
          {oldAddress && (
            <Alert
              type="warning"
              showIcon
              title={t('Keep the old subscription links working?')}
              description={
                <>
                  <p style={{ marginTop: 0 }}>
                    {t(
                      'The panel can answer on port {port} and path /{path}/ like 3x-ui did. This only helps if it is reachable at the same domain or IP address, and 3x-ui must be stopped first.',
                      { port: found?.sub_port ?? '', path: found?.sub_path ?? '' },
                    )}
                  </p>
                  <Button
                    loading={adopt.busy}
                    onClick={() =>
                      adopt.save(settings, {
                        sub_port: found?.sub_port ?? 0,
                        sub_path: found?.sub_path ?? settings.sub_path,
                      })
                    }
                  >
                    {t('Yes, take over the address')}
                  </Button>
                </>
              }
            />
          )}
          <div>
            <Button type="primary" onClick={() => navigate('/customers')}>
              {t('Show the customers')}
            </Button>
          </div>
        </div>
      )}
    </Panel>
  )
}
