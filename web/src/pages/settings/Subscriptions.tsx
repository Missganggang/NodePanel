import { Form, Input, InputNumber, Select, Switch } from 'antd'
import { Amount, Hint, Waiting } from '../../components/ui'
import { t } from '../../i18n'
import { Group, useSettings } from './shared'

export function Subscriptions() {
  const settings = useSettings()
  const s = settings.data
  if (!s) return <Waiting error={settings.error} retry={settings.refetch} />
  return (
    <div className="stack">
      <Group
        title={t('Subscriptions')}
        settings={s}
        initial={{
          sub_direct: s.sub_direct,
          sub_update_hours: s.sub_update_hours,
          sub_show_usage: s.sub_show_usage,
        }}
      >
        <Hint>
          {t(
            'The same link works in every app: v2rayN, v2rayNG and Shadowrocket get a list of links, Clash and Mihomo apps get YAML, sing-box gets JSON. In a browser it opens the customer’s page.',
          )}
        </Hint>
        <Form.Item
          name="sub_direct"
          label={t('Reached directly instead of through a server')}
          extra={t('Sites and addresses in these countries. Applies to Clash and sing-box apps.')}
        >
          <Select
            mode="multiple"
            optionFilterProp="label"
            placeholder={t('None')}
            options={[
              { value: 'cn', label: t('China') },
              { value: 'ru', label: t('Russia') },
              { value: 'ir', label: t('Iran') },
              { value: 'vn', label: t('Vietnam') },
              { value: 'id', label: t('Indonesia') },
              { value: 'tr', label: t('Turkey') },
            ]}
          />
        </Form.Item>
        <Form.Item name="sub_update_hours" label={t('Apps look for changes every')}>
          <Amount unit={t('hours')} min={1} max={168} precision={0} />
        </Form.Item>
        <Form.Item
          name="sub_show_usage"
          valuePropName="checked"
          label={t('Show traffic and days left among the servers')}
          extra={t('For apps that do not show them, such as v2rayNG. They change when the app updates the subscription.')}
        >
          <Switch />
        </Form.Item>
      </Group>
      <Group
        title={t('Address of the subscriptions')}
        settings={s}
        initial={{ sub_path: s.sub_path, sub_port: s.sub_port || null }}
        convert={(fields) => ({ ...fields, sub_port: fields.sub_port ?? 0 })}
      >
        <Hint>
          {t('Changing this breaks the links customers already have. Useful to take over the address of an older panel.')}
        </Hint>
        <Form.Item name="sub_path" label={t('Path')} rules={[{ required: true, message: t('Enter a path') }]}>
          <Input spellCheck={false} />
        </Form.Item>
        <Form.Item
          name="sub_port"
          label={t('Own port')}
          extra={t('Serves only subscriptions, over HTTPS and HTTP. Empty means the port of the panel.')}
        >
          <InputNumber min={1} max={65535} precision={0} controls={false} style={{ width: 120 }} />
        </Form.Item>
      </Group>
    </div>
  )
}
