import type { LogLevel } from '../types/generated/LogLevel'
import { navigate } from '../router'

export interface LogFilters {
  kinds?: string[]
  levels?: LogLevel[]
  text?: string
  fields?: Record<string, string[]>
}

export type FieldPair = [key: string, value: string]

const levelOrder: LogLevel[] = ['info', 'warning', 'error']

function normalizeLevel(value: string): LogLevel | null {
  const lower = value.toLowerCase()
  if (lower === 'info' || lower === '2') return 'info'
  if (lower === 'warning' || lower === 'warn' || lower === '3') return 'warning'
  if (lower === 'error' || lower === 'fatal' || lower === '4' || lower === '5') return 'error'
  return null
}

export function fieldPairs(fields: LogFilters['fields']): FieldPair[] {
  return Object.entries(fields ?? {}).flatMap(([key, values]) => values.map((value): FieldPair => [key, value]))
}

export function groupFields(pairs: FieldPair[]): LogFilters['fields'] {
  if (!pairs.length) return undefined
  const fields: Record<string, string[]> = Object.create(null)
  for (const [key, value] of pairs) {
    const values = (fields[key] ??= [])
    if (!values.includes(value)) values.push(value)
  }
  return fields
}

export function readFilters(search: string): LogFilters {
  const params = new URLSearchParams(search)
  const criteria: LogFilters = {}
  const kinds = [...new Set(params.getAll('kind').filter(Boolean))]
  const levels = [
    ...new Set(
      params
        .getAll('level')
        .map(normalizeLevel)
        .filter((v): v is LogLevel => v !== null),
    ),
  ].sort((a, b) => levelOrder.indexOf(a) - levelOrder.indexOf(b))
  const text = (params.get('text') ?? params.get('q'))?.trim()
  const fields = groupFields(
    Array.from(params)
      .filter(([key]) => key.startsWith('field.') && key.length > 6)
      .map(([key, value]) => [key.slice(6), value]),
  )
  if (kinds.length) criteria.kinds = kinds
  if (levels.length && levels.length < levelOrder.length) criteria.levels = levels
  if (text) criteria.text = text
  if (fields) criteria.fields = fields
  return criteria
}

export function filterParams(filters: LogFilters): URLSearchParams {
  const params = new URLSearchParams()
  for (const kind of filters.kinds ?? []) params.append('kind', kind)
  for (const level of filters.levels ?? []) params.append('level', level)
  if (filters.text) params.set('text', filters.text)
  for (const [key, value] of fieldPairs(filters.fields)) params.append('field.' + key, value)
  return params
}

export function navigateToFilters(filters: LogFilters) {
  const url = new URL(window.location.href)
  const next = filterParams(filters)
  if (filterParams(readFilters(url.search)).toString() === next.toString()) return
  for (const key of new Set(url.searchParams.keys())) {
    if (key === 'kind' || key === 'level' || key === 'text' || key === 'q' || key.startsWith('field.')) {
      url.searchParams.delete(key)
    }
  }
  for (const [key, value] of next) url.searchParams.append(key, value)
  navigate(url.href, { transition: false })
}
