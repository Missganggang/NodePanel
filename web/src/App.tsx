import {
  AccountBookOutlined,
  CloudServerOutlined,
  DashboardOutlined,
  FileTextOutlined,
  GlobalOutlined,
  LoginOutlined,
  LogoutOutlined,
  MenuOutlined,
  MoonOutlined,
  SettingOutlined,
  SunOutlined,
  TagsOutlined,
  TeamOutlined,
  TranslationOutlined,
} from '@ant-design/icons'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { App as AntApp, Badge, Button, ConfigProvider, Drawer, Dropdown, Tooltip } from 'antd'
import enUS from 'antd/locale/en_US'
import zhCN from 'antd/locale/zh_CN'
import { type ReactNode, createContext, useContext, useEffect, useState } from 'react'
import { NavLink, Navigate, Route, Routes, useLocation } from 'react-router'
import { ApiError, type Me, api, session } from './api'
import { Waiting, troubles, useExitFigures, useNodes } from './components/ui'
import { locale } from './format'
import { type Language, setLanguage, t } from './i18n'
import { Activity } from './pages/Activity'
import { Customers } from './pages/Customers'
import { Exits } from './pages/Exits'
import { Inbounds } from './pages/Inbounds'
import { Login } from './pages/Login'
import { Overview } from './pages/Overview'
import { Payments } from './pages/Payments'
import { Plans } from './pages/Plans'
import { Servers } from './pages/Servers'
import { Settings } from './pages/Settings'
import { type Mode, antTheme, savedMode, setMode, useDark } from './theme'

const MeContext = createContext<Me | null>(null)

export function useMe(): Me {
  const me = useContext(MeContext)
  if (!me) throw new Error('only available when signed in')
  return me
}

export function Logo() {
  return (
    <svg width="28" height="28" viewBox="0 0 32 32" aria-hidden style={{ flex: 'none' }}>
      <rect width="32" height="32" rx="8" fill="var(--blue)" />
      <path
        d="M9 22V10l14 12V10"
        fill="none"
        stroke="#fff"
        strokeWidth="3"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

export function LookAndLanguage(props: { onLanguage: (language: Language) => void }) {
  const dark = useDark()
  const modes: { key: Mode; label: string }[] = [
    { key: 'system', label: t('Like the device') },
    { key: 'light', label: t('Light') },
    { key: 'dark', label: t('Dark') },
  ]
  return (
    <>
      <Dropdown
        trigger={['click']}
        menu={{
          items: [
            { key: 'en', label: 'English' },
            { key: 'zh', label: '简体中文' },
          ],
          selectedKeys: [locale.language],
          onClick: ({ key }) => props.onLanguage(key as Language),
        }}
      >
        <Button type="text" icon={<TranslationOutlined />} aria-label={t('Language')} />
      </Dropdown>
      <Dropdown
        trigger={['click']}
        menu={{ items: modes, selectedKeys: [savedMode()], onClick: ({ key }) => setMode(key as Mode) }}
      >
        <Button type="text" icon={dark ? <MoonOutlined /> : <SunOutlined />} aria-label={t('Appearance')} />
      </Dropdown>
    </>
  )
}

function Side(props: { onLanguage: (language: Language) => void }) {
  const me = useMe()
  const client = useQueryClient()
  const trouble = (useNodes().data ?? []).filter(
    (n) => n.enabled && (n.state === 'offline' || troubles(n).length > 0),
  ).length
  const badExits = useExitFigures().data?.trouble
  const items: [path: string, icon: ReactNode, name: string, count?: number, about?: string][] = [
    ['/', <DashboardOutlined key="i" />, t('Overview')],
    ['/customers', <TeamOutlined key="i" />, t('Customers')],
    ['/exits', <GlobalOutlined key="i" />, t('Exit IPs'), badExits, t('Exit IPs with a problem')],
    ['/servers', <CloudServerOutlined key="i" />, t('Servers'), trouble, t('Servers with a problem')],
    ['/inbounds', <LoginOutlined key="i" />, t('Inbounds')],
    ['/plans', <TagsOutlined key="i" />, t('Plans')],
    ['/payments', <AccountBookOutlined key="i" />, t('Payments')],
    ['/activity', <FileTextOutlined key="i" />, t('Activity')],
    ['/settings', <SettingOutlined key="i" />, t('Settings')],
  ]
  return (
    <div className="side">
      <div className="brand">
        <Logo />
        <span>{me.brand}</span>
      </div>
      <nav className="nav">
        {items.map(([path, icon, name, count, about]) => (
          <NavLink key={path} to={path} end={path === '/'}>
            {icon}
            {name}
            {!!count && <Badge className="count" count={count} title={about} />}
          </NavLink>
        ))}
      </nav>
      <div className="side-foot">
        <span className="grow cut small soft" title={me.name}>
          {me.name}
        </span>
        <LookAndLanguage onLanguage={props.onLanguage} />
        <Tooltip title={t('Sign out')}>
          <Button
            type="text"
            icon={<LogoutOutlined />}
            aria-label={t('Sign out')}
            onClick={async () => {
              await api.post('logout').catch(() => {})
              client.clear()
              session.onEnd()
            }}
          />
        </Tooltip>
      </div>
    </div>
  )
}

function Shell(props: { onLanguage: (language: Language) => void }) {
  const me = useMe()
  const [menu, setMenu] = useState(false)
  const { pathname } = useLocation()
  useEffect(() => {
    setMenu(false)
    window.scrollTo(0, 0)
  }, [pathname])
  return (
    <div className="shell">
      <Side onLanguage={props.onLanguage} />
      <div className="top">
        <Button type="text" icon={<MenuOutlined />} aria-label={t('Menu')} onClick={() => setMenu(true)} />
        <div className="brand">
          <Logo />
          <span>{me.brand}</span>
        </div>
      </div>
      <Drawer
        open={menu}
        onClose={() => setMenu(false)}
        placement="left"
        size={260}
        closable={false}
        className="drawer-side"
        styles={{ body: { padding: 0 } }}
      >
        <Side onLanguage={props.onLanguage} />
      </Drawer>
      <Routes>
        <Route path="/" element={<Overview />} />
        <Route path="/customers" element={<Customers />} />
        <Route path="/exits" element={<Exits />} />
        <Route path="/servers" element={<Servers />} />
        <Route path="/inbounds" element={<Inbounds />} />
        <Route path="/plans" element={<Plans />} />
        <Route path="/payments" element={<Payments />} />
        <Route path="/activity" element={<Activity />} />
        <Route path="/settings/:tab?" element={<Settings />} />
        <Route path="*" element={<Navigate to="/" replace />} />
      </Routes>
    </div>
  )
}

/** Shows the sign-in page until the panel says who is signed in. */
function Gate(props: { brand: string; onLanguage: (language: Language) => void }) {
  const client = useQueryClient()
  const me = useQuery({ queryKey: ['me'], queryFn: () => api.get<Me>('me') })
  const [ended, setEnded] = useState(false)
  useEffect(() => {
    session.onEnd = () => setEnded(true)
  }, [])
  useEffect(() => {
    document.title = me.data?.brand ?? props.brand
  }, [me.data, props.brand])

  if (ended || (me.error instanceof ApiError && me.error.status === 401)) {
    return (
      <Login
        brand={props.brand}
        onLanguage={props.onLanguage}
        onDone={async () => {
          client.clear()
          await me.refetch()
          setEnded(false)
        }}
      />
    )
  }
  if (!me.data) return <Waiting error={me.error} retry={me.refetch} />
  locale.offset = me.data.utc_offset_minutes
  locale.currency = me.data.currency
  return (
    <MeContext value={me.data}>
      <Shell onLanguage={props.onLanguage} />
    </MeContext>
  )
}

export function App({ brand }: { brand: string }) {
  const dark = useDark()
  // Texts are looked up while rendering, so a new language starts the interface afresh.
  const [language, setCurrent] = useState(locale.language)
  return (
    <ConfigProvider
      theme={antTheme(dark)}
      locale={language === 'zh' ? zhCN : enUS}
      button={{ autoInsertSpace: false }}
    >
      <AntApp key={language}>
        <Gate
          brand={brand}
          onLanguage={(next) => {
            setLanguage(next, true)
            setCurrent(next)
          }}
        />
      </AntApp>
    </ConfigProvider>
  )
}
