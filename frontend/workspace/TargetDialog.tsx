import { useEffect, useRef, useState, type FormEvent } from 'react'
import { ArrowLeft, ArrowRight } from 'lucide-react'
import type { Environment, MachineMethodOption, Target, TargetInput, TargetUpdate } from '../../shared/model'
import { useWorkspace } from './useWorkspace'
import { useAuth } from '../auth/useAuth'
import { Dialog } from '../ui/Dialog'
import { useShowError } from '../ui/error-context'
import MachineSetupGuide from './MachineSetupGuide'
import { MethodFields } from './MachineMethodFields'
import {
  buildMethodInput,
  machineMethod,
  methodDirectAdd,
  remoteMachineMethods,
  type MachineKind,
} from './machineMethods'

/** Add a target, or rename an existing one. */
export default function TargetDialog({
  target,
  onSave,
  onClose,
}: {
  target?: Target
  onSave: (input: TargetInput | TargetUpdate) => Promise<void>
  onClose: () => void
}) {
  const { api, remote } = useWorkspace()
  const [hosted, setHosted] = useState(useAuth().mode === 'hosted' && !remote)
  const [discoveredMethods, setDiscoveredMethods] = useState<readonly MachineMethodOption[] | null>(
    hosted ? remoteMachineMethods : null,
  )
  const [selectedKind, setSelectedKind] = useState<MachineKind | null>(null)
  const methods = discoveredMethods && discoveredMethods.length > 0 ? discoveredMethods : remoteMachineMethods
  const activeOption = methods.find(option => option.kind === selectedKind) ?? methods[0]
  const kind = target?.kind ?? activeOption.kind
  const checkingDefault = !hosted && discoveredMethods === null && selectedKind === null
  const [choosing, setChoosing] = useState(!target)
  const [draft, setDraft] = useState<Record<string, string>>({})
  const form = useRef<HTMLFormElement>(null)
  const guide = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (choosing) guide.current?.querySelector<HTMLButtonElement>('[aria-selected="true"]')?.focus()
    else form.current?.querySelector<HTMLElement>('input[name="name"], select[name="distro"]')?.focus()
  }, [choosing])

  useEffect(() => {
    const tablist = guide.current?.querySelector('[role="tablist"]')
    if (choosing && tablist?.contains(document.activeElement)) {
      tablist.querySelector<HTMLButtonElement>('[aria-selected="true"]')?.focus()
    }
  }, [choosing, kind])

  function back() {
    if (form.current) {
      const fields = Object.fromEntries(new FormData(form.current)) as Record<string, string>
      setDraft(previous => ({ ...previous, ...fields }))
    }
    setChoosing(true)
  }

  const [busy, setBusy] = useState(false)
  const showError = useShowError()
  useEffect(() => {
    if (target || hosted) return
    const controller = new AbortController()
    api<Environment>('/environment', 'GET', undefined, controller.signal).then(
      environment => {
        setHosted(environment.mode === 'hosted')
        setDiscoveredMethods(environment.methods)
      },
      () => {
        if (!controller.signal.aborted) setDiscoveredMethods(remoteMachineMethods)
      },
    )
    return () => controller.abort()
  }, [api, hosted, target])

  async function save(input: TargetInput | TargetUpdate) {
    if (busy) return
    setBusy(true)
    try {
      await onSave(input)
    } catch (problem) {
      setBusy(false)
      showError(target ? 'Could not save the machine' : 'Could not add the machine', problem)
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const data = new FormData(event.currentTarget)
    if (target) return save({ name: String(data.get('name') ?? '').trim() })
    return save(buildMethodInput(activeOption.kind, data))
  }

  const directAdd = choosing ? methodDirectAdd(activeOption) : undefined

  return (
    <Dialog
      title={target ? `Edit ${target.name}` : 'Add a machine'}
      busy={busy}
      onClose={onClose}
      size={choosing ? 'large' : 'medium'}
      className={target ? '' : 'machine-wizard'}
      description={
        target
          ? undefined
          : choosing
            ? 'Choose a connection method'
            : `Step 2 of 2 · ${machineMethod(kind).stepTitle} details`
      }
      footer={
        <>
          <button
            className={target || choosing ? 'button' : 'button push-left'}
            type="button"
            disabled={busy}
            onClick={target || choosing ? onClose : back}
          >
            {target || choosing ? (
              'Cancel'
            ) : (
              <>
                <ArrowLeft size={15} />
                Back
              </>
            )}
          </button>
          {choosing ? (
            <button
              key="continue"
              className="button primary"
              type="button"
              disabled={checkingDefault || busy}
              onClick={() => {
                if (directAdd) return void save(directAdd.createInput())
                setSelectedKind(activeOption.kind)
                setChoosing(false)
              }}
            >
              {directAdd ? (
                busy ? (
                  directAdd.busyLabel
                ) : (
                  directAdd.buttonLabel
                )
              ) : (
                <>
                  Continue <ArrowRight size={15} />
                </>
              )}
            </button>
          ) : (
            <button key="save" className="button primary" type="submit" form="target-form" disabled={busy}>
              {busy ? 'Saving…' : target ? 'Save' : 'Add machine'}
            </button>
          )}
        </>
      }
    >
      {choosing ? (
        <div ref={guide}>
          <MachineSetupGuide
            methods={methods}
            selected={activeOption.kind}
            hosted={hosted}
            onSelect={setSelectedKind}
          />
        </div>
      ) : (
        <form ref={form} id="target-form" className="form" onSubmit={submit}>
          {target ? (
            <label className="field">
              <span className="label">Name</span>
              <input name="name" required maxLength={80} defaultValue={target.name} placeholder="dev-box" />
            </label>
          ) : (
            <MethodFields option={activeOption} draft={draft} hosted={hosted} />
          )}
        </form>
      )}
    </Dialog>
  )
}
