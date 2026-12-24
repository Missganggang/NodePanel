import { CheckCircleOutlined, CloseCircleOutlined } from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import { Alert, Button, Checkbox, DatePicker, Form, Input, Modal, Radio, Select, Space, Steps } from 'antd'
import type { Dayjs } from 'dayjs'
import { useMemo, useState } from 'react'
import { type Exit, type ListedCustomer, type Socks, api } from '../api'
import { AddressList } from '../components/Addresses'
import { NEW_TERMS, type Terms, TermsFields, paymentInput, termsInput } from '../components/Terms'
import {
  ExitSelect,
  ExitState,
  countryName,
  exitLatency,
  exitTrouble,
  exitUdp,
} from '../components/exits'
import { Hint, Paged, Waiting, fromPicker, useAction, useExits, useSettled } from '../components/ui'
import { t } from '../i18n'

/** One line of a list as the panel understands it. */
interface Pasted {
  line: number
  problem?: string
  server?: Socks
  name?: string
  /** Number of the same server in the pool. */
  known?: number | null
  /** The list has it twice. */
  twice?: boolean
}

export function usePasted() {
  const [text, setText] = useState('')
  const settled = useSettled(text)
  const read = useQuery({
    queryKey: ['pasted', settled],
    queryFn: () => api.post<Pasted[]>('exits/parse', { text: settled }),
    enabled: settled.trim() !== '',
    staleTime: Infinity,
    gcTime: 0,
    refetchOnWindowFocus: false,
  })
  const lines = (settled.trim() && read.data) || []
  return {
    text,
    setText,
    lines,
    usable: lines.flatMap(({ server, name = '', twice, known }) => (server && !twice ? [{ server, name, known }] : [])),
    waiting: text !== settled || read.isFetching,
    error: read.error,
  }
}

const problemText = (problem: string): string =>
  ({
    format: t('This is not a SOCKS5 server with address and port'),
    no_password: t('There is a user name but no password'),
    http: t('This is an HTTP proxy. A SOCKS5 server is needed; many providers offer both with the same login.'),
    other_kind: t('This is another kind of proxy. A SOCKS5 server is needed.'),
  })[problem] ?? problem

const EXAMPLE = ['203.0.113.5:1080:user:password', 'user:password@203.0.113.6:1080', 'socks5://user:password@203.0.113.7:1080#Tokyo 7'].join(
  '\n',
)

/** A field for a list of SOCKS5 servers that says at once what it understood. */
export function PasteList({ pasted, rows }: { pasted: ReturnType<typeof usePasted>; rows: number }) {
  const { lines, usable, text, setText, error } = pasted
  const problems = lines.filter((l) => l.problem !== undefined)
  const twice = lines.filter((l) => l.twice).length
  const known = usable.filter((l) => l.known).length
  return (
    <div style={{ marginBottom: 16 }}>
      <Input.TextArea
        autoFocus
        value={text}
        onChange={(event) => setText(event.target.value)}
        autoSize={{ minRows: rows, maxRows: 14 }}
        placeholder={EXAMPLE}
        spellCheck={false}
        aria-label={t('SOCKS5 servers, one per line')}
        style={{ fontFamily: 'ui-monospace, Consolas, monospace', fontSize: 13 }}
      />
      {error && <Alert type="error" showIcon title={error.message} style={{ marginTop: 10 }} />}
      {lines.length > 0 && (
        <div style={{ marginTop: 10 }}>
          {usable.length > 0 && (
            <div>
              <CheckCircleOutlined style={{ color: 'var(--good)' }} />{' '}
              {t('{n} SOCKS5 {n|server|servers} found', { n: usable.length })}
              {usable.length === 1 && usable[0] && (
                <span className="soft">
                  : {usable[0].server.host}:{usable[0].server.port}
                  {usable[0].server.username && `, ${t('User name')} ${usable[0].server.username}`}
                </span>
              )}
              {known > 0 && <span className="soft"> · {t('{n} of them in the pool already', { n: known })}</span>}
              {twice > 0 && <span className="soft"> · {t('{n} listed twice', { n: twice })}</span>}
            </div>
          )}
          {problems.slice(0, 8).map((l) => (
            <div key={l.line}>
              <CloseCircleOutlined style={{ color: 'var(--critical)' }} />{' '}
              {t('Line {n}: {problem}', { n: l.line, problem: problemText(l.problem ?? '') })}
            </div>
          ))}
          {problems.length > 8 && <div className="soft">{t('and {n} more', { n: problems.length - 8 })}</div>}
        </div>
      )}
    </div>
  )
}

/** From a list of SOCKS5 servers to customers with addresses of their own, in three steps. */
export function AddExits(props: {
  /** Exits that are in the pool already: starts with giving them to someone. */
  ids?: number[]
  onClose: () => void
}) {
  const [ids, setIds] = useState(props.ids)
  const [customers, setCustomers] = useState<number[]>()
  const step = customers ? 2 : ids ? 1 : 0
  return (
    <Modal
      open
      width={920}
      title={props.ids ? t('Give exit IPs to customers') : t('Add exit IPs')}
      footer={null}
      mask={{ closable: false }}
      onCancel={props.onClose}
    >
      <Steps
        size="small"
        responsive={false}
        current={step}
        style={{ margin: '18px 0 24px' }}
        items={[{ title: t('Paste') }, { title: t('Check and assign') }, { title: t('Links and QR codes') }]}
      />
      {customers ? (
        <>
          <AddressList ids={customers} />
          <div style={{ textAlign: 'right', marginTop: 16 }}>
            <Button type="primary" onClick={props.onClose}>
              {t('Done')}
            </Button>
          </div>
        </>
      ) : ids ? (
        <Assign ids={ids} onDone={setCustomers} onClose={props.onClose} />
      ) : (
        <Paste onAdded={setIds} />
      )}
    </Modal>
  )
}

/** So many exits the panel takes in one go. */
const MOST = 2000

function Paste({ onAdded }: { onAdded: (ids: number[]) => void }) {
  const pasted = usePasted()
  const action = useAction()
  const [until, setUntil] = useState<Dayjs | null>(null)
  const [note, setNote] = useState('')
  const { usable, waiting } = pasted
  const tooMany = usable.length > MOST
  return (
    <>
      <Hint>
        {t(
          'One SOCKS5 server per line, the way the provider lists them. All usual formats are understood, with or without a login. What follows # becomes the name.',
        )}
      </Hint>
      <PasteList pasted={pasted} rows={6} />
      {tooMany && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 14 }}
          title={t('At most {most} can be added at a time. Add the others afterwards.', { most: MOST })}
        />
      )}
      <div className="row wrap" style={{ alignItems: 'flex-end', gap: 16, marginBottom: 8 }}>
        {/* biome-ignore lint/a11y/noLabelWithoutControl: the field is inside */}
        <label>
          <div style={{ marginBottom: 6 }}>{t('Rented until')}</div>
          <DatePicker value={until} onChange={setUntil} placeholder={t('Not known')} style={{ width: 170 }} />
        </label>
        {/* biome-ignore lint/a11y/noLabelWithoutControl: the field is inside */}
        <label className="grow" style={{ minWidth: 220 }}>
          <div style={{ marginBottom: 6 }}>{t('Note')}</div>
          <Input
            value={note}
            onChange={(event) => setNote(event.target.value)}
            maxLength={200}
            placeholder={t('For example the provider')}
          />
        </label>
      </div>
      <Hint>{t('With an end date you get a message in Telegram three days before.')}</Hint>
      <div style={{ textAlign: 'right' }}>
        <Button
          type="primary"
          disabled={usable.length === 0 || tooMany || waiting}
          loading={action.busy}
          onClick={() =>
            action.run(async () => {
              const { ids } = await api.post<{ ids: number[] }>('exits', {
                servers: usable.map(({ server, name }) => ({ server, name })),
                expires_at: until ? fromPicker(until) : null,
                note,
              })
              onAdded(ids)
            })
          }
        >
          {usable.length > 0 ? t('Add {n} and check', { n: usable.length }) : t('Continue')}
        </Button>
      </div>
    </>
  )
}

type Mode = 'each' | 'one' | 'existing' | 'nobody'

/** Shows how the new exits do and turns them into customers. */
function Assign(props: { ids: number[]; onDone: (customers: number[]) => void; onClose: () => void }) {
  const exits = useExits()
  const [form] = Form.useForm<Terms & { name: string }>()
  const action = useAction(form)
  const [mode, setMode] = useState<Mode>('each')
  const [names, setNames] = useState<Record<number, string>>({})
  const [ticks, setTicks] = useState<Record<number, boolean>>({})
  const [people, setPeople] = useState<Record<number, number>>({})
  const [base, setBase] = useState('')
  const [onlyBroken, setOnlyBroken] = useState(false)
  const known = useQuery({
    queryKey: ['customers', 'names'],
    queryFn: () => api.get<{ items: ListedCustomer[] }>('customers?size=100000&sort=name&desc=false'),
    enabled: mode === 'existing',
  })
  const everyone = useMemo(() => known.data?.items.map((c) => ({ value: c.id, label: c.name })), [known.data])
  if (!exits.data) return <Waiting error={exits.error} retry={exits.refetch} />

  const pool = new Map(exits.data.map((e) => [e.id, e]))
  const rows = props.ids.flatMap((id) => pool.get(id) ?? [])
  // Nobody pays for an address that does not work, or that someone else has already.
  const isChosen = (e: Exit) => ticks[e.id] ?? (e.state !== 'broken' && e.enabled && e.customers.length === 0)
  const chosen = rows.filter(isChosen)
  const proposals = propose(rows)
  const nameOf = (e: Exit) => names[e.id] ?? proposals.get(e.id) ?? ''
  const checking = rows.filter((e) => e.checking).length
  const broken = rows.filter((e) => !e.checking && e.state === 'broken')
  const nobodyLooked = checking === 0 && rows.length > 0 && rows.every((e) => e.state === 'unchecked')
  const nameless = mode === 'each' ? chosen.filter((e) => !e.checking && !nameOf(e).trim()).length : 0
  // Those without a customer simply stay in the pool.
  const [served, unserved] = [chosen.filter((e) => people[e.id]), chosen.filter((e) => !people[e.id])]
  // Customers who can connect but still leave through the address of the server.
  const without = (known.data?.items ?? []).filter(
    (c) => c.exits.length === 0 && (c.status === 'active' || c.status === 'waiting'),
  )
  const ready = {
    each: chosen.length > 0 && nameless === 0 && chosen.every((e) => !e.checking),
    one: chosen.length > 0,
    existing: served.length > 0,
    nobody: true,
  }[mode]

  function fillIn() {
    const given = new Set(Object.values(people))
    const next = without.filter((c) => !given.has(c.id))
    const added = unserved.slice(0, next.length).map((e, i) => [e.id, next[i]?.id])
    setPeople({ ...people, ...Object.fromEntries(added) })
  }

  async function create() {
    if (mode === 'nobody') return props.onClose()
    if (mode === 'existing') {
      const pairs = served.map((e) => ({ exit_id: e.id, customer_id: people[e.id] }))
      const done = await action.run(() => api.post('exits/assign', { pairs }), t('Assigned'))
      if (done) props.onDone([...new Set(pairs.flatMap((p) => p.customer_id ?? []))])
      return
    }
    if (!(await action.fields())) return
    const all = form.getFieldsValue(true) as Terms & { name: string }
    let ids: number[] = []
    const done = await action.run(async () => {
      const reply = await api.post<{ ids: number[] }>('customers', {
        customer: {
          name: mode === 'one' ? all.name : '',
          ...termsInput(all, true),
          ...(mode === 'one' ? { lines: chosen.map((e) => ({ slot: null, exit_id: e.id })) } : {}),
        },
        each: mode === 'each' ? chosen.map((e) => ({ name: nameOf(e).trim(), exit_id: e.id })) : [],
        ...paymentInput(all),
      })
      ids = reply.ids
    }, t('Created'))
    if (done) props.onDone(ids)
  }

  return (
    <>
      {nobodyLooked && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 14 }}
          title={t('No connected server could check them. That happens by itself as soon as a server is there.')}
        />
      )}
      <div className="row wrap" style={{ marginBottom: 6 }}>
        <Checkbox
          checked={chosen.length === rows.length}
          indeterminate={chosen.length > 0 && chosen.length < rows.length}
          onChange={(event) => setTicks(Object.fromEntries(rows.map((e) => [e.id, event.target.checked])))}
        >
          {t('{n} of {total} chosen', { n: chosen.length, total: rows.length })}
        </Checkbox>
        {checking > 0 && <span className="soft">{t('{n} are still being checked …', { n: checking })}</span>}
        {broken.length > 0 && rows.length > 10 && (
          <Checkbox checked={onlyBroken} onChange={(event) => setOnlyBroken(event.target.checked)}>
            {t('Only the {n} that {n|does|do} not work', { n: broken.length })}
          </Checkbox>
        )}
        <span className="grow" />
        {mode === 'existing' && unserved.length > 1 && without.length > 0 && (
          <Button size="small" onClick={fillIn}>
            {t('Fill in customers without an exit IP ({n})', { n: without.length })}
          </Button>
        )}
        {mode === 'each' && chosen.length > 1 && (
          <Space.Compact>
            <Input
              size="small"
              value={base}
              onChange={(event) => setBase(event.target.value)}
              placeholder={t('Common name, such as VIP')}
              aria-label={t('Common name, such as VIP')}
              maxLength={50}
              style={{ width: 200 }}
            />
            <Button
              size="small"
              disabled={!base.trim()}
              onClick={() =>
                setNames({ ...names, ...Object.fromEntries(chosen.map((e, i) => [e.id, `${base.trim()}-${i + 1}`])) })
              }
            >
              {t('Number them')}
            </Button>
          </Space.Compact>
        )}
      </div>
      <Paged rows={onlyBroken && broken.length > 0 ? broken : rows} className="lines exit-lines">
        {(e) => (
          <div key={e.id}>
            <Checkbox
              checked={isChosen(e)}
              aria-label={e.title}
              onChange={(event) => setTicks({ ...ticks, [e.id]: event.target.checked })}
            />
            <span className="what">
              <div className="cut">
                {e.title} {e.country && <span className="soft">{countryName(e.country)}</span>}
              </div>
              <div className="soft small cut numbers">
                {e.host}:{e.port}
              </div>
            </span>
            <span className="state">
              <ExitState exit={e} />
              <div className="soft small">{e.checking ? '' : (exitTrouble(e) ?? facts(e))}</div>
            </span>
            {mode === 'each' && (
              <Input
                className="who"
                value={nameOf(e)}
                disabled={!isChosen(e)}
                status={isChosen(e) && !nameOf(e).trim() && !e.checking ? 'error' : undefined}
                onChange={(event) => setNames({ ...names, [e.id]: event.target.value })}
                aria-label={t('Name of the customer')}
                placeholder={t('Name of the customer')}
                maxLength={64}
              />
            )}
            {mode === 'existing' && (
              <Select
                className="who"
                value={people[e.id]}
                disabled={!isChosen(e)}
                loading={known.isLoading}
                onChange={(id) => setPeople({ ...people, [e.id]: id })}
                aria-label={t('Customer')}
                placeholder={t('Customer')}
                showSearch={{ optionFilterProp: 'label' }}
                options={everyone}
              />
            )}
          </div>
        )}
      </Paged>
      <Radio.Group
        value={mode}
        onChange={(event) => setMode(event.target.value)}
        style={{ display: 'grid', gap: 10, margin: '18px 0' }}
        options={[
          { value: 'each', label: t('A new customer for each exit IP') },
          { value: 'one', label: t('One new customer who gets all of them') },
          { value: 'existing', label: t('Customers who are here already') },
          { value: 'nobody', label: t('Nobody yet: they wait in the pool') },
        ]}
      />
      {mode === 'existing' && (
        <Hint>
          {t(
            'Whoever has no exit IP yet keeps their links and QR codes, which lead out through the new one from now on. Others get additional links.',
          )}
        </Hint>
      )}
      {(mode === 'each' || mode === 'one') && (
        <Form form={form} layout="vertical" initialValues={{ ...NEW_TERMS, lasts: 'days' }} style={{ maxWidth: 560 }}>
          {mode === 'one' && (
            <Form.Item
              name="name"
              label={t('Name of the customer')}
              rules={[{ required: true, whitespace: true, message: t('Enter a name') }]}
            >
              <Input maxLength={64} autoFocus />
            </Form.Item>
          )}
          <TermsFields />
          {mode === 'each' && chosen.length > 1 && (
            <Hint>{t('All of this applies to each of the {n} customers.', { n: chosen.length })}</Hint>
          )}
        </Form>
      )}
      <div className="row wrap" style={{ justifyContent: 'flex-end' }}>
        {/* With several pages, the field that is missing something may be on another one. */}
        {nameless > 0 && (
          <span className="soft">{t('{n} {n|customer has|customers have} no name yet', { n: nameless })}</span>
        )}
        {mode === 'existing' && served.length > 0 && unserved.length > 0 && (
          <span className="soft">
            {t('{n} without a customer {n|stays|stay} in the pool', { n: unserved.length })}
          </span>
        )}
        <Button type="primary" disabled={!ready} loading={action.busy} onClick={create}>
          {mode === 'nobody'
            ? t('Done')
            : mode === 'existing'
              ? t('Assign')
              : t('Create {n} {n|customer|customers}', { n: mode === 'one' ? 1 : chosen.length })}
        </Button>
      </div>
    </>
  )
}

const facts = (e: Exit) => {
  const [latency, udp] = [exitLatency(e), exitUdp(e)]
  const people = e.customers.map((c) => c.name).join(', ')
  return [latency !== undefined && `${latency} ms`, udp === false && t('without UDP'), people && t('used by {names}', { names: people })]
    .filter(Boolean)
    .join(' · ')
}

/** Names for new customers: what the list calls an exit, or else its address. */
function propose(rows: Exit[]): Map<number, string> {
  const wish = (e: Exit) => e.name || e.ip || (e.checking ? '' : e.title)
  const seen = new Map<string, number>()
  const once = new Set<string>()
  const often = new Set<string>()
  for (const name of rows.map(wish)) (once.has(name) ? often : once).add(name)
  return new Map(
    rows.map((e) => {
      const name = wish(e)
      if (!name || !often.has(name)) return [e.id, name]
      const n = (seen.get(name) ?? 0) + 1
      seen.set(name, n)
      return [e.id, `${name}-${n}`]
    }),
  )
}

/** Gives free exits to customers who are here already, the next one to each. */
export function GiveExits({ customers, onClose }: { customers: ListedCustomer[]; onClose: (done: boolean) => void }) {
  const exits = useExits()
  const action = useAction()
  const [country, setCountry] = useState('')
  const [picked, setPicked] = useState<Record<number, number>>({})
  const [done, setDone] = useState(false)
  const ids = customers.map((c) => c.id)
  if (done) {
    return (
      <Modal open width={860} title={t('Links and QR codes')} footer={null} onCancel={() => onClose(true)}>
        <AddressList ids={ids} />
      </Modal>
    )
  }
  const free = (exits.data ?? []).filter((e) => e.enabled && e.customers.length === 0 && e.state !== 'broken')
  const countries = [...new Set(free.map((e) => e.country).filter(Boolean))].sort()
  const chosen = new Set(Object.values(picked))
  const rest = free.filter((e) => (!country || e.country === country) && !chosen.has(e.id)).values()
  const pairs = customers.map((c) => ({ customer: c, exit_id: picked[c.id] ?? rest.next().value?.id }))
  const given = new Set(pairs.flatMap((p) => p.exit_id ?? []))
  return (
    <Modal
      open
      width={680}
      title={t('Give exit IPs to customers')}
      okText={t('Assign')}
      okButtonProps={{ disabled: given.size < customers.length }}
      confirmLoading={action.busy}
      onCancel={() => onClose(false)}
      onOk={async () => {
        const input = pairs.map((p) => ({ customer_id: p.customer.id, exit_id: p.exit_id }))
        if (await action.run(() => api.post('exits/assign', { pairs: input }), t('Assigned'))) setDone(true)
      }}
    >
      <Hint>
        {t(
          'Whoever has no exit IP yet keeps their links and QR codes, which lead out through the new one from now on. Others get additional links.',
        )}
      </Hint>
      <div className="row wrap" style={{ marginBottom: 6 }}>
        <span className="grow">
          {t('{n} {n|exit IP is|exit IPs are} free', { n: free.length })}
          {free.length < customers.length && (
            <span style={{ color: 'var(--critical)' }}> · {t('{n} are needed', { n: customers.length })}</span>
          )}
        </span>
        {countries.length > 1 && (
          <Select
            value={country}
            onChange={setCountry}
            aria-label={t('Country')}
            style={{ width: 170 }}
            options={[
              { value: '', label: t('All countries') },
              ...countries.map((code) => ({ value: code, label: countryName(code) })),
            ]}
          />
        )}
      </div>
      <Paged rows={pairs} className="lines" style={{ maxHeight: '50vh', overflow: 'auto' }}>
        {({ customer: c, exit_id }) => (
          <div key={c.id}>
            <span className="grow">
              <div className="cut">{c.name}</div>
              {c.exits.length > 0 && <div className="cut soft small">{c.exits.join(', ')}</div>}
            </span>
            <ExitSelect
              value={exit_id}
              taken={given}
              onChange={(id) => setPicked({ ...picked, [c.id]: id })}
              placeholder={t('Choose an exit IP')}
              style={{ width: 320, flex: 'none' }}
            />
          </div>
        )}
      </Paged>
    </Modal>
  )
}
