import { Fragment, useId, type KeyboardEvent } from 'react'
import { ArrowLeft, ArrowRight } from 'lucide-react'
import type { MachineMethodOption } from '../../shared/model'
import { machineMethod, methodGuide, type MachineKind } from './machineMethods'

export default function MachineSetupGuide({
  methods,
  selected,
  hosted,
  onSelect,
}: {
  methods: readonly MachineMethodOption[]
  selected: MachineKind
  hosted: boolean
  onSelect: (kind: MachineKind) => void
}) {
  const id = useId()
  const active = methods.find(option => option.kind === selected) ?? methods[0]
  const description = methodGuide(active, hosted)
  const { nodes, local, lastArrow = 'right' } = description.route

  function navigate(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const next = {
      ArrowRight: (index + 1) % methods.length,
      ArrowDown: (index + 1) % methods.length,
      ArrowLeft: (index + methods.length - 1) % methods.length,
      ArrowUp: (index + methods.length - 1) % methods.length,
      Home: 0,
      End: methods.length - 1,
    }[event.key]
    if (next === undefined) return
    event.preventDefault()
    const nextKind = methods[next].kind
    onSelect(nextKind)
    document.getElementById(id + nextKind)?.focus()
  }

  return (
    <div className="machine-guide">
      <div className="machine-methods" role="tablist" aria-label="Connection method">
        {methods.map((option, index) => {
          const spec = machineMethod(option.kind)
          const Icon = spec.tabIcon
          const isSelected = option.kind === active.kind
          return (
            <button
              key={option.kind}
              id={id + option.kind}
              type="button"
              role="tab"
              aria-selected={isSelected}
              aria-controls={id + '-panel'}
              tabIndex={isSelected ? 0 : -1}
              onClick={() => onSelect(option.kind)}
              onKeyDown={event => navigate(event, index)}
            >
              <Icon size={17} aria-hidden="true" />
              {spec.tabLabel}
            </button>
          )
        })}
      </div>
      <section
        role="tabpanel"
        id={id + '-panel'}
        aria-labelledby={id + active.kind}
        tabIndex={0}
        className="machine-guide-panel"
      >
        <h3>{description.title}</h3>
        <p>{description.when}</p>
        <div className={`machine-path${local ? ' machine-path-local' : ''}`}>
          <div className={`machine-route${nodes.length === 2 ? ' machine-route-direct' : ''}`} aria-hidden="true">
            {nodes.map((node, index) => {
              const Icon = node.icon
              const isLast = index === nodes.length - 1
              const Arrow = index === nodes.length - 2 && lastArrow === 'left' ? ArrowLeft : ArrowRight
              return (
                <Fragment key={node.label}>
                  <span>
                    <Icon size={18} />
                    {node.label}
                  </span>
                  {!isLast && <Arrow size={15} />}
                </Fragment>
              )
            })}
          </div>
        </div>
        <dl>
          <div>
            <dt>What you need</dt>
            <dd>{description.needs}</dd>
          </div>
          <div>
            <dt>After adding</dt>
            <dd>{description.next}</dd>
          </div>
        </dl>
      </section>
    </div>
  )
}
