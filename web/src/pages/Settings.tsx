import { Tabs } from 'antd'
import { useNavigate, useParams } from 'react-router'
import { Page } from '../components/ui'
import { t } from '../i18n'
import { Account } from './settings/Account'
import { Data } from './settings/Data'
import { General } from './settings/General'
import { Subscriptions } from './settings/Subscriptions'
import { Telegram } from './settings/Telegram'

export function Settings() {
  const { tab = 'general' } = useParams()
  const navigate = useNavigate()
  return (
    <Page title={t('Settings')}>
      <Tabs
        activeKey={tab}
        onChange={(key) => navigate(`/settings/${key}`, { replace: true })}
        destroyOnHidden
        items={[
          { key: 'general', label: t('General'), children: <General /> },
          { key: 'subscriptions', label: t('Subscriptions'), children: <Subscriptions /> },
          { key: 'telegram', label: 'Telegram', children: <Telegram /> },
          { key: 'account', label: t('Account and security'), children: <Account /> },
          { key: 'data', label: t('Backup and import'), children: <Data /> },
        ]}
      />
    </Page>
  )
}
