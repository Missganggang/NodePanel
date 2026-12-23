import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { HashRouter } from 'react-router'
import { ApiError, api } from './api'
import { App } from './App'
import { savedLanguage, setLanguage } from './i18n'
import './style.css'

const client = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 3000,
      // Only a missing answer is worth another try; a refusal stays one.
      retry: (count, error) => count < 2 && error instanceof ApiError && error.status === 0,
    },
  },
})

async function start() {
  let brand = 'NodePanel'
  try {
    const open = await api.get<{ brand: string; language: string }>('public')
    brand = open.brand
    setLanguage(savedLanguage() ?? (open.language === 'zh' ? 'zh' : 'en'), false)
  } catch {
    setLanguage(savedLanguage() ?? 'en', false)
  }
  createRoot(document.getElementById('root')!).render(
    <StrictMode>
      <QueryClientProvider client={client}>
        <HashRouter>
          <App brand={brand} />
        </HashRouter>
      </QueryClientProvider>
    </StrictMode>,
  )
}

start()
