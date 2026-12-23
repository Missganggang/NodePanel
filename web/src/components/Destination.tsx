import { CheckCircleOutlined, CloseCircleOutlined, WarningOutlined } from '@ant-design/icons'
import { Alert, Button, Form, Input, Space } from 'antd'
import { useState } from 'react'
import { type TargetCheck, api } from '../api'
import { t } from '../i18n'
import { Discouraged, useAction } from './ui'

export const DEFAULT_DEST = 'www.apple.com'

/** What Xray-core itself warns about when it starts. */
export function watched(dest: string | undefined): boolean {
  const host = (dest?.trim() || DEFAULT_DEST).toLowerCase().replace(/:\d+$/, '')
  return /apple|icloud|microsoft/.test(host) || /\.(ru|ir|cn)$/.test(host)
}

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
        extra={t('Empty means {name}.', { name: DEFAULT_DEST })}
      >
        <DestInput
          busy={action.busy}
          onCheck={() =>
            action.run(async () => setResult(await api.post<TargetCheck>(`nodes/${nodeId}/check-target`, { dest: name })))
          }
        />
      </Form.Item>
      {current && <CheckResult result={current} />}
      <Discouraged apple={watched(dest)} port={!!port && port !== 443} />
    </>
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
