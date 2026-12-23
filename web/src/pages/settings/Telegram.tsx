import { Alert, Button, Checkbox, Collapse, Form, Input, Select } from 'antd'
import { Amount, Hint, Waiting } from '../../components/ui'
import { t } from '../../i18n'
import { Group, useSave, useSettings } from './shared'

export function Telegram() {
  const settings = useSettings()
  const { busy, save } = useSave()
  const s = settings.data
  if (!s) return <Waiting error={settings.error} retry={settings.refetch} />
  return (
    <Group
      title="Telegram"
      settings={s}
      initial={{
        token: '',
        admins: s.telegram_admins.map(String),
        telegram_daily_report: s.telegram_daily_report,
        telegram_backup: s.telegram_backup,
        remind_days: s.remind_days,
        telegram_api: s.telegram_api,
      }}
      convert={({ token, admins, ...fields }) => ({
        ...fields,
        telegram_token: token.trim() || null,
        telegram_admins: admins.map(Number),
        remind_days: fields.remind_days ?? 0,
      })}
    >
      {s.telegram_token_set && (
        <Alert
          showIcon
          type={s.telegram_error ? 'error' : s.telegram_bot ? 'success' : 'info'}
          style={{ marginBottom: 20 }}
          title={
            s.telegram_error ??
            (s.telegram_bot ? t('Connected as @{name}', { name: s.telegram_bot }) : t('Connecting …'))
          }
          action={
            <Button size="small" loading={busy} onClick={() => save(s, { telegram_token: '' })}>
              {t('Disconnect')}
            </Button>
          }
        />
      )}
      <Hint>
        {t(
          '1. Create a bot with @BotFather and paste its token. 2. Save, then send /start to your bot. 3. It answers with a number: enter it as administrator.',
        )}
      </Hint>
      <Form.Item name="token" label={t('Token of the bot')}>
        <Input.Password
          autoComplete="off"
          placeholder={s.telegram_token_set ? t('Stored. Only enter it to change it.') : '123456789:AA…'}
        />
      </Form.Item>
      <Form.Item
        name="admins"
        label={t('Administrators')}
        extra={t('They get alerts and reports, and may ask the bot for status and customers.')}
        rules={[
          {
            validator: async (_, list: string[]) => {
              if (list.some((id) => !/^-?\d{3,18}$/.test(id))) throw new Error(t('Only numbers are possible here'))
            },
          },
        ]}
      >
        <Select mode="tags" open={false} suffix={null} tokenSeparators={[',', ' ']} />
      </Form.Item>
      <Form.Item name="telegram_daily_report" valuePropName="checked" style={{ marginBottom: 6 }}>
        <Checkbox>{t('Send a report every morning')}</Checkbox>
      </Form.Item>
      <Form.Item name="telegram_backup" valuePropName="checked">
        <Checkbox>{t('Send a backup every morning (contains all keys)')}</Checkbox>
      </Form.Item>
      <Form.Item
        name="remind_days"
        label={t('Remind customers before their end date')}
        extra={t('Reaches customers who have opened their Telegram link. 0 turns it off.')}
      >
        <Amount unit={t('days')} max={60} precision={0} />
      </Form.Item>
      <Collapse
        ghost
        style={{ marginBottom: 12 }}
        items={[
          {
            key: 'api',
            forceRender: true,
            label: t('More'),
            children: (
              <Form.Item
                name="telegram_api"
                label={t('Address of the Telegram API')}
                extra={t('Only for servers that cannot reach Telegram directly.')}
              >
                <Input spellCheck={false} />
              </Form.Item>
            ),
          },
        ]}
      />
    </Group>
  )
}
