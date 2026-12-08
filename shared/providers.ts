// 3rd-party model providers a machine defines for its sessions' coding tools.
// Each provider holds a base URL, an API token, its wire protocol, and an optional
// default model ID. Stored owner-only on the machine; clients never see tokens.
import Type, { type Static } from 'typebox'
import { Value } from 'typebox/value'

export const providerApis = ['anthropic', 'openai-responses', 'openai-completions', 'gemini'] as const
export type ProviderApi = (typeof providerApis)[number]
export const providerApiLabels: Record<ProviderApi, string> = {
  anthropic: 'Anthropic (Messages)',
  'openai-responses': 'OpenAI (Responses)',
  'openai-completions': 'OpenAI (Chat Completions)',
  gemini: 'Google Gemini',
}

/** How sessions and clients name a provider. */
export const providerIdPattern = /^[0-9a-f]{32}$/
export const providerId = Type.String({ pattern: providerIdPattern.source })

/** A provider as a session form lists it. */
export interface ProviderChoice {
  id: string
  name: string
  api: ProviderApi
}

export const maxProviders = 32

const plain = (maxLength: number) => Type.String({ minLength: 1, maxLength, pattern: '^[^\\u0000-\\u001f\\u007f]+$' })
const baseUrl = Type.String({ minLength: 1, maxLength: 2048, pattern: '^https?://[^\\s\\u0000-\\u001f\\u007f]+$' })
const fields = {
  name: Type.String({ minLength: 1, maxLength: 80, pattern: '^(?=.*\\S)[^\\u0000-\\u001f\\u007f]+$' }),
  api: Type.Enum(providerApis),
  baseUrl,
  model: Type.Union([plain(200), Type.Null()]),
}
const strict = { additionalProperties: false } as const

/** A provider as the machine stores it, API token included. */
export const providerSchema = Type.Object({ id: providerId, ...fields, apiKey: plain(4096) }, strict)
export type Provider = Static<typeof providerSchema>

/** A provider as clients see it: never the API token. */
export type ProviderView = Omit<Provider, 'apiKey'> & { hasApiKey: boolean }

/** Adding or changing a provider. A missing apiKey on edit keeps the stored token. */
export const providerInputSchema = Type.Object({ ...fields, apiKey: Type.Optional(plain(4096)) }, strict)
export type ProviderInput = Static<typeof providerInputSchema>

export const providerView = ({ apiKey, ...provider }: Provider): ProviderView => ({
  ...provider,
  hasApiKey: apiKey.length > 0,
})

/** Add or Edit provider as typed, in the web's dialog and Outpost Desktop's form alike. */
export interface ProviderForm {
  name: string
  api: ProviderApi
  baseUrl: string
  apiKey: string
  model: string
}

/** What a provider form saves. On an edit, an empty API key field keeps the stored token. */
export function providerFormInput(form: ProviderForm, editing: boolean): ProviderInput {
  const apiKey = form.apiKey.trim()
  return {
    name: form.name.trim(),
    api: form.api,
    baseUrl: form.baseUrl.trim(),
    model: form.model.trim() || null,
    ...(apiKey ? { apiKey } : editing ? {} : { apiKey: '' }),
  }
}

/** A provider in one line, as both apps list it. */
export function providerSummary(provider: ProviderView) {
  return [
    providerApiLabels[provider.api],
    provider.baseUrl,
    ...(provider.model ? [`model ${provider.model}`] : []),
  ].join(' · ')
}

/** Whether a string is a valid http(s) URL with a non-empty hostname. */
function validHttpUrl(raw: string): boolean {
  try {
    const parsed = new URL(raw)
    return (parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname.length > 0
  } catch {
    return false
  }
}

/** What is wrong with a provider input, in words, or null. */
export function providerProblem(value: unknown, editing = false): string | null {
  if (Value.Check(providerInputSchema, value)) {
    const input = value as ProviderInput
    if (!validHttpUrl(input.baseUrl)) return 'Enter a valid http:// or https:// base URL.'
    if (!editing && !input.apiKey) return 'Enter an API token.'
    return null
  }
  const error = [...Value.Errors(providerInputSchema, value)][0]
  const field = error?.instancePath.split('/')[1]
  switch (field) {
    case 'name':
      return 'Enter a name of up to 80 characters.'
    case 'api':
      return 'Choose a valid API protocol.'
    case 'baseUrl':
      return 'Enter a valid http:// or https:// base URL.'
    case 'apiKey':
      return 'Enter an API token of up to 4,096 characters, without control characters.'
    case 'model':
      return 'Model IDs are up to 200 characters, without control characters.'
    default:
      return 'These provider settings are not valid.'
  }
}
