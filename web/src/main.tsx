import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import { createBrowserRouter, RouterProvider } from 'react-router'
import './index.css'
import { Dashboard } from './pages/Dashboard.tsx'
import { LazySessionReplay } from './pages/LazySessionReplay.tsx'
import { LazySessionTerminal } from './pages/LazySessionTerminal.tsx'

const queryClient = new QueryClient({
  defaultOptions: { queries: { retry: 1, refetchOnWindowFocus: false } },
})

const router = createBrowserRouter([
  { path: '/', element: <Dashboard /> },
  { path: '/session/:sessionId', element: <LazySessionTerminal /> },
  { path: '/replay/local', element: <LazySessionReplay /> },
  { path: '/replay/local/:localId', element: <LazySessionReplay /> },
  { path: '/replay/:sessionId', element: <LazySessionReplay /> },
])

const root = document.getElementById('root')
if (!root) throw new Error('#root missing')

createRoot(root).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  </StrictMode>,
)
