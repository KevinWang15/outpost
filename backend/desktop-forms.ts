// Outpost Desktop's session and proxy forms, run on the server with the web's own
// code (shared/sessionSettings.ts, shared/harnesses.ts, shared/proxies.ts), so the
// native app sends what was typed and shows what comes back.
import Type, { type Static } from 'typebox'
import { harnessIds, harnessLabel, previewStartCommand } from '../shared/harnesses'
import type { Session, SessionSettings } from '../shared/model'
import { proxyFormInput, proxyProblem, proxyTypes, type ProxyForm } from '../shared/proxies'
import { providerApis, providerFormInput, providerProblem, type ProviderForm } from '../shared/providers'
import {
  formSettings,
  launchDraft,
  newSessionInput,
  parseSource,
  readDraft,
  settingsOf,
} from '../shared/sessionSettings'
import { FieldError } from '../shared/errors'
import { AppError } from './errors'

const strict = { additionalProperties: false } as const
const text = (maxLength: number) => Type.String({ maxLength })
const tool = Type.Enum(harnessIds)

/** A launch draft as a form holds it (`LaunchDraftValues`). */
const draft = Type.Object(
  {
    instructions: text(32_000),
    model: text(200),
    mode: text(200),
    servers: text(64 * 1024),
    args: text(8192),
    env: Type.Array(Type.Object({ name: text(256), value: text(4096) }, strict), { maxItems: 64 }),
    proxy: text(64),
    provider: Type.Optional(text(64)),
  },
  strict,
)

const formFields = {
  name: text(256),
  tool,
  rootDir: text(4096),
  conversation: text(256),
  delivery: Type.Union([Type.Literal('auto'), Type.Literal('manual')]),
  draft,
}
/** Edit session's form as typed. */
const editForm = Type.Object(formFields, strict)
export type EditForm = Static<typeof editForm>

export const createForm = Type.Object(
  {
    requestId: Type.String({ pattern: '^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$' }),
    form: Type.Object(
      {
        name: text(256),
        tool,
        rootDir: text(4096),
        createDirectory: Type.Boolean(),
        draft,
        fork: Type.Optional(
          Type.Object({ session: Type.String({ maxLength: 64 }), branch: Type.Optional(text(256)) }, strict),
        ),
      },
      strict,
    ),
  },
  strict,
)
export type CreateForm = Static<typeof createForm>

export const saveForm = Type.Union([
  Type.Object({ revision: Type.Integer({ minimum: 1 }), form: editForm }, strict),
  Type.Object({ revision: Type.Integer({ minimum: 1 }), source: text(256 * 1024) }, strict),
])
export type SaveForm = Static<typeof saveForm>

export const startCommandForm = Type.Object(
  {
    tool,
    conversation: text(256),
    draft: Type.Object({ instructions: text(32_000), model: text(200), args: text(8192) }, strict),
  },
  strict,
)
export type StartCommandForm = Static<typeof startCommandForm>

export const sourceForm = Type.Object({ form: editForm }, strict)
export const readSourceForm = Type.Object({ source: text(256 * 1024) }, strict)

export const proxyForm = Type.Object(
  {
    form: Type.Object(
      {
        name: text(256),
        type: Type.Enum(proxyTypes),
        host: text(512),
        port: text(16),
        username: text(512),
        password: text(512),
        clearPassword: Type.Boolean(),
        tls: Type.Boolean(),
        skipTlsVerify: Type.Boolean(),
        noProxy: text(16 * 1024),
      },
      strict,
    ),
  },
  strict,
)

export const providerForm = Type.Object(
  {
    form: Type.Object(
      {
        name: text(256),
        api: Type.Enum(providerApis),
        baseUrl: text(2048),
        apiKey: text(4096),
        model: text(256),
        skipTlsVerify: Type.Optional(Type.Boolean()),
      },
      strict,
    ),
  },
  strict,
)

/** Reading a form fails only on what was typed: a 400, naming the field it can. */
function checked<T>(work: () => T): T {
  try {
    return work()
  } catch (error) {
    const field = error instanceof FieldError ? error.field : undefined
    throw new AppError((error as Error).message, 400, field ? { field } : {})
  }
}

/** Edit session's fields as the settings take them: trimmed; an empty conversation starts fresh. */
const editFields = (form: EditForm) => ({
  name: form.name.trim(),
  tool: form.tool,
  rootDir: form.rootDir.trim(),
  conversation: form.conversation.trim() || null,
  delivery: form.delivery,
})

/** Settings as the form shows them: its fields and launch draft. */
function formOf(settings: SessionSettings) {
  const { env, ...rest } = launchDraft(settings)
  return {
    name: settings.name,
    tool: settings.tool,
    rootDir: settings.rootDir,
    conversation: settings.conversation ?? '',
    delivery: settings.delivery,
    draft: { ...rest, env: env.map(({ name, value }) => ({ name, value })) },
  }
}

/** Edit session's form for a session, with the conversations each tool would
 * resume here (the latest still here) and every one it has had, newest first. */
export function editSessionForm(session: Session) {
  const conversations: Record<string, string> = {}
  for (const item of session.conversations) if (!item.movedTo) conversations[item.tool] = item.id
  conversations[session.tool] = session.conversation ?? ''
  const remembered: Record<string, string[]> = {}
  for (const item of [...session.conversations].reverse()) (remembered[item.tool] ??= []).push(item.id)
  return { revision: session.config.revision, form: formOf(settingsOf(session)), conversations, remembered }
}

/** What saving a form changes: the settings it says, checked. */
export function savedSettings(body: SaveForm): SessionSettings {
  return checked(() =>
    'source' in body
      ? parseSource(body.source)
      : formSettings(editFields(body.form), { ...body.form.draft, provider: body.form.draft.provider ?? '' }),
  )
}

/** What a running session's restart prompt shows after a save. */
export function saveResult(saved: Session, restart: boolean) {
  return {
    name: saved.name,
    tool: saved.tool,
    toolLabel: harnessLabel(saved.tool),
    rootDir: saved.rootDir,
    restart: restart && saved.driver !== null,
    command: previewStartCommand(saved.tool, saved.config, saved.conversation).command,
    working: ['working', 'waiting'].includes(saved.activity.state),
  }
}

export function newSession(form: CreateForm['form']) {
  const { draft: values, fork, ...fields } = form
  return checked(() =>
    newSessionInput(
      {
        ...fields,
        name: fields.name.trim(),
        rootDir: fields.rootDir.trim(),
        ...(fork
          ? { fork: { session: fork.session, ...(fork.branch?.trim() ? { branch: fork.branch.trim() } : {}) } }
          : {}),
      },
      { ...values, provider: values.provider ?? '' },
    ),
  )
}

export function startCommand(body: StartCommandForm) {
  return previewStartCommand(
    body.tool,
    {
      instructions: body.draft.instructions.trim() || null,
      model: body.draft.model.trim() || null,
      args: body.draft.args,
    },
    body.conversation.trim() || null,
  )
}

/** Edit source: the form's settings as the web's Edit source shows them, unchecked. */
export function sessionSource(form: EditForm) {
  return checked(() =>
    JSON.stringify(
      { ...editFields(form), ...readDraft({ ...form.draft, provider: form.draft.provider ?? '' }) },
      null,
      2,
    ),
  )
}

export const readSource = (source: string) => checked(() => formOf(parseSource(source)))

/** A proxy form as the machine's proxies take it, or a 400 saying what is wrong. */
export function proxyInput(form: ProxyForm, editing: boolean) {
  const input = proxyFormInput(form, editing)
  const problem = proxyProblem(input)
  if (problem) throw new AppError(problem, 400)
  return input
}

/** A provider form as the machine's providers take it, or a 400 saying what is wrong. */
export function providerInput(
  form: Omit<ProviderForm, 'skipTlsVerify'> & { skipTlsVerify?: boolean },
  editing: boolean,
) {
  const input = providerFormInput({ ...form, skipTlsVerify: Boolean(form.skipTlsVerify) }, editing)
  const problem = providerProblem(input, editing)
  if (problem) throw new AppError(problem, 400)
  return input
}
