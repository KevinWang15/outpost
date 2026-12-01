import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import Root from './Root'
import { ToastProvider } from './ui/Toast'
import { ErrorProvider } from './ui/ErrorDialog'
import './styles/main.scss'

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <ToastProvider>
      <ErrorProvider>
        <Root />
      </ErrorProvider>
    </ToastProvider>
  </StrictMode>,
)
