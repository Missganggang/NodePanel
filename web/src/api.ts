import { translateError } from './i18n'

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message)
  }
}

/** Set by the app: called when the session has ended. */
export const session = { onEnd: () => {} }

async function send(method: string, path: string, body?: unknown): Promise<Response> {
  const raw = body instanceof Blob
  let reply: Response
  try {
    reply = await fetch(`api/${path}`, {
      method,
      headers: {
        // Browsers never let other websites add this, so it proves the request comes from here.
        'x-nodepanel': '1',
        ...(body !== undefined && !raw ? { 'content-type': 'application/json' } : {}),
      },
      body: raw ? body : body === undefined ? undefined : JSON.stringify(body),
    })
  } catch {
    throw new ApiError(0, 'unreachable', translateError('unreachable', 'The panel cannot be reached'))
  }
  if (reply.ok) return reply
  const { code = '', message = reply.statusText } = await reply.json().catch(() => ({}))
  if (reply.status === 401 && code === 'signed_out') session.onEnd()
  throw new ApiError(reply.status, code, translateError(code, message))
}

async function json<T>(method: string, path: string, body?: unknown): Promise<T> {
  const reply = await send(method, path, body)
  return reply.status === 204 ? (undefined as T) : reply.json()
}

export const api = {
  get: <T>(path: string) => json<T>('GET', path),
  post: <T = void>(path: string, body?: unknown) => json<T>('POST', path, body),
  put: <T = void>(path: string, body?: unknown) => json<T>('PUT', path, body),
  delete: <T = void>(path: string, body?: unknown) => json<T>('DELETE', path, body),
  /** Saves the reply as a file. For questions that are too long for a link. */
  download: async (path: string, body: unknown, name: string) => {
    const reply = await send('POST', path, body)
    const url = URL.createObjectURL(await reply.blob())
    Object.assign(document.createElement('a'), { href: url, download: name }).click()
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
  },
}

export function query(params: Record<string, string | number | boolean | null | undefined>): string {
  const search = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') search.set(key, String(value))
  }
  const text = search.toString()
  return text ? `?${text}` : ''
}

export interface Me {
  name: string
  two_factor: boolean
  version: string
  brand: string
  language: string
  currency: string
  utc_offset_minutes: number
  /** What counts for everyone without a rule of their own. */
  count_mode: CountMode
  sub_url: string
  telegram: string | null
}

export interface Traffic {
  up: number
  down: number
}

export interface UsagePoint extends Traffic {
  at: number
}

export type Status = 'active' | 'waiting' | 'expired' | 'depleted' | 'disabled'
export type ResetPeriod = 'never' | 'daily' | 'weekly' | 'monthly'
/** Which traffic counts, seen from the customer: `down` is what they receive. */
export type CountMode = 'both' | 'down' | 'up'
export type Protocol = 'vless' | 'hysteria2'

export interface Customer {
  id: number
  name: string
  uuid: string
  sub_token: string
  status: Status
  enabled: boolean
  quota_bytes: number
  used_bytes: number
  /** None means as in the settings. */
  count_mode: CountMode | null
  total_up: number
  total_down: number
  expires_at: number | null
  start_days: number | null
  reset_period: ResetPeriod
  next_reset_at: number | null
  ip_limit: number
  plan_id: number | null
  plan_name: string | null
  access: 'all' | 'plan' | 'custom'
  group_name: string
  contact: string
  note: string
  telegram_id: number | null
  online_at: number | null
  created_at: number
  devices: number
  refused: number
}

/** What the list of customers knows on top of that. */
export interface ListedCustomer extends Customer {
  /** What their exits are called. */
  exits: string[]
}

export interface Link {
  name: string
  node_id: number
  inbound_id: number
  protocol: Protocol
  /** Number of the link among those the customer has on the same inbound. */
  slot: number
  exit_id: number | null
  host: string
  port: number
  url: string
}

/** Everything to hand to a customer. */
export interface Addresses {
  id: number
  name: string
  sub_url: string
  links: Link[]
}

/** One of a customer's ways out: an exit, or the server itself. New ones have no number yet. */
export interface Line {
  slot: number | null
  exit_id: number | null
}

export interface Device {
  ip: string
  node_id: number
  since: number
}

export interface CustomerDetail extends Customer {
  sub_url: string
  inbound_ids: number[]
  /** Empty for the usual single one that leaves from the server itself. */
  lines: Line[]
  links: Link[]
  usage: UsagePoint[]
  active_devices: Device[]
  refused_devices: Device[]
  addresses: { ip: string; node: string | null; first_at: number; last_at: number }[]
  payments: { id: number; plan_name: string; amount_cents: number; note: string; created_at: number }[]
}

export interface Plan {
  id: number
  name: string
  price_cents: number
  quota_bytes: number
  duration_days: number
  reset_period: ResetPeriod
  count_mode: CountMode | null
  ip_limit: number
  all_inbounds: boolean
  inbound_ids: number[]
  enabled: boolean
  note: string
  customers: number
}

/** Where the domain of a server leads. */
export type Place =
  | { state: 'here' | 'previous' | 'cloudflare' | 'nowhere' | 'unknown' }
  | { state: 'elsewhere' | 'open'; ips: string[] }

export interface Node {
  id: number
  name: string
  address: string
  /** Where customers connect; empty while unknown. */
  host: string
  /** The address its domain has to lead to; empty while unknown. */
  ip: string
  place: Place | null
  /** The machine that was this server before and still serves customers. */
  previous: { ip: string; until: number; seen_at: number | null } | null
  enabled: boolean
  sort: number
  traffic_rate: number
  block_private: boolean
  block_bittorrent: boolean
  log_connections: boolean
  custom_outbounds: unknown[]
  custom_rules: unknown[]
  note: string
  state: 'new' | 'online' | 'offline'
  seen_at: number | null
  inbounds: number
  traffic_today: number
  traffic_month: number
  status: {
    system: {
      cpu_percent: number
      cpu_cores: number
      load1: number
      mem_used: number
      mem_total: number
      disk_used: number
      disk_total: number
      net_rx_rate: number
      net_tx_rate: number
      uptime_secs: number
    }
    xray: {
      state: 'stopped' | 'running' | 'error'
      version: string
      uptime_secs: number
      error: string | null
      installing: { version: string; error: string | null } | null
      inbound_errors: { tag: string; error: string }[]
    }
    agent: { version: string; os: string; arch: string; hostname: string }
  } | null
}

export interface Inbound {
  id: number
  node_id: number
  node_name: string
  protocol: Protocol
  remark: string
  enabled: boolean
  listen: string
  port: number
  dest: string
  server_names: string[]
  private_key: string
  public_key: string
  short_ids: string[]
  fingerprint: string
  flow: string
  obfs: string
  public_host: string
  public_port: number | null
  up: number
  down: number
  customers: number
  discouraged: boolean
}

/** How to reach a SOCKS5 server. */
export interface Socks {
  host: string
  port: number
  username: string
  password: string
}

export interface Exit extends Socks {
  id: number
  /** What the admin calls it; empty for the title it has by itself. */
  name: string
  title: string
  enabled: boolean
  expires_at: number | null
  note: string
  /** The address websites see, and its country as two letters. */
  ip: string
  country: string
  up: number
  down: number
  created_at: number
  /** `partly`: some servers get through, others do not. */
  state: 'off' | 'unchecked' | 'works' | 'partly' | 'broken'
  checks: {
    node_id: number
    node: string
    checked_at: number
    error: string | null
    latency_ms: number
    udp: boolean | null
  }[]
  checking: boolean
  customers: { id: number; name: string }[]
}

export interface TargetCheck {
  host: string
  suitable: boolean
  tls13: boolean
  x25519: boolean
  http2: boolean
  certificate_names: string[]
  latency_ms: number
  error: string | null
  discouraged: boolean
  from_panel?: boolean
}
