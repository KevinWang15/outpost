import { useState, type FormEvent } from 'react'
import * as Menu from '@radix-ui/react-dropdown-menu'
import { ArrowRight, Check, ChevronDown, Layers3, ListFilter, Search, Signal, X, type LucideIcon } from 'lucide-react'
import type { LogKind } from '../types/generated/LogKind'
import type { LogLevel } from '../types/generated/LogLevel'
import FieldFilters from './FieldFilters'
import { navigateToFilters, type LogFilters } from './filters'

const logKinds: { value: LogKind; label: string }[] = [
  { value: 'agent', label: 'Agent status' },
  { value: 'message', label: 'Messages' },
  { value: 'session', label: 'Sessions' },
  { value: 'machine', label: 'Machines' },
  { value: 'channel', label: 'Channels' },
  { value: 'schedule', label: 'Schedules' },
  { value: 'terminal', label: 'Terminals' },
  { value: 'webhook', label: 'Webhooks' },
]

const levels: { value: LogLevel; label: string }[] = [
  { value: 'info', label: 'Info' },
  { value: 'warning', label: 'Warning' },
  { value: 'error', label: 'Error' },
]

const warningsPreset: { label: string; values: LogLevel[] } = {
  label: 'Warnings and errors',
  values: ['warning', 'error'],
}

function Facet<T extends string>({
  name,
  all,
  icon: Icon,
  options,
  selected = [],
  preset,
  onChange,
}: {
  name: string
  all: string
  icon: LucideIcon
  options: { value: T; label: string }[]
  selected?: T[]
  preset?: { label: string; values: T[] }
  onChange: (values: T[] | undefined) => void
}) {
  const choices = [
    ...options,
    ...selected.filter(value => !options.some(o => o.value === value)).map(value => ({ value, label: String(value) })),
  ]
  const matchesPreset =
    preset && selected.length === preset.values.length && preset.values.every(value => selected.includes(value))
  const labels = choices.filter(o => selected.includes(o.value)).map(o => o.label)
  const selection = labels.length > 2 ? `${labels[0]} +${labels.length - 1}` : labels.join(', ')
  const summary = matchesPreset ? preset.label : selection || all

  function toggle(value: T) {
    const values = choices
      .map(o => o.value)
      .filter(item => (item === value ? !selected.includes(item) : selected.includes(item)))
    onChange(values.length && values.length !== choices.length ? values : undefined)
  }

  return (
    <Menu.Root modal={false}>
      <Menu.Trigger asChild>
        <button
          className="log-facet"
          data-active={Boolean(selected.length)}
          aria-label={`${name}: ${summary}`}
          title={labels.join(', ') || all}
        >
          <Icon size={15} /> <span>{summary}</span> <ChevronDown size={13} />
        </button>
      </Menu.Trigger>
      <Menu.Portal>
        <Menu.Content
          className="menu log-facet-menu"
          aria-label={name}
          align="start"
          sideOffset={5}
          collisionPadding={10}
        >
          <Menu.Label className="log-menu-label">{name}</Menu.Label>
          <Menu.CheckboxItem
            className="menu-item"
            checked={!selected.length}
            onCheckedChange={() => onChange(undefined)}
          >
            <span className="log-menu-check">
              <Menu.ItemIndicator>
                <Check size={14} />
              </Menu.ItemIndicator>
            </span>
            {all}
          </Menu.CheckboxItem>
          {preset && (
            <Menu.CheckboxItem
              className="menu-item"
              checked={Boolean(matchesPreset)}
              onCheckedChange={() => onChange(matchesPreset ? undefined : preset.values)}
            >
              <span className="log-menu-check">
                <Menu.ItemIndicator>
                  <Check size={14} />
                </Menu.ItemIndicator>
              </span>
              {preset.label}
            </Menu.CheckboxItem>
          )}
          <Menu.Separator className="menu-separator" />
          {choices.map(({ value, label }) => (
            <Menu.CheckboxItem
              key={value}
              className="menu-item"
              checked={selected.includes(value)}
              onSelect={e => e.preventDefault()}
              onCheckedChange={() => toggle(value)}
            >
              <span className="log-menu-check">
                <Menu.ItemIndicator>
                  <Check size={14} />
                </Menu.ItemIndicator>
              </span>
              {label}
            </Menu.CheckboxItem>
          ))}
        </Menu.Content>
      </Menu.Portal>
    </Menu.Root>
  )
}

export default function LogFiltersBar({ filters }: { filters: LogFilters }) {
  const text = filters.text ?? ''
  const active = Object.keys(filters).length > 0
  const [draft, setDraft] = useState(text)
  const [applied, setApplied] = useState(text)
  if (applied !== text) {
    setApplied(text)
    setDraft(text)
  }
  function submit(e: FormEvent) {
    e.preventDefault()
    setDraft(draft.trim())
    navigateToFilters({ ...filters, text: draft.trim() || undefined })
  }
  return (
    <section className="log-filters" aria-label="Activity filters">
      <form className="log-search" role="search" onSubmit={submit}>
        <Search size={18} aria-hidden="true" />
        <input
          aria-label="Search log messages"
          placeholder="Search log messages…"
          value={draft}
          onChange={e => setDraft(e.target.value)}
        />
        {(draft || text) && (
          <button
            type="button"
            className="log-search-clear"
            aria-label="Clear search"
            onClick={() => {
              setDraft('')
              navigateToFilters({ ...filters, text: undefined })
            }}
          >
            <X size={15} />
          </button>
        )}
        <button type="submit" className="log-search-submit">
          Search <ArrowRight size={13} />
        </button>
      </form>
      <div className="log-filter-row">
        <Facet<string>
          name="Activity types"
          all="All activity"
          icon={Layers3}
          options={logKinds}
          selected={filters.kinds}
          onChange={kinds => navigateToFilters({ ...filters, kinds })}
        />
        <Facet<LogLevel>
          name="Severity"
          all="All levels"
          icon={Signal}
          options={levels}
          selected={filters.levels}
          preset={warningsPreset}
          onChange={levels => navigateToFilters({ ...filters, levels })}
        />
        <FieldFilters
          key={JSON.stringify(filters.fields)}
          fields={filters.fields}
          onChange={fields => navigateToFilters({ ...filters, fields })}
        />
        {active && (
          <button
            className="log-reset"
            onClick={() => {
              setDraft('')
              navigateToFilters({})
            }}
          >
            <ListFilter size={14} /> Clear filters
          </button>
        )}
      </div>
    </section>
  )
}
