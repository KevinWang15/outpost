import type { ReactNode } from 'react'
import { HistoryContext, useHistory } from './useHistory'

export function HistoryProvider({ enabled = true, children }: { enabled?: boolean; children: ReactNode }) {
  const controller = useHistory(enabled)
  return <HistoryContext.Provider value={controller}>{children}</HistoryContext.Provider>
}
