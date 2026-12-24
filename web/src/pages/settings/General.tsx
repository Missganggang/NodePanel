import { CheckCircleOutlined, WarningOutlined } from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import { Alert, AutoComplete, Checkbox, Form, Input, InputNumber, Radio, Select, Tag } from 'antd'
import { api } from '../../api'
import { CopyField, Hint, Waiting, useNodes } from '../../components/ui'
import { date } from '../../format'
import { t } from '../../i18n'
import { Group, type PanelSettings, useSettings } from './shared'

// Whole hours, and the places in between that people live in.
const OFFSETS = [...Array.from({ length: 27 }, (_, i) => (i - 12) * 60), -570, -210, 210, 270, 330, 345, 390, 570, 630]
  .sort((a, b) => a - b)
  .map((minutes) => {
    const size = Math.abs(minutes)
    const time = `${String(Math.floor(size / 60)).padStart(2, '0')}:${String(size % 60).padStart(2, '0')}`
    return { value: minutes, label: `UTC${minutes < 0 ? '−' : '+'}${time}` }
  })

const CURRENCIES = ['USD', 'CNY', 'EUR', 'USDT', 'HKD', 'TWD', 'SGD', 'JPY', 'RUB', 'GBP']

export function General() {
  const settings = useSettings()
  const s = settings.data
  if (!s) return <Waiting error={settings.error} retry={settings.refetch} />
  return (
    <div className="stack">
      <Group
        title={t('Panel')}
        settings={s}
        initial={{
          brand: s.brand,
          language: s.language,
          utc_offset_minutes: s.utc_offset_minutes,
          currency: s.currency,
          support_url: s.support_url,
        }}
      >
        <Form.Item name="brand" label={t('Name')} extra={t('Customers see it as the name of their subscription.')}>
          <Input maxLength={40} />
        </Form.Item>
        <div className="row wrap" style={{ alignItems: 'flex-start' }}>
          <Form.Item
            name="language"
            label={t('Language')}
            style={{ flex: '1 1 140px' }}
            tooltip={t('For Telegram messages, and for this interface until someone picks another one.')}
          >
            <Select
              options={[
                { value: 'en', label: 'English' },
                { value: 'zh', label: '简体中文' },
              ]}
            />
          </Form.Item>
          <Form.Item
            name="utc_offset_minutes"
            label={t('Time zone')}
            style={{ flex: '1 1 140px' }}
            tooltip={t('Decides when a day begins. Daylight saving time is not followed.')}
          >
            <Select showSearch={{ optionFilterProp: 'label' }} options={OFFSETS} />
          </Form.Item>
          <Form.Item name="currency" label={t('Currency')} style={{ flex: '1 1 110px' }}>
            <AutoComplete options={CURRENCIES.map((value) => ({ value }))} maxLength={8} />
          </Form.Item>
        </div>
        <Form.Item
          name="support_url"
          label={t('Support link')}
          extra={t('Shown to customers, such as https://t.me/name or mailto:help@example.com')}
        >
          <Input spellCheck={false} />
        </Form.Item>
      </Group>
      <Group title={t('Traffic')} settings={s} initial={{ count_mode: s.count_mode }}>
        <Form.Item
          name="count_mode"
          label={t('What counts towards the limit of a customer')}
          extra={t('Applies to traffic from now on. A plan or a customer can have a rule of their own.')}
        >
          <Radio.Group
            style={{ display: 'grid', gap: 10 }}
            options={[
              { value: 'both', label: t('Upload + download (recommended)') },
              { value: 'down', label: t('Download only: what the customer receives') },
              { value: 'up', label: t('Upload only: what the customer sends') },
            ]}
          />
        </Form.Item>
      </Group>
      <Address settings={s} />
      <Programs settings={s} />
    </div>
  )
}

function Address({ settings: s }: { settings: PanelSettings }) {
  const away = (useNodes().data ?? []).filter((n) => n.state === 'offline').map((n) => n.name)
  const certificate = s.certificate
  return (
    <Group
      title={t('Address and certificate')}
      settings={s}
      initial={{
        public_host: s.public_host,
        port: s.port,
        admin_path: s.admin_path,
        public_port: s.public_port || null,
        tls: s.tls,
        cert_file: s.cert_file,
        key_file: s.key_file,
      }}
      convert={(fields) => ({ ...fields, public_port: fields.public_port ?? 0 })}
    >
      <Form.Item label={t('The panel is here')}>
        <CopyField text={s.admin_url} />
      </Form.Item>
      {away.length > 0 && (
        <Alert
          type="warning"
          showIcon
          style={{ marginBottom: 20 }}
          title={t('Offline right now: {names}', { names: away.join(', ') })}
          description={t(
            'Connected servers follow a new address by themselves. Those that are offline would have to be installed again.',
          )}
        />
      )}
      <div className="row" style={{ alignItems: 'flex-start' }}>
        <Form.Item
          name="public_host"
          label={t('Domain or IP address')}
          className="grow"
          rules={[{ required: true, whitespace: true, message: t('Enter an address') }]}
        >
          <Input spellCheck={false} />
        </Form.Item>
        <Form.Item name="port" label={t('Port')} rules={[{ required: true, message: t('Enter a number') }]}>
          <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 100 }} />
        </Form.Item>
      </div>
      <Form.Item
        name="admin_path"
        label={t('Secret path')}
        extra={t('The sign-in page only exists below this path. Strangers get “not found”.')}
        rules={[{ required: true, message: t('Enter a path') }]}
      >
        <Input spellCheck={false} />
      </Form.Item>
      <Form.Item name="tls" label={t('Certificate')} style={{ marginBottom: 12 }}>
        <Radio.Group
          style={{ display: 'grid', gap: 10 }}
          options={[
            {
              value: 'lets_encrypt',
              label: t('Free trusted certificate from Let’s Encrypt, for a domain or an IP address'),
            },
            { value: 'files', label: t('My own certificate files') },
            { value: 'self_signed', label: t('Self-made: browsers show a warning; servers check its key') },
            { value: 'off', label: t('None: plain HTTP on this machine only, behind a reverse proxy') },
          ]}
        />
      </Form.Item>
      <Form.Item noStyle dependencies={['tls']}>
        {({ getFieldValue }) => {
          const tls = getFieldValue('tls') as PanelSettings['tls']
          return (
            <>
              {tls === 'lets_encrypt' && (
                <Hint>{t('Port 80 must be reachable from the internet. The panel renews the certificate by itself.')}</Hint>
              )}
              {tls === 'files' && (
                <>
                  <div className="row" style={{ alignItems: 'flex-start' }}>
                    <Form.Item name="cert_file" label={t('Certificate file')} className="grow" style={{ marginBottom: 6 }}>
                      <Input placeholder="/etc/ssl/panel/fullchain.pem" spellCheck={false} />
                    </Form.Item>
                    <Form.Item name="key_file" label={t('Key file')} className="grow" style={{ marginBottom: 6 }}>
                      <Input placeholder="/etc/ssl/panel/privkey.pem" spellCheck={false} />
                    </Form.Item>
                  </div>
                  <Hint>
                    {t('The panel runs as the user nodepanel and must be able to read both. It notices renewed files by itself.')}
                  </Hint>
                </>
              )}
              {tls === 'off' && (
                <Form.Item
                  name="public_port"
                  label={t('Port of the reverse proxy')}
                  extra={t('It has to pass on requests without cutting them off after less than 60 seconds.')}
                  rules={[{ required: true, message: t('Enter a number') }]}
                >
                  <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 100 }} />
                </Form.Item>
              )}
            </>
          )
        }}
      </Form.Item>
      {certificate && s.tls !== 'off' && (
        <Hint>
          {certificate.trusted ? (
            <CheckCircleOutlined style={{ color: 'var(--good)' }} />
          ) : (
            <WarningOutlined style={{ color: 'var(--warning)' }} />
          )}{' '}
          {t('In use now: {names}, issued by {issuer}, valid until {date}.', {
            names: [...new Set(certificate.names)].join(', '),
            issuer: certificate.issuer,
            date: date(certificate.expires_at),
          })}
        </Hint>
      )}
    </Group>
  )
}

function Programs({ settings: s }: { settings: PanelSettings }) {
  const versions = useQuery({
    queryKey: ['xray-versions'],
    queryFn: () =>
      api.get<{ tested: string; releases: { version: string; prerelease: boolean; published_at: string }[] }>(
        'xray/versions',
      ),
    staleTime: 600_000,
    retry: false,
  })
  const tested = versions.data?.tested
  return (
    <Group
      title={t('Programs on the servers')}
      settings={s}
      initial={{ xray_version: s.xray_version, update_agents: s.update_agents }}
      convert={(fields) => ({ ...fields, xray_version: fields.xray_version.trim().replace(/^v/, '') })}
    >
      <Form.Item
        name="xray_version"
        label={t('Version of Xray')}
        extra={
          <>
            {versions.error
              ? versions.error.message
              : t('Servers switch within a minute; connections drop for a few seconds. If a version cannot be downloaded or does not start, the old one goes on.')}{' '}
            {t(
              'Outdated apps are refused: they need Xray 25.6.8, mihomo 1.19.10 or sing-box 1.14.5 inside, or later.',
            )}
          </>
        }
        rules={[{ required: true, message: t('Enter a version') }]}
      >
        <AutoComplete
          showSearch={{ filterOption: false }}
          options={versions.data?.releases.map((r) => ({
            value: r.version,
            label: (
              <div className="row">
                <span className="grow numbers">{r.version}</span>
                <span className="soft small">{r.published_at.slice(0, 10)}</span>
                {r.version === tested && <Tag color="success">{t('tested with this panel')}</Tag>}
                {r.prerelease && r.version !== tested && <Tag>{t('preview')}</Tag>}
              </div>
            ),
          }))}
        />
      </Form.Item>
      <Form.Item
        name="update_agents"
        valuePropName="checked"
        extra={t(
          'One server after the other, as long as the last one has come back. Connections are interrupted for a few seconds.',
        )}
      >
        <Checkbox>{t('Update the agents on the servers together with the panel')}</Checkbox>
      </Form.Item>
    </Group>
  )
}
