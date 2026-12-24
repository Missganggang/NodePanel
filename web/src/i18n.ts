import { locale } from './format'
import { errorsByCode, errorsByText, zh } from './zh'

export type Language = 'en' | 'zh'
/** Texts are written in English in the code; a missing translation does not compile. */
export type Text = keyof typeof zh

const KEY = 'nodepanel-language'

export function savedLanguage(): Language | null {
  const saved = localStorage.getItem(KEY)
  return saved === 'en' || saved === 'zh' ? saved : null
}

export function setLanguage(language: Language, remember: boolean) {
  locale.language = language
  document.documentElement.lang = language === 'zh' ? 'zh-CN' : 'en'
  if (remember) localStorage.setItem(KEY, language)
}

/** `{name}` inserts a value, `{n|day|days}` the word that fits the number. */
function fill(pattern: string, values: Record<string, string | number>): string {
  return pattern.replace(
    /\{(\w+)(?:\|([^|}]*)\|([^}]*))?\}/g,
    (all, name: string, one?: string, many?: string) =>
      one === undefined || many === undefined
        ? String(values[name] ?? all)
        : Number(values[name]) === 1
          ? one
          : many,
  )
}

export function t(text: Text, values: Record<string, string | number> = {}): string {
  return fill(locale.language === 'zh' ? zh[text] : text, values)
}

export function translateError(code: string, message: string): string {
  if (locale.language !== 'zh') return message
  // With many at once, the message starts with the one it is about, as in "Anna: A customer with …".
  const [, who, problem = ''] = /^(.+): (.+)$/.exec(message) ?? []
  if (errorsByText[problem]) return `${who}：${errorsByText[problem]}`
  const pattern = errorsByText[message] ?? errorsByCode[code]
  return pattern ? fill(pattern, { message }) : message
}
