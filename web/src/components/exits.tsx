import {
  CheckCircleOutlined,
  CloseCircleOutlined,
  DeleteOutlined,
  ExclamationCircleOutlined,
  LoadingOutlined,
  PlusOutlined,
  QuestionCircleOutlined,
  StopOutlined,
} from '@ant-design/icons'
import { Button, Select, type SelectProps, Tag, Tooltip } from 'antd'
import { type ReactNode, useState } from 'react'
import type { Exit, Line } from '../api'
import { locale } from '../format'
import { t, translateError } from '../i18n'
import { useExits } from './ui'

const countries = new Map<string, string>()

/** The name of a country in the language of the interface. */
export function countryName(code: string): string {
  if (!/^[A-Z]{2}$/.test(code)) return code
  // Asking the browser takes too long to do it for each of thousands of exits.
  const key = `${locale.language}-${code}`
  const name =
    countries.get(key) ??
    new Intl.DisplayNames([locale.language === 'zh' ? 'zh-CN' : 'en'], { type: 'region' }).of(code) ??
    code
  countries.set(key, name)
  return name
}

/** Why an exit does not work, as the first server says that has a problem with it. */
export function exitTrouble(exit: Exit): string | undefined {
  const error = exit.checks.find((c) => c.error !== null)?.error
  return error ? translateError('', error) : undefined
}

/** How long the fastest server takes to get through, in milliseconds. */
export function exitLatency(exit: Exit): number | undefined {
  const times = exit.checks.filter((c) => c.error === null).map((c) => c.latency_ms)
  return times.length > 0 ? Math.min(...times) : undefined
}

/** Whether UDP gets through; undefined while nobody knows. */
export function exitUdp(exit: Exit): boolean | undefined {
  const known = exit.checks.filter((c) => c.udp !== null)
  return known.length > 0 ? known.some((c) => c.udp) : undefined
}

export function ExitState({ exit }: { exit: Exit }) {
  if (exit.checking) {
    return (
      <Tag color="processing" icon={<LoadingOutlined />}>
        {t('Checking …')}
      </Tag>
    )
  }
  const [color, icon, name] = {
    off: ['default', <StopOutlined key="i" />, t('Switched off')],
    unchecked: ['default', <QuestionCircleOutlined key="i" />, t('Not checked yet')],
    works: ['success', <CheckCircleOutlined key="i" />, t('Works')],
    partly: ['warning', <ExclamationCircleOutlined key="i" />, t('Works in part')],
    broken: ['error', <CloseCircleOutlined key="i" />, t('Does not work')],
  }[exit.state] as [string, ReactNode, string]
  const found = exit.checks.map((c) => (
    <div key={c.node_id}>
      {c.node}: {c.error ? translateError('', c.error) : `${c.latency_ms} ms`}
    </div>
  ))
  return (
    <Tooltip title={found.length > 0 && found}>
      <Tag color={color} icon={icon}>
        {name}
      </Tag>
    </Tooltip>
  )
}

/** What finds an exit when someone types into a search field. */
export function matchesExit(exit: Exit, typed: string): boolean {
  const wanted = typed.trim().toLowerCase()
  if (!wanted) return true
  // Many providers have one server for all exits, which only differ in the user name.
  const { title, ip, host, username, note, country, customers } = exit
  const words = [title, ip, host, username, note, country, countryName(country), ...customers.map((c) => c.name)]
  return words.join(' ').toLowerCase().includes(wanted)
}

interface Choice {
  value: number
  label: string
  exit?: Exit
  disabled?: boolean
}

/** One exit of the pool, the free ones first. `0` stands for the server itself, where offered. */
export function ExitSelect(
  props: {
    value?: number
    onChange?: (id: number) => void
    /** Offers the server's own address as well. */
    own?: boolean
    /** Those that cannot be chosen, such as the ones that are chosen elsewhere. */
    taken?: ReadonlySet<number>
  } & Pick<SelectProps, 'id' | 'style' | 'placeholder' | 'size' | 'allowClear'>,
) {
  const { own, taken, value, onChange, ...rest } = props
  // Only one that somebody opens needs all the choices. There can be thousands, and many of these fields.
  const [opened, setOpened] = useState(false)
  const exits = (useExits().data ?? []).filter((e) => opened || e.id === value)
  const choices = (list: Exit[]): Choice[] =>
    list.map((exit) => ({
      value: exit.id,
      label: exit.title,
      exit,
      disabled: exit.id !== value && taken?.has(exit.id),
    }))
  const free = exits.filter((e) => e.customers.length === 0 && e.enabled)
  const used = exits.filter((e) => e.customers.length > 0 && e.enabled)
  const off = exits.filter((e) => !e.enabled && e.id === value)
  const groups = [
    { label: t('Free'), options: choices(free) },
    { label: t('In use'), options: choices(used) },
    { label: t('Switched off'), options: choices(off) },
  ].filter((group) => group.options.length > 0)
  return (
    <Select<number, Choice | { label: string; options: Choice[] }>
      {...rest}
      value={value}
      onChange={(id) => onChange?.(id)}
      onOpenChange={(open) => open && setOpened(true)}
      style={{ width: '100%', ...rest.style }}
      options={[...(own ? [{ value: 0, label: t('The server’s own address') }] : []), ...groups]}
      showSearch={{
        filterOption: (typed, option) => {
          const { exit, label } = option as Choice
          return exit ? matchesExit(exit, typed) : String(label).toLowerCase().includes(typed.toLowerCase())
        },
      }}
      notFoundContent={t('No exit IPs in the pool')}
      optionRender={(option) => {
        const { exit, label } = option.data as Choice
        if (!exit) return label
        const people = exit.customers.map((c) => c.name).join(', ')
        return (
          <div className="row">
            <span className="cut">{label}</span>
            {exit.state === 'broken' && <CloseCircleOutlined style={{ color: 'var(--critical)' }} />}
            <span className="grow cut soft small" style={{ textAlign: 'right' }}>
              {people || countryName(exit.country)}
            </span>
          </div>
        )
      }}
    />
  )
}

/** Where a customer's links lead out. Each exit has links of its own, and those that stay keep theirs. */
export function LinesInput({ value = [], onChange }: { value?: Line[]; onChange?: (lines: Line[]) => void }) {
  const exits = useExits().data ?? []
  const lines = value.length > 0 ? value : [{ slot: 1, exit_id: null }]
  const chosen = lines.flatMap((l) => l.exit_id ?? [])
  const next = exits.find(
    (e) => e.enabled && e.customers.length === 0 && e.state !== 'broken' && !chosen.includes(e.id),
  )
  return (
    <div style={{ display: 'grid', gap: 8 }}>
      {lines.map((line, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: new links have nothing else that tells them apart
        <div key={i} className="row">
          <ExitSelect
            own
            value={line.exit_id ?? 0}
            taken={new Set(chosen)}
            onChange={(id) => onChange?.(lines.map((l, k) => (k === i ? { ...l, exit_id: id || null } : l)))}
          />
          {lines.length > 1 && (
            <Button
              type="text"
              icon={<DeleteOutlined />}
              aria-label={t('Delete')}
              onClick={() => onChange?.(lines.filter((_, k) => k !== i))}
            />
          )}
        </div>
      ))}
      <div>
        <Button
          size="small"
          icon={<PlusOutlined />}
          disabled={exits.length === 0}
          onClick={() => {
            const first = lines[0]
            // The first one takes the place of the server's own address, which nobody asked for.
            if (next && lines.length === 1 && first?.exit_id === null) {
              onChange?.([{ ...first, exit_id: next.id }])
            } else {
              onChange?.([...lines, { slot: null, exit_id: next?.id ?? null }])
            }
          }}
        >
          {t('Add an exit IP')}
        </Button>
      </div>
    </div>
  )
}
