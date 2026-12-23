import { DeleteOutlined, DownloadOutlined, SearchOutlined } from '@ant-design/icons'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { App, Button, DatePicker, Empty, Input, Select, Table, type TableProps } from 'antd'
import type { Dayjs } from 'dayjs'
import { useState } from 'react'
import { useNavigate } from 'react-router'
import { api, query } from '../api'
import { MonthColumns } from '../components/charts'
import { Page, Waiting, fromPicker, useAction, useSettled } from '../components/ui'
import { at, dateTime, money } from '../format'
import { t } from '../i18n'

interface Payment {
  id: number
  user_id: number | null
  user_name: string
  plan_name: string
  amount_cents: number
  note: string
  created_at: number
}

interface Book {
  total: number
  sum_cents: number
  items: Payment[]
  months: { month: string; amount_cents: number; count: number }[]
}

type Preset = 'all' | 'month' | 'last_month' | 'year' | 'custom'

export function Payments() {
  const navigate = useNavigate()
  const { modal } = App.useApp()
  const action = useAction()
  const [preset, setPreset] = useState<Preset>('all')
  const [custom, setCustom] = useState<[Dayjs, Dayjs] | null>(null)
  const [search, setSearch] = useState('')
  const [page, setPage] = useState(1)

  const now = at(Date.now() / 1000)
  const [from, to] = {
    all: [undefined, undefined],
    month: [now.startOf('month').unix(), undefined],
    last_month: [now.startOf('month').subtract(1, 'month').unix(), now.startOf('month').unix()],
    year: [now.startOf('year').unix(), undefined],
    custom: custom
      ? [fromPicker(custom[0].startOf('day')), fromPicker(custom[1].startOf('day').add(1, 'day'))]
      : [undefined, undefined],
  }[preset]
  const filter = { from, to, search: useSettled(search.trim()) }
  const book = useQuery({
    queryKey: ['payments', filter, page],
    queryFn: () => api.get<Book>(`payments${query({ ...filter, page })}`),
    placeholderData: keepPreviousData,
  })
  const columns: TableProps<Payment>['columns'] = [
    { title: t('Date'), render: (_, p) => <span className="numbers nowrap">{dateTime(p.created_at)}</span> },
    {
      title: t('Customer'),
      render: (_, p) =>
        p.user_id === null ? (
          <span>
            {p.user_name} <span className="soft small">{t('(deleted)')}</span>
          </span>
        ) : (
          <button type="button" className="link" onClick={() => navigate(`/customers?open=${p.user_id}`)}>
            {p.user_name}
          </button>
        ),
    },
    { title: t('Plan'), render: (_, p) => p.plan_name || <span className="soft">–</span> },
    { title: t('Note'), render: (_, p) => p.note },
    {
      title: t('Amount'),
      align: 'right',
      render: (_, p) => <b className="numbers nowrap">{money(p.amount_cents)}</b>,
    },
    {
      align: 'right',
      render: (_, p) => (
        <Button
          type="text"
          icon={<DeleteOutlined />}
          aria-label={t('Delete')}
          onClick={() =>
            modal.confirm({
              title: t('Delete this payment?'),
              content: `${p.user_name}, ${money(p.amount_cents)}. ${t('The customer’s end date stays as it is.')}`,
              okText: t('Delete'),
              okButtonProps: { danger: true },
              onOk: () => action.run(() => api.delete(`payments/${p.id}`), t('Deleted')),
            })
          }
        />
      ),
    },
  ]

  return (
    <Page
      title={t('Payments')}
      actions={
        <Button icon={<DownloadOutlined />} href={`api/payments.csv${query(filter)}`}>
          {t('Export')}
        </Button>
      }
    >
      {book.data ? (
        <div className="stack">
          <MonthColumns
            title={t('Income of the last 12 months')}
            format={money}
            months={book.data.months.map((m) => ({
              month: m.month,
              value: m.amount_cents,
              note: t('{n} {n|payment|payments}', { n: m.count }),
            }))}
          />
          <div>
            <div className="toolbar" style={{ alignItems: 'center' }}>
              <Select<Preset>
                value={preset}
                aria-label={t('Period')}
                onChange={(value) => {
                  setPreset(value)
                  setPage(1)
                }}
                style={{ width: 160 }}
                options={[
                  { value: 'all', label: t('All time') },
                  { value: 'month', label: t('This month') },
                  { value: 'last_month', label: t('Last month') },
                  { value: 'year', label: t('This year') },
                  { value: 'custom', label: t('From … to …') },
                ]}
              />
              {preset === 'custom' && (
                <DatePicker.RangePicker
                  value={custom}
                  onChange={(range) => {
                    setCustom(range?.[0] && range[1] ? [range[0], range[1]] : null)
                    setPage(1)
                  }}
                />
              )}
              <Input
                allowClear
                prefix={<SearchOutlined className="soft" />}
                placeholder={t('Customer, plan or note')}
                aria-label={t('Search')}
                value={search}
                onChange={(event) => {
                  setSearch(event.target.value)
                  setPage(1)
                }}
                style={{ width: 230 }}
              />
              <span className="grow" />
              <span>
                <span className="soft">{t('{n} {n|payment|payments}', { n: book.data.total })},</span>{' '}
                <b>{money(book.data.sum_cents)}</b>
              </span>
            </div>
            <div className="panel flush">
              <Table<Payment>
                rowKey="id"
                columns={columns}
                dataSource={book.data.items}
                scroll={{ x: 'max-content' }}
                locale={{
                  emptyText: <Empty image={Empty.PRESENTED_IMAGE_SIMPLE} description={t('No payments')} />,
                }}
                pagination={{
                  current: page,
                  pageSize: 50,
                  total: book.data.total,
                  showSizeChanger: false,
                  hideOnSinglePage: true,
                  onChange: setPage,
                  style: { paddingInline: 16 },
                }}
              />
            </div>
          </div>
        </div>
      ) : (
        <Waiting error={book.error} retry={book.refetch} />
      )}
    </Page>
  )
}
