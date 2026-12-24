import { LoadingOutlined } from '@ant-design/icons'
import { Alert, Button, Modal } from 'antd'
import { type ReactNode, useState } from 'react'
import { type Node, type Place, api } from '../api'
import { t } from '../i18n'
import { CopyButton, useAction } from './ui'

export const isIp = (text: string) => /^\d+(\.\d+){3}$/.test(text.trim()) || text.includes(':')

/** The entry that leads a domain to a server, ready to be copied. */
export function DnsRecord({ name, ip }: { name: string; ip: string }) {
  const rows = [
    [t('Type'), ip.includes(':') ? 'AAAA' : 'A'],
    [t('Name'), name],
    [t('Value'), ip],
  ] as const
  return (
    <dl className="facts" style={{ alignItems: 'center', gap: '2px 14px' }}>
      {rows.map(([label, value]) => (
        <div key={label} style={{ display: 'contents' }}>
          <dt>{label}</dt>
          <dd className="numbers">
            <b>{value}</b> {value.length > 4 && <CopyButton text={value} />}
          </dd>
        </div>
      ))}
    </dl>
  )
}

/** Why a domain does not lead to the server; none if it does, or if nobody can tell. */
function wrongPlace(name: string, place: Place): string | undefined {
  switch (place.state) {
    case 'previous':
      return t('{name} still leads to the previous machine', { name })
    case 'cloudflare':
      return t('{name} leads to Cloudflare, which does not pass on connections of this kind', { name })
    case 'nowhere':
      return t('{name} does not lead anywhere yet', { name })
    case 'elsewhere':
      return t('{name} leads to {ips} and not to this server', { name, ips: place.ips.join(', ') })
  }
}

function Cure({ node }: { node: Node }) {
  const { address: name, ip, place } = node
  if (place?.state === 'cloudflare') {
    return <>{t('In Cloudflare’s DNS settings, switch this record to “DNS only” (grey cloud).')}</>
  }
  return (
    <>
      <p style={{ margin: '0 0 8px' }}>
        {t('Where the domain is managed, this record has to exist. A change takes some minutes to arrive.')}
      </p>
      {ip && <DnsRecord name={name} ip={ip} />}
    </>
  )
}

function CheckAgain({ node }: { node: Node }) {
  const action = useAction()
  return (
    <Button size="small" loading={action.busy} onClick={() => action.run(() => api.post(`nodes/${node.id}/place`))}>
      {t('Check again')}
    </Button>
  )
}

/** Tells whether the domain of a server leads to it, and what to do if it does not. */
export function DomainState({ node }: { node: Node }) {
  const { address: name, place } = node
  if (!name || isIp(name) || place?.state === 'open') return null
  if (!place) {
    return (
      <div className="row soft">
        <LoadingOutlined /> {t('Looking where {name} leads …', { name })}
      </div>
    )
  }
  if (place.state === 'here') {
    return <Alert type="success" showIcon title={t('{name} leads to this server. Links will work after every move.', { name })} />
  }
  const wrong = wrongPlace(name, place)
  const alert = (title: string, cure?: ReactNode) => (
    <Alert
      type={cure ? 'warning' : 'info'}
      showIcon
      title={title}
      description={
        <>
          {cure}
          <div style={{ marginTop: cure ? 8 : 0 }}>
            <CheckAgain node={node} />
          </div>
        </>
      }
    />
  )
  return wrong ? alert(wrong, <Cure node={node} />) : alert(t('Where {name} leads cannot be found out right now', { name }))
}

/** The same in one line, and only if something is wrong. */
export function DomainWarning({ node }: { node: Node }) {
  const [open, setOpen] = useState(false)
  const { address: name, place } = node
  const wrong = name && !isIp(name) && place ? wrongPlace(name, place) : undefined
  if (!wrong) return null
  return (
    <>
      <Alert
        type="warning"
        showIcon
        title={
          <>
            {wrong} ·{' '}
            <button type="button" className="link inline" onClick={() => setOpen(true)}>
              {t('What to do')}
            </button>
          </>
        }
      />
      <Modal open={open} title={wrong} onCancel={() => setOpen(false)} footer={<CheckAgain node={node} />}>
        <Cure node={node} />
      </Modal>
    </>
  )
}
