import { useEffect, useReducer, useState } from 'react'
import { LoaderCircle, Plus } from 'lucide-react'
import type { Target, TargetInput } from '../shared/model'
import { pagePaths } from '../shared/pages'
import { OnboardingBanner } from './onboarding/OnboardingBanner'
import { replaceUrl } from './router'
import { SidebarBody } from './ui/AppSidebar'
import { Link } from './ui/Link'
import { getCachedTargets, setCachedTargets } from './workspace/cache'
import HistoryPanel from './workspace/HistoryPanel'
import { address } from './workspace/labels'
import { MachineIcon } from './workspace/MachineMethodFields'
import TargetDialog from './workspace/TargetDialog'
import TargetView from './workspace/TargetView'
import { useWorkspace } from './workspace/useWorkspace'

interface Workspace {
  targets: Target[] | null
  selected: string
  visit: number
}
type Action =
  | { type: 'loaded'; targets: Target[] }
  | { type: 'select'; id: string }
  | { type: 'added' | 'updated'; target: Target }
  | { type: 'removed'; id: string }

function pickSelected(targets: Target[], current: string): string {
  const requested = new URLSearchParams(window.location.search).get('target')
  if (requested && targets.some(target => target.id === requested)) return requested
  if (current && targets.some(target => target.id === current)) return current
  return targets[0]?.id ?? ''
}

// Navigation and machine changes live together so late responses cannot undo newer choices.
function reducer(state: Workspace, action: Action): Workspace {
  const targets = state.targets ?? []
  switch (action.type) {
    case 'loaded':
      return {
        ...state,
        targets: action.targets,
        selected: pickSelected(action.targets, state.selected),
      }
    case 'select':
      return { ...state, selected: action.id, visit: state.visit + 1 }
    case 'added':
      return { targets: [...targets, action.target], selected: action.target.id, visit: state.visit + 1 }
    case 'updated':
      return { ...state, targets: targets.map(target => (target.id === action.target.id ? action.target : target)) }
    case 'removed': {
      const remaining = targets.filter(target => target.id !== action.id)
      return {
        targets: remaining,
        selected: state.selected === action.id ? (remaining[0]?.id ?? '') : state.selected,
        visit: state.visit + 1,
      }
    }
  }
}

function initialWorkspace(accountKey: string): Workspace {
  const cached = getCachedTargets(accountKey)
  return {
    targets: cached,
    selected: cached ? pickSelected(cached, '') : '',
    visit: 0,
  }
}

export default function App() {
  const { api, accountKey, can, remote } = useWorkspace()
  const [{ targets, selected, visit }, dispatch] = useReducer(reducer, accountKey, initialWorkspace)
  const [error, setError] = useState('')
  const [attempt, retry] = useReducer((n: number) => n + 1, 0)
  // Chat links here with ?add=1 to add a machine.
  const [adding, setAdding] = useState(
    () => can.manageMachines && new URLSearchParams(window.location.search).has('add'),
  )
  const target = targets?.find(item => item.id === selected)

  useEffect(() => {
    document.title = 'Outpost'
  }, [])

  useEffect(() => {
    const controller = new AbortController()
    api<Target[]>('/targets', 'GET', undefined, controller.signal).then(
      items => {
        if (controller.signal.aborted) return
        dispatch({ type: 'loaded', targets: items })
      },
      problem => {
        if (!controller.signal.aborted) setError(problem.message)
      },
    )
    return () => controller.abort()
  }, [accountKey, api, attempt])

  useEffect(() => {
    if (!targets) return
    setCachedTargets(accountKey, targets)
  }, [accountKey, targets])

  useEffect(() => {
    if (remote || !targets) return
    const url = new URL(window.location.href)
    url.searchParams.delete('add')
    if (selected) url.searchParams.set('target', selected)
    else url.searchParams.delete('target')
    replaceUrl(`${url.pathname}${url.search}${url.hash}`)
  }, [targets, selected, remote])

  return (
    <>
      <SidebarBody>
        <div className="sidebar-heading">
          <span>Machines</span>
          {can.manageMachines && (
            <button
              className="icon-button"
              aria-label="Add a machine"
              title="Add a machine"
              disabled={!targets}
              onClick={() => setAdding(true)}
            >
              <Plus size={16} />
            </button>
          )}
        </div>
        <nav aria-label="Machines">
          {targets?.map(item => (
            <button
              key={item.id}
              className={`nav-item ${item.id === selected ? 'active' : ''}`}
              aria-current={item.id === selected ? 'page' : undefined}
              onClick={() => dispatch({ type: 'select', id: item.id })}
            >
              <MachineIcon kind={item.kind} size={16} />
              <span>
                <strong>{item.name}</strong>
                <small>{address(item)}</small>
              </span>
            </button>
          ))}
        </nav>
      </SidebarBody>
      <main className="content">
        {/* Without machines the welcome below already points to the guide. */}
        {!remote && Boolean(targets?.length) && <OnboardingBanner />}
        {Boolean(targets?.length) && <HistoryPanel />}
        {error && (
          <p className="banner error" role="alert">
            {error}{' '}
            <button
              className="link"
              onClick={() => {
                setError('')
                retry()
              }}
            >
              Retry
            </button>
          </p>
        )}
        {!targets ? (
          !error && (
            <div className="empty page-empty">
              <LoaderCircle className="spin" size={20} />
            </div>
          )
        ) : target ? (
          <TargetView
            key={`${target.id}:${visit}`}
            target={target}
            onUpdated={updated => dispatch({ type: 'updated', target: updated })}
            onRemoved={removed => dispatch({ type: 'removed', id: removed.id })}
          />
        ) : !can.manageMachines ? (
          <div className="empty page-empty">
            <h2>No machines on this server</h2>
          </div>
        ) : (
          <section className="welcome">
            <img src="/outpost.svg" width="48" height="48" alt="" />
            <h1>Run your coding agents on your own machines</h1>
            <p>
              Add the machine where you work, then choose a project and a coding tool. Your sessions keep running on
              that machine when you disconnect.
            </p>
            <div className="welcome-actions">
              <button className="button primary" onClick={() => setAdding(true)}>
                <Plus size={15} />
                Add a machine
              </button>
              <Link className="button" href={pagePaths.onboarding}>
                Getting started guide
              </Link>
            </div>
            <ol className="steps">
              <li>
                <strong>Add a machine</strong>
                <span>Choose how Outpost connects to the machine that runs your sessions.</span>
              </li>
              <li>
                <strong>Create a session</strong>
                <span>Pick a coding tool and a project directory.</span>
              </li>
              <li>
                <strong>Connect to your session</strong>
                <span>Open the terminal in your browser or Outpost Desktop.</span>
              </li>
            </ol>
          </section>
        )}
      </main>
      {adding && (
        <TargetDialog
          onClose={() => setAdding(false)}
          onSave={async input => {
            const target = await api<Target>('/targets', 'POST', input as TargetInput)
            dispatch({ type: 'added', target })
            setAdding(false)
          }}
        />
      )}
    </>
  )
}
