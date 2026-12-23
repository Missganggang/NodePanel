import { type ThemeConfig, theme } from 'antd'
import { useSyncExternalStore } from 'react'

export type Mode = 'system' | 'light' | 'dark'

const KEY = 'nodepanel-theme'
const system = matchMedia('(prefers-color-scheme: dark)')
const listeners = new Set<() => void>()

export function savedMode(): Mode {
  const saved = localStorage.getItem(KEY)
  return saved === 'light' || saved === 'dark' ? saved : 'system'
}

export function setMode(mode: Mode) {
  localStorage.setItem(KEY, mode)
  apply()
}

function isDark(): boolean {
  const mode = savedMode()
  return mode === 'dark' || (mode === 'system' && system.matches)
}

function apply() {
  document.documentElement.dataset.theme = isDark() ? 'dark' : 'light'
  listeners.forEach((listener) => listener())
}

system.addEventListener('change', apply)
apply()

export function useDark(): boolean {
  return useSyncExternalStore((listener) => {
    listeners.add(listener)
    return () => listeners.delete(listener)
  }, isDark)
}

export function antTheme(dark: boolean): ThemeConfig {
  return {
    algorithm: dark ? theme.darkAlgorithm : theme.defaultAlgorithm,
    token: {
      colorPrimary: dark ? '#338ced' : '#257de0',
      colorInfo: dark ? '#338ced' : '#257de0',
      // Also used for text, so darker than the marks in charts and meters. Backgrounds derived
      // from such dark colours would look muddy.
      ...(dark
        ? { colorSuccess: '#35b653', colorWarning: '#fbb315', colorError: '#e5484d' }
        : {
            colorSuccess: '#0a7d2c',
            colorSuccessBg: '#e8f7ec',
            colorSuccessBorder: '#a5dbb3',
            colorWarning: '#955800',
            colorWarningBg: '#fff5dc',
            colorWarningBorder: '#f2d08a',
            colorError: '#c62f30',
            colorErrorBg: '#fdeeee',
            colorErrorBorder: '#f0b9b9',
          }),
      colorBgLayout: dark ? '#101010' : '#f5f6f8',
      colorBgContainer: dark ? '#191919' : '#ffffff',
      colorBorderSecondary: dark ? '#303030' : '#e7e7e7',
      borderRadius: 8,
      fontFamily: `system-ui, -apple-system, 'Segoe UI', Roboto, 'PingFang SC', 'Microsoft YaHei', sans-serif`,
    },
    components: {
      Table: { headerBg: dark ? '#1f1f1f' : '#fafafa', cellPaddingBlock: 11 },
    },
  }
}
