import dayjs from 'dayjs'
import relativeTime from 'dayjs/plugin/relativeTime'
import utc from 'dayjs/plugin/utc'
import 'dayjs/locale/zh-cn'

dayjs.extend(utc)
dayjs.extend(relativeTime)

/** Filled in after signing in. All dates are shown in the panel's time zone. */
export const locale = { offset: -new Date().getTimezoneOffset(), currency: 'USD', language: 'en' }

export const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB']

export function bytes(value: number, digits = 1): string {
  let unit = 0
  while (value >= 1000 && unit < UNITS.length - 1) {
    value /= 1024
    unit++
  }
  return `${unit === 0 || value >= 100 ? Math.round(value) : value.toFixed(digits)} ${UNITS[unit]}`
}

export const GB = 1024 ** 3

export function at(unix: number) {
  return dayjs.unix(unix).utcOffset(locale.offset)
}

export const dateTime = (unix: number) => at(unix).format('YYYY-MM-DD HH:mm')
export const date = (unix: number) => at(unix).format('YYYY-MM-DD')
export const ago = (unix: number) =>
  dayjs.unix(unix).locale(locale.language === 'zh' ? 'zh-cn' : 'en').fromNow()

export function money(cents: number): string {
  return new Intl.NumberFormat(locale.language === 'zh' ? 'zh-CN' : 'en', {
    minimumFractionDigits: cents % 100 === 0 ? 0 : 2,
    maximumFractionDigits: 2,
  }).format(cents / 100) + ` ${locale.currency}`
}

export function duration(seconds: number): string {
  const days = Math.floor(seconds / 86400)
  const hours = Math.floor((seconds % 86400) / 3600)
  const minutes = Math.floor((seconds % 3600) / 60)
  const [d, h, m] = locale.language === 'zh' ? ['天', '小时', '分钟'] : ['d', 'h', 'min']
  if (days > 9 || (days > 0 && hours === 0)) return `${days} ${d}`
  if (days > 0) return `${days} ${d} ${hours} ${h}`
  if (hours > 0) return `${hours} ${h} ${minutes} ${m}`
  return `${minutes} ${m}`
}

export async function copy(text: string) {
  try {
    await navigator.clipboard.writeText(text)
  } catch {
    // Browsers only offer the clipboard on pages they fully trust.
    const area = document.createElement('textarea')
    area.value = text
    area.style.position = 'fixed'
    document.body.append(area)
    area.select()
    document.execCommand('copy')
    area.remove()
  }
}
