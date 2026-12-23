import { LineChartOutlined, TableOutlined } from '@ant-design/icons'
import { Button, Tooltip } from 'antd'
import { type KeyboardEvent, type PointerEvent, type ReactNode, useEffect, useRef, useState } from 'react'
import type { UsagePoint } from '../api'
import { UNITS, at, bytes } from '../format'
import { t } from '../i18n'

const LEFT = 62
const RIGHT = 12
const TOP = 10
const BOTTOM = 26
const HEIGHT = 250

/** Round axis values: 1, 2 or 5 times a power of ten, all in the unit that suits the largest one. */
function byteTicks(max: number): { value: number; label: string }[] {
  if (max <= 0) return [{ value: 0, label: '0' }]
  let unit = 0
  while (max / 1024 ** unit >= 1000 && unit < UNITS.length - 1) unit++
  const largest = max / 1024 ** unit
  const power = 10 ** Math.floor(Math.log10(largest / 4))
  const step = power * ([1, 2, 5, 10].find((f) => f * power >= largest / 4) ?? 10)
  return Array.from({ length: Math.ceil(largest / step) + 1 }, (_, i) => ({
    value: i * step * 1024 ** unit,
    label: i === 0 ? '0' : `${Number((i * step).toFixed(2))} ${UNITS[unit]}`,
  }))
}

function useWidth() {
  const ref = useRef<HTMLDivElement>(null)
  const [width, setWidth] = useState(0)
  useEffect(() => {
    if (!ref.current) return
    const observer = new ResizeObserver(([entry]) => entry && setWidth(entry.contentRect.width))
    observer.observe(ref.current)
    return () => observer.disconnect()
  }, [])
  return [ref, width] as const
}

/** Offers every chart as a table too, for exact values and for screen readers. */
function WithTable(props: { title: string; legend?: ReactNode; table: ReactNode; children: ReactNode }) {
  const [table, setTable] = useState(false)
  const label = table ? t('Show as chart') : t('Show as table')
  return (
    <section className="panel">
      <div className="panel-head">
        <h2>{props.title}</h2>
        {!table && props.legend}
        <Tooltip title={label}>
          <Button
            type="text"
            size="small"
            aria-label={label}
            icon={table ? <LineChartOutlined /> : <TableOutlined />}
            onClick={() => setTable(!table)}
          />
        </Tooltip>
      </div>
      {table ? <div className="chart-table">{props.table}</div> : props.children}
    </section>
  )
}

export function TrafficChart(props: { title: string; points: UsagePoint[]; hourly?: boolean; stale?: boolean }) {
  const { points, hourly = false } = props
  const [ref, width] = useWidth()
  const [active, setActive] = useState<number | null>(null)
  const series = [
    { name: t('Download'), color: 'var(--blue)', values: points.map((p) => p.down) },
    { name: t('Upload'), color: 'var(--orange)', values: points.map((p) => p.up) },
  ]
  const ticks = byteTicks(Math.max(0, ...series.flatMap((s) => s.values)))
  const top = ticks.at(-1)?.value || 1
  const plotWidth = Math.max(width - LEFT - RIGHT, 1)
  const plotHeight = HEIGHT - TOP - BOTTOM
  const x = (i: number) => LEFT + (points.length < 2 ? 0 : (i / (points.length - 1)) * plotWidth)
  const y = (value: number) => TOP + plotHeight * (1 - value / top)
  // The newest day or hour is not over yet. Drawn like the others, it would look like a collapse.
  const last = points.length - 1
  const long = (time: number, i: number) =>
    at(time).format(hourly ? 'MM-DD HH:mm' : 'YYYY-MM-DD') + (i === last ? ` ${t('(so far)')}` : '')
  const short = (time: number) => at(time).format(hourly ? 'HH:mm' : 'MM-DD')
  // Labels every so many points, counted from the newest one.
  const every = Math.max(1, Math.ceil(points.length / Math.max(2, Math.floor(plotWidth / 76))))

  const follow = (event: PointerEvent<SVGSVGElement>) => {
    const left = event.clientX - event.currentTarget.getBoundingClientRect().left
    const index = Math.round(((left - LEFT) / plotWidth) * (points.length - 1))
    setActive(Math.min(points.length - 1, Math.max(0, index)))
  }
  const step = (event: KeyboardEvent) => {
    const move = { ArrowLeft: -1, ArrowRight: 1 }[event.key]
    if (!move) return
    event.preventDefault()
    setActive((i) => Math.min(points.length - 1, Math.max(0, (i ?? points.length) + move)))
  }
  const shown = active === null ? undefined : points[active]
  const line = (values: number[]) => values.map((v, i) => `${x(i).toFixed(1)},${y(v).toFixed(1)}`)

  return (
    <WithTable
      title={props.title}
      legend={
        <div className="legend">
          {series.map((s) => (
            <span key={s.name}>
              <i className="key" style={{ background: s.color }} />
              {s.name}
            </span>
          ))}
        </div>
      }
      table={
        <table>
          <thead>
            <tr>
              <th>{hourly ? t('Hour') : t('Day')}</th>
              {series.map((s) => (
                <th key={s.name}>{s.name}</th>
              ))}
              <th>{t('Total')}</th>
            </tr>
          </thead>
          <tbody>
            {points.toReversed().map((p, i) => (
              <tr key={p.at}>
                <td>{long(p.at, last - i)}</td>
                <td>{bytes(p.down)}</td>
                <td>{bytes(p.up)}</td>
                <td>{bytes(p.down + p.up)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      }
    >
      <div ref={ref} className={props.stale ? 'chart stale' : 'chart'} style={{ minHeight: HEIGHT }}>
        {width > 0 && points.length > 0 && (
          <svg
            height={HEIGHT}
            viewBox={`0 0 ${width} ${HEIGHT}`}
            role="img"
            aria-label={`${props.title}. ${t('Arrow keys show single values.')}`}
            tabIndex={0}
            onPointerMove={follow}
            onPointerDown={follow}
            onPointerLeave={() => setActive(null)}
            onKeyDown={step}
            onBlur={() => setActive(null)}
          >
            {ticks.map((tick) => (
              <g key={tick.value}>
                <line
                  x1={LEFT}
                  x2={width - RIGHT}
                  y1={y(tick.value)}
                  y2={y(tick.value)}
                  stroke={tick.value === 0 ? 'var(--axis)' : 'var(--line)'}
                />
                <text x={LEFT - 10} y={y(tick.value)} textAnchor="end" dominantBaseline="middle">
                  {tick.label}
                </text>
              </g>
            ))}
            {points.map(
              (p, i) =>
                (last - i) % every === 0 && (
                  <text
                    key={p.at}
                    x={x(i)}
                    y={HEIGHT - 6}
                    textAnchor={i === last && last > 0 ? 'end' : 'middle'}
                  >
                    {short(p.at)}
                  </text>
                ),
            )}
            {series.map((s) => {
              const corners = line(s.values)
              return [
                { from: 0, to: last - 1, strength: 1 },
                { from: Math.max(0, last - 1), to: last, strength: 0.3 },
              ]
                .filter((part) => part.to > part.from)
                .map((part) => {
                  const piece = corners.slice(part.from, part.to + 1)
                  return (
                    <g key={s.name + part.from} opacity={part.strength}>
                      <polygon
                        points={[`${x(part.from)},${y(0)}`, ...piece, `${x(part.to)},${y(0)}`].join(' ')}
                        fill={s.color}
                        opacity={0.1}
                      />
                      <polyline
                        points={piece.join(' ')}
                        fill="none"
                        stroke={s.color}
                        strokeWidth={2}
                        strokeLinejoin="round"
                        strokeLinecap="round"
                      />
                    </g>
                  )
                })
            })}
            {active !== null && shown && (
              <g>
                <line x1={x(active)} x2={x(active)} y1={TOP} y2={y(0)} stroke="var(--axis)" />
                {series.map((s) => (
                  <circle
                    key={s.name}
                    cx={x(active)}
                    cy={y(s.values[active] ?? 0)}
                    r={5}
                    fill={s.color}
                    stroke="var(--surface)"
                    strokeWidth={2}
                  />
                ))}
              </g>
            )}
          </svg>
        )}
        {active !== null && shown && (
          <div
            className="tip"
            style={x(active) > width / 2 ? { right: width - x(active) + 12 } : { left: x(active) + 12 }}
          >
            <div className="soft">{long(shown.at, active)}</div>
            {series.map((s) => (
              <div key={s.name}>
                <i className="key" style={{ background: s.color }} />
                <b>{bytes(s.values[active] ?? 0)}</b> <span className="soft">{s.name}</span>
              </div>
            ))}
          </div>
        )}
      </div>
    </WithTable>
  )
}

/** Amounts per month. Only the highest and the newest carry their number; the rest show it on hover. */
export function MonthColumns(props: {
  title: string
  months: { month: string; value: number; note: string }[]
  format: (value: number) => string
}) {
  const { months, format } = props
  const values = months.map((m) => m.value)
  const max = Math.max(...values, 1)
  const labelled = new Set([values.indexOf(Math.max(...values)), values.length - 1])
  return (
    <WithTable
      title={props.title}
      table={
        <table>
          <thead>
            <tr>
              <th>{t('Month')}</th>
              <th>{t('Amount')}</th>
            </tr>
          </thead>
          <tbody>
            {months.toReversed().map((m) => (
              <tr key={m.month}>
                <td>{m.month}</td>
                <td>{format(m.value)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      }
    >
      <div className="columns">
        {months.map((m, i) => (
          <Tooltip
            key={m.month}
            title={
              <>
                <b>{format(m.value)}</b>
                <br />
                {m.month} · {m.note}
              </>
            }
          >
            <button type="button" className="column" aria-label={`${m.month}: ${format(m.value)}`}>
              {labelled.has(i) && m.value !== 0 && <span className="nowrap">{format(m.value)}</span>}
              <i style={{ height: `${Math.max(0, m.value / max) * 82}%` }} />
            </button>
          </Tooltip>
        ))}
      </div>
      <div className="column-names">
        {months.map((m) => (
          <span key={m.month}>{m.month.slice(5)}</span>
        ))}
      </div>
    </WithTable>
  )
}

/** Ranked amounts; every bar carries its own number. */
export function Bars(props: { rows: { key: number; name: string; value: number; onClick: () => void }[] }) {
  const max = Math.max(...props.rows.map((r) => r.value), 1)
  return (
    <div className="bars">
      {props.rows.map((row) => (
        <div key={row.key} style={{ display: 'contents' }}>
          <button type="button" className="link cut" onClick={row.onClick} title={row.name}>
            {row.name}
          </button>
          <div className="bar">
            <i style={{ width: `calc((100% - 84px) * ${row.value / max})` }} />
            <span className="small numbers nowrap">{bytes(row.value)}</span>
          </div>
        </div>
      ))}
    </div>
  )
}
