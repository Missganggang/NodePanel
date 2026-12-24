import { CheckCircleOutlined, CloseCircleOutlined, WarningOutlined } from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import { Alert, Button, Form, Input, Modal, Space } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { type TargetCheck, api } from '../api'
import { t } from '../i18n'
import { countryName } from './exits'
import { Discouraged, Hint, Waiting, useAction } from './ui'

export const DEFAULT_DEST = 'www.apple.com'

/** What Xray-core itself warns about when it starts. */
export function watched(dest: string | undefined): boolean {
  const host = (dest?.trim() || DEFAULT_DEST).toLowerCase().replace(/:\d+$/, '')
  return /apple|icloud|microsoft/.test(host) || /\.(ru|ir|cn)$/.test(host)
}

const checkTarget = (nodeId: number, dest: string) =>
  api.post<TargetCheck>(`nodes/${nodeId}/check-target`, { dest })

function DestInput(props: {
  id?: string
  value?: string
  onChange?: (value: string) => void
  onCheck: () => void
  busy: boolean
}) {
  return (
    <Space.Compact block>
      <Input
        id={props.id}
        value={props.value}
        onChange={(event) => props.onChange?.(event.target.value)}
        placeholder={DEFAULT_DEST}
        spellCheck={false}
      />
      <Button loading={props.busy} onClick={props.onCheck}>
        {t('Test')}
      </Button>
    </Space.Compact>
  )
}

/** The REALITY destination with its test and Xray's own warnings. Expects `dest` and `port` in the form. */
export function DestinationField({ nodeId }: { nodeId: number }) {
  const form = Form.useFormInstance()
  const dest = Form.useWatch('dest', form) as string | undefined
  const port = Form.useWatch('port', form) as number | undefined
  const [result, setResult] = useState<TargetCheck>()
  const [choosing, setChoosing] = useState(false)
  const action = useAction()
  const name = dest?.trim() || DEFAULT_DEST
  const current = result && result.host.replace(/:443$/, '') === name.replace(/:443$/, '') ? result : undefined

  return (
    <>
      <Form.Item
        name="dest"
        label={t('Destination site')}
        tooltip={t(
          'Whoever probes the server sees this site. Good choices are large foreign sites near the server that are not blocked and not behind a CDN.',
        )}
        extra={
          <>
            {t('Empty means {name}.', { name: DEFAULT_DEST })}{' '}
            {!watched(dest) && (
              <Button type="link" size="small" style={{ padding: 0 }} onClick={() => setChoosing(true)}>
                {t('Show recommended sites')}
              </Button>
            )}
          </>
        }
      >
        <DestInput
          busy={action.busy}
          onCheck={() => action.run(async () => setResult(await checkTarget(nodeId, name)))}
        />
      </Form.Item>
      {current && <CheckResult result={current} />}
      <Discouraged apple={watched(dest)} port={!!port && port !== 443} onChoose={() => setChoosing(true)} />
      {choosing && (
        <Recommended
          nodeId={nodeId}
          onClose={(host, found) => {
            setChoosing(false)
            if (host) form.setFieldValue('dest', host)
            if (found) setResult(found)
          }}
        />
      )}
    </>
  )
}

const regionName = (region: string): string =>
  region === 'world' ? t('Worldwide') : region === 'eu' ? t('Europe') : countryName(region.toUpperCase())

/** Sites that suit most servers. How well one of them does is up to the server, so it tests them. */
function Recommended(props: { nodeId: number; onClose: (host?: string, found?: TargetCheck) => void }) {
  const { nodeId, onClose } = props
  const sites = useQuery({
    queryKey: ['targets'],
    queryFn: () => api.get<{ recommended: { host: string; region: string }[] }>('targets'),
    staleTime: Infinity,
  })
  const [results, setResults] = useState<Record<string, TargetCheck>>({})
  const [busy, setBusy] = useState(false)
  const closed = useRef(false)
  useEffect(() => {
    closed.current = false
    return () => {
      closed.current = true
    }
  }, [])
  const list = sites.data?.recommended ?? []

  async function testAll() {
    setBusy(true)
    const waiting = list.map((site) => site.host)
    async function work() {
      for (let host = waiting.shift(); host && !closed.current; host = waiting.shift()) {
        const site = host
        const found = await checkTarget(nodeId, site).catch(
          (e: Error): TargetCheck => ({
            host: site,
            suitable: false,
            tls13: false,
            x25519: false,
            http2: false,
            certificate_names: [],
            latency_ms: 0,
            error: e.message,
            discouraged: false,
          }),
        )
        setResults((before) => ({ ...before, [site]: found }))
      }
    }
    await Promise.all([work(), work(), work(), work()])
    setBusy(false)
  }

  // The best ones first, as soon as the server has tried them.
  const rank = (host: string) => {
    const found = results[host]
    return found ? (found.suitable ? found.latency_ms : 1e9) : 1e8
  }
  const sorted = [...list].sort((a, b) => rank(a.host) - rank(b.host))
  const fromPanel = Object.values(results).some((r) => r.from_panel)
  return (
    <Modal open width={600} title={t('Recommended sites')} footer={null} onCancel={() => onClose()}>
      {!sites.data && <Waiting error={sites.error} retry={sites.refetch} />}
      <Hint>
        {t(
          'Large sites that meet everything REALITY needs. The best one is at home where your server is and answers it quickly. A site that few others use as a disguise stands out less than the default.',
        )}
      </Hint>
      <Button type="primary" loading={busy} onClick={testAll}>
        {nodeId ? t('Test all from the server') : t('Test all')}
      </Button>
      {fromPanel && (
        <div className="soft small" style={{ marginTop: 8 }}>
          {t('Tested from the panel, because the server is not connected yet. Test again from the server later.')}
        </div>
      )}
      <div className="lines" style={{ marginTop: 10, maxHeight: '55vh', overflow: 'auto' }}>
        {sorted.map(({ host, region }) => {
          const found = results[host]
          return (
            <div key={host}>
              <span className="grow cut">
                {host} <span className="soft small">{regionName(region)}</span>
              </span>
              {found &&
                (found.suitable ? (
                  <span className="nowrap numbers">
                    <CheckCircleOutlined style={{ color: 'var(--good)' }} /> {found.latency_ms} ms
                  </span>
                ) : (
                  <span className="soft small" title={found.error ?? undefined}>
                    <CloseCircleOutlined style={{ color: 'var(--critical)' }} /> {t('Not from here')}
                  </span>
                ))}
              <Button size="small" onClick={() => onClose(host, found)}>
                {t('Use')}
              </Button>
            </div>
          )
        })}
      </div>
    </Modal>
  )
}

function CheckResult({ result }: { result: TargetCheck }) {
  const points: [boolean, string][] = [
    [result.tls13, 'TLS 1.3'],
    [result.x25519, 'X25519'],
    [result.http2, 'HTTP/2'],
  ]
  return (
    <Alert
      type={result.suitable ? 'success' : 'error'}
      showIcon
      icon={result.suitable ? undefined : <WarningOutlined />}
      style={{ marginBottom: 16 }}
      title={
        result.error
          ? t('This site cannot be used: {error}', { error: result.error })
          : result.suitable
            ? t('Works as a destination. Answers in {n} ms.', { n: result.latency_ms })
            : t('This site lacks something REALITY needs')
      }
      description={
        <>
          {!result.error && (
            <div className="row wrap">
              {points.map(([ok, name]) => (
                <span key={name}>
                  {ok ? <CheckCircleOutlined /> : <CloseCircleOutlined />} {name}
                </span>
              ))}
            </div>
          )}
          {result.from_panel && (
            <div className="soft small">
              {t('Tested from the panel, because the server is not connected yet. Test again from the server later.')}
            </div>
          )}
        </>
      }
    />
  )
}
