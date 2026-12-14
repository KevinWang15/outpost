import type { ReactNode } from 'react'
import { HistoryContext, useHistory } from './useHistory'

export function HistoryProvider({ children }: { children: ReactNode }) {
  const controller = useHistory()
  return <HistoryContext.Provider value={controller}>{children}</HistoryContext.Provider>
}
