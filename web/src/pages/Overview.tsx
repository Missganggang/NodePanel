import { ArrowDownOutlined, ArrowUpOutlined } from '@ant-design/icons'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { Button, Select } from 'antd'
import { type ReactNode, useState } from 'react'
import { Link, useNavigate } from 'react-router'
import { type Customer, type Status, type Traffic, type UsagePoint, api, query } from '../api'
import { Bars, TrafficChart } from '../components/charts'
import { Ends, Meter, NodeState, Page, Panel, Waiting, useExitFigures, useNodes } from '../components/ui'
import { bytes, money } from '../format'
import { t } from '../i18n'
import { RenewModal } from './Renew'

interface Figures {
  customers: Partial<Record<Status, number>>
  online: number
  today: Traffic
  yesterday: Traffic
  last_30_days: Traffic
  income_30_days: number
  income_before: number
  ending_soon: Customer[]
  top_week: { id: number; name: string; bytes: number }[]
}

function Tile(props: { label: string; value: ReactNode; note?: ReactNode; to: string }) {
  return (
    <Link to={props.to} className="tile" style={{ color: 'inherit', textDecoration: 'none' }}>
      <div className="tile-label">{props.label}</div>
      <div className="tile-value">{props.value}</div>
      <div className="tile-note">{props.note}</div>
    </Link>
  )
}

const sum = (traffic: Traffic) => traffic.up + traffic.down

/** Difference to the period before; without one there is nothing to compare. */
function Change({ now, before }: { now: number; before: number }) {
  if (before <= 0) return <>{t('No payments in the 30 days before')}</>
  const percent = Math.round(((now - before) / before) * 100)
  return (
    <>
      {percent >= 0 ? <ArrowUpOutlined /> : <ArrowDownOutlined />}{' '}
      {t('{n}% against the 30 days before', { n: Math.abs(percent) })}
    </>
  )
}

export function Overview() {
  const navigate = useNavigate()
  const [days, setDays] = useState(30)
  const [node, setNode] = useState<number>()
  const [renewing, setRenewing] = useState<Customer>()
  const nodes = useNodes()
  const overview = useQuery({
    queryKey: ['overview'],
    queryFn: () => api.get<Figures>('overview'),
    refetchInterval: 10_000,
  })
  const usage = useQuery({
    queryKey: ['usage', days, node],
    queryFn: () => api.get<{ hourly: boolean; points: UsagePoint[] }>(`usage${query({ days, node_id: node })}`),
    placeholderData: keepPreviousData,
    refetchInterval: 60_000,
  })
  const exits = useExitFigures().data
  const figures = overview.data
  if (!figures) {
    return (
      <Page title={t('Overview')}>
        <Waiting error={overview.error} retry={overview.refetch} />
      </Page>
    )
  }
  const total = Object.values(figures.customers).reduce((a, b) => a + b, 0)
  const active = (figures.customers.active ?? 0) + (figures.customers.waiting ?? 0)
  const ready = (nodes.data ?? []).filter((n) => n.enabled)
  const up = ready.filter((n) => n.state === 'online').length

  return (
    <Page title={t('Overview')}>
      <div className="stack">
        <div className="tiles">
          <Tile
            to="/customers?status=online"
            label={t('Customers online')}
            value={figures.online}
            note={t('{active} of {total} may connect', { active, total })}
          />
          <Tile
            to="/servers"
            label={t('Servers online')}
            value={`${up} / ${ready.length}`}
            note={up < ready.length ? t('Not all are connected') : ready.length > 0 && t('All are connected')}
          />
          {!!exits?.total && (
            <Tile
              to="/exits"
              label={t('Free exit IPs')}
              value={`${exits.free} / ${exits.total}`}
              note={exits.trouble > 0 ? t('{n} in use {n|has|have} a problem', { n: exits.trouble }) : t('Those in use work')}
            />
          )}
          <Tile
            to="/"
            label={t('Traffic today')}
            value={bytes(sum(figures.today))}
            note={t('Yesterday: {amount}', { amount: bytes(sum(figures.yesterday)) })}
          />
          <Tile
            to="/"
            label={t('Traffic in 30 days')}
            value={bytes(sum(figures.last_30_days))}
            note={t('Download {down}, upload {up}', {
              down: bytes(figures.last_30_days.down),
              up: bytes(figures.last_30_days.up),
            })}
          />
          <Tile
            to="/payments"
            label={t('Income in 30 days')}
            value={money(figures.income_30_days)}
            note={<Change now={figures.income_30_days} before={figures.income_before} />}
          />
        </div>

        <div className="row wrap">
          <Select
            value={days}
            onChange={setDays}
            aria-label={t('Period')}
            style={{ width: 160 }}
            options={[
              { value: 1, label: t('Last 24 hours') },
              { value: 7, label: t('Last 7 days') },
              { value: 30, label: t('Last 30 days') },
              { value: 90, label: t('Last 90 days') },
            ]}
          />
          <Select
            value={node ?? 0}
            onChange={(id) => setNode(id || undefined)}
            aria-label={t('Server')}
            style={{ width: 200 }}
            options={[
              { value: 0, label: t('All servers') },
              ...(nodes.data ?? []).map((n) => ({ value: n.id, label: n.name })),
            ]}
          />
        </div>
        <TrafficChart
          title={t('Traffic')}
          points={usage.data?.points ?? []}
          hourly={usage.data?.hourly}
          stale={usage.isPlaceholderData}
        />

        <div className="halves">
          <Panel title={t('Ending in the next 7 days')}>
            {figures.ending_soon.length === 0 && <div className="soft">{t('Nobody')}</div>}
            <div className="lines">
              {figures.ending_soon.map((c) => (
                <div key={c.id}>
                  <button type="button" className="link grow cut" onClick={() => navigate(`/customers?open=${c.id}`)}>
                    {c.name}
                  </button>
                  <Ends customer={c} />
                  <Button size="small" onClick={() => setRenewing(c)}>
                    {t('Renew')}
                  </Button>
                </div>
              ))}
            </div>
          </Panel>
          <Panel title={t('Most traffic in the last 7 days')}>
            {figures.top_week.length === 0 && <div className="soft">{t('No traffic yet')}</div>}
            <Bars
              rows={figures.top_week.map((c) => ({
                key: c.id,
                name: c.name,
                value: c.bytes,
                onClick: () => navigate(`/customers?open=${c.id}`),
              }))}
            />
          </Panel>
        </div>

        {ready.length > 0 && (
          <Panel title={t('Servers')}>
            <div className="lines">
              {ready.map((n) => {
                const system = n.state === 'online' ? n.status?.system : undefined
                return (
                  <div key={n.id} className="server-line">
                    <Link to="/servers" className="name link cut" style={{ textDecoration: 'none' }}>
                      {n.name}
                    </Link>
                    {system && (
                      <>
                        <Load className="cpu" name={t('Processor')} value={system.cpu_percent} max={100} />
                        <Load className="memory" name={t('Memory')} value={system.mem_used} max={system.mem_total} />
                      </>
                    )}
                    <span className="traffic numbers nowrap soft">
                      {t('Today: {amount}', { amount: bytes(n.traffic_today) })}
                    </span>
                    <span className="state">
                      <NodeState node={n} />
                    </span>
                  </div>
                )
              })}
            </div>
          </Panel>
        )}
      </div>
      {renewing && <RenewModal customers={[renewing]} onClose={() => setRenewing(undefined)} />}
    </Page>
  )
}

function Load(props: { name: string; value: number; max: number; className: string }) {
  const percent = props.max > 0 ? Math.round((props.value / props.max) * 100) : 0
  return (
    <div className={`${props.className} small`}>
      <div className="row" style={{ justifyContent: 'space-between', marginBottom: 3 }}>
        <span className="soft">{props.name}</span>
        <span className="numbers">{percent}%</span>
      </div>
      <Meter value={props.value} max={props.max} />
    </div>
  )
}
