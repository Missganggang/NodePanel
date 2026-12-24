import { DownloadOutlined, QrcodeOutlined } from '@ant-design/icons'
import { useQuery } from '@tanstack/react-query'
import { Alert, Button, Modal, Popover, Switch, Tag } from 'antd'
import { type ReactNode, useState } from 'react'
import { type Addresses, api } from '../api'
import { t } from '../i18n'
import { CopyButton, Paged, ProtocolTag, Qr, Waiting, useAction } from './ui'

interface Row {
  key: string
  tag: ReactNode
  name: string
  text: string
}

function rowsOf({ links, sub_url }: Pick<Addresses, 'links' | 'sub_url'>): Row[] {
  return [
    ...links.map((link) => ({
      key: `${link.inbound_id}-${link.slot}`,
      tag: <ProtocolTag protocol={link.protocol} />,
      name: link.name,
      text: link.url,
    })),
    {
      key: 'subscription',
      tag: (
        <Tag variant="filled" color="green" style={{ marginInlineEnd: 0 }}>
          {t('Subscription')}
        </Tag>
      ),
      name: t('All of them in one link that updates itself'),
      text: sub_url,
    },
  ]
}

/** Addresses below each other, each with its QR code a click away. */
export function AddressLines({ links }: { links: Addresses['links'] }) {
  return <Lines rows={rowsOf({ links, sub_url: '' }).slice(0, -1)} />
}

function Lines({ rows }: { rows: Row[] }) {
  return (
    <div className="lines">
      {rows.map((row) => (
        <div key={row.key}>
          <span className="address-kind">{row.tag}</span>
          <span className="grow">
            <div className="cut">{row.name}</div>
            <div className="cut soft small" title={row.text}>
              {row.text}
            </div>
          </span>
          <Popover content={<Qr text={row.text} size={260} />} trigger="click" placement="left">
            <Button type="text" icon={<QrcodeOutlined />} aria-label={t('QR code')} />
          </Popover>
          <CopyButton text={row.text} />
        </div>
      ))}
    </div>
  )
}

function Codes({ rows }: { rows: Row[] }) {
  return (
    <div className="codes">
      {rows.map((row) => (
        <div key={row.key}>
          <Qr text={row.text} size={190} />
          <div className="row" style={{ justifyContent: 'center', marginTop: 8 }}>
            {row.tag}
            <CopyButton text={row.text} />
          </div>
          <div className="soft small" style={{ overflowWrap: 'anywhere' }}>
            {row.name}
          </div>
        </div>
      ))}
    </div>
  )
}

/** The way it can be sent to someone. Apps that are given all of it find the links in there. */
const asText = (c: Addresses) =>
  [c.name, ...c.links.map((link) => link.url), `${t('Subscription')}: ${c.sub_url}`].join('\n')

/** What to hand to customers: all their addresses, with QR codes and the subscription link. */
export function AddressList({ ids }: { ids: number[] }) {
  const action = useAction()
  const addresses = useQuery({
    queryKey: ['addresses', ids],
    queryFn: () => api.post<Addresses[]>('customers/addresses', { ids }),
  })
  const [codes, setCodes] = useState(ids.length === 1)
  const all = addresses.data
  if (!all) return <Waiting error={addresses.error} retry={addresses.refetch} />
  const Shown = codes ? Codes : Lines
  return (
    <div className="stack">
      <div className="row wrap">
        <CopyButton type="primary" text={all.map(asText).join('\n\n')} label={all.length > 1 ? t('Copy all') : t('Copy')} />
        <Button
          icon={<DownloadOutlined />}
          loading={action.busy}
          onClick={() => action.run(() => api.download('customers/addresses.csv', { ids }, 'addresses.csv'))}
        >
          {t('Download as a table (CSV)')}
        </Button>
        <span className="grow" />
        {/* biome-ignore lint/a11y/noLabelWithoutControl: the switch is inside */}
        <label className="row">
          <Switch size="small" checked={codes} onChange={setCodes} />
          {t('QR codes')}
        </label>
      </div>
      <Paged rows={all} size={20} className="stack">
        {(c) => (
          <section key={c.id} className="panel" style={{ padding: '12px 16px' }}>
            <div className="row">
              <b className="grow cut">{c.name}</b>
              {all.length > 1 && <CopyButton text={asText(c)} hint={t('Copy everything for {name}', { name: c.name })} />}
            </div>
            {c.links.length === 0 && (
              <Alert
                type="warning"
                showIcon
                style={{ margin: '8px 0' }}
                title={t('There is no server this customer may use yet.')}
              />
            )}
            <Shown rows={rowsOf(c)} />
          </section>
        )}
      </Paged>
    </div>
  )
}

export function AddressesModal({ ids, onClose }: { ids: number[]; onClose: () => void }) {
  return (
    <Modal open width={860} title={t('Links and QR codes')} footer={null} onCancel={onClose}>
      <AddressList ids={ids} />
    </Modal>
  )
}
