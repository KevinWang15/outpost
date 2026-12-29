/** Reusable session templates with optional Liquid-style (`{{ var | filter: arg }}`)
 * interpolation and full `change-case` filter support.
 *
 * Kept in exact lockstep with `crates/outpost-protocol/src/template.rs`. */
import type { HarnessId } from './harnesses'
import { envRow, launchDraft, type LaunchDraft } from './sessionSettings'

export interface SessionTemplateEnvVar {
  name: string
  value: string
}

export interface SessionTemplateFields {
  targetId?: string
  sessionName: string
  tool?: HarnessId
  rootDir: string
  instructions: string
  model: string
  contextWindow: string
  reasoningEffort: string
  mode: string
  mcpServers: string
  args: string
  env: SessionTemplateEnvVar[]
  proxy?: string
  provider?: string
}

export interface SessionTemplateInput {
  name: string
  description: string
  fields: SessionTemplateFields
}

export interface SessionTemplate {
  id: string
  name: string
  description: string
  fields: SessionTemplateFields
  /** Auto-resolved unique Liquid variables across `fields`, in first-appearance order. */
  variables: string[]
  createdAt: string
  updatedAt: string
}

/** Shared controlled draft state for New Session, Fork Session, and Template Editing forms. */
export interface SessionFormDraft {
  name: string
  tool: HarnessId | ''
  rootDir: string
  launch: LaunchDraft
}

export function emptyTemplateFields(): SessionTemplateFields {
  return {
    sessionName: '',
    rootDir: '',
    instructions: '',
    model: '',
    contextWindow: '',
    reasoningEffort: '',
    mode: '',
    mcpServers: '',
    args: '',
    env: [],
  }
}

export function emptySessionFormDraft(tool: HarnessId | '' = ''): SessionFormDraft {
  return {
    name: '',
    tool,
    rootDir: '',
    launch: launchDraft(),
  }
}

export function draftToTemplateFields(draft: SessionFormDraft, targetId?: string | null): SessionTemplateFields {
  const fields: SessionTemplateFields = {
    sessionName: draft.name.trim(),
    rootDir: draft.rootDir.trim(),
    instructions: draft.launch.instructions,
    model: draft.launch.model.trim(),
    contextWindow: draft.launch.contextWindow.trim(),
    reasoningEffort: draft.launch.reasoningEffort.trim(),
    mode: draft.launch.mode.trim(),
    mcpServers: draft.launch.servers,
    args: draft.launch.args,
    env: draft.launch.env
      .map(row => ({ name: row.name.trim(), value: row.value }))
      .filter(row => row.name !== '' || row.value !== ''),
  }
  if (targetId) fields.targetId = targetId
  if (draft.tool) fields.tool = draft.tool
  if (draft.launch.proxy) fields.proxy = draft.launch.proxy
  if (draft.launch.provider) fields.provider = draft.launch.provider
  return fields
}

export function templateFieldsToDraft(
  fields: SessionTemplateFields,
  options?: {
    availableTools?: readonly HarnessId[]
    fallbackTool?: HarnessId | ''
    availableProxyIds?: readonly string[] | null
    availableProviderIds?: readonly string[] | null
  },
): SessionFormDraft {
  let tool: HarnessId | '' = fields.tool ?? ''
  if (options?.availableTools) {
    if (!tool || !options.availableTools.includes(tool)) {
      tool = options.fallbackTool ?? options.availableTools[0] ?? ''
    }
  }
  let proxy = fields.proxy ?? ''
  if (proxy && options?.availableProxyIds && !options.availableProxyIds.includes(proxy)) {
    proxy = ''
  }
  let provider = fields.provider ?? ''
  if (provider && options?.availableProviderIds && !options.availableProviderIds.includes(provider)) {
    provider = ''
  }
  return {
    name: fields.sessionName,
    tool,
    rootDir: fields.rootDir,
    launch: {
      instructions: fields.instructions,
      model: fields.model,
      contextWindow: fields.contextWindow,
      reasoningEffort: fields.reasoningEffort,
      mode: fields.mode,
      servers: fields.mcpServers,
      args: fields.args,
      env: fields.env.map(row => envRow(row.name, row.value)),
      proxy,
      provider,
    },
  }
}

/** Merge a rendered template into an existing New Session form draft. */
export function applyRenderedTemplateToDraft(
  current: SessionFormDraft,
  rendered: SessionTemplateFields,
  options?: {
    availableTools?: readonly HarnessId[]
    availableProxyIds?: readonly string[] | null
    availableProviderIds?: readonly string[] | null
  },
): { draft: SessionFormDraft; warnings: string[] } {
  const warnings: string[] = []
  let tool: HarnessId | '' = current.tool
  if (rendered.tool) {
    if (!options?.availableTools || options.availableTools.includes(rendered.tool)) {
      tool = rendered.tool
    } else {
      warnings.push(`Template prefers ${rendered.tool}, which is not installed on this machine.`)
    }
  }
  let proxy = rendered.proxy ?? ''
  if (proxy && options?.availableProxyIds && !options.availableProxyIds.includes(proxy)) {
    proxy = ''
    warnings.push('Template proxy is not configured on this machine; using No proxy.')
  }
  let provider = rendered.provider ?? ''
  if (provider && options?.availableProviderIds && !options.availableProviderIds.includes(provider)) {
    provider = ''
    warnings.push('Template provider is not configured on this machine; using Default.')
  }
  return {
    draft: {
      name: rendered.sessionName,
      tool,
      rootDir: rendered.rootDir,
      launch: {
        instructions: rendered.instructions,
        model: rendered.model,
        contextWindow: rendered.contextWindow,
        reasoningEffort: rendered.reasoningEffort,
        mode: rendered.mode,
        servers: rendered.mcpServers,
        args: rendered.args,
        env: rendered.env.map(row => envRow(row.name, row.value)),
        proxy,
        provider,
      },
    },
    warnings,
  }
}

// ============================================================================
// Liquid-style Template Parser & Evaluator + change-case Filters
// ============================================================================

type BaseExpr = { kind: 'var'; name: string } | { kind: 'lit'; value: string }

interface FilterCall {
  name: string
  args: string[]
}

interface ParsedExpr {
  base: BaseExpr
  filters: FilterCall[]
}

type Token =
  | { kind: 'lit'; text: string }
  | { kind: 'expr'; raw: string; trimLeft: boolean; trimRight: boolean; parsed: ParsedExpr }

type EvalValue = { kind: 'str'; value: string } | { kind: 'list'; value: string[] }

const RESERVED_LITERALS = new Set(['true', 'false', 'nil', 'null', 'empty', 'blank'])
const NULLISH_LITERALS = new Set(['nil', 'null', 'empty', 'blank'])
const NUMBER_RE = /^-?\d+(?:\.\d+)?$/
const VAR_NAME_RE = /^[A-Za-z_][A-Za-z0-9_.-]*$/
const LETTER_RE = /^\p{L}$/u
const DIGIT_RE = /^\p{N}$/u
const LOWER_RE = /^\p{Ll}$/u
const UPPER_RE = /^\p{Lu}$/u

function isValidVarName(s: string): boolean {
  if (!s || RESERVED_LITERALS.has(s)) return false
  if (s.endsWith('.') || s.includes('..')) return false
  return VAR_NAME_RE.test(s)
}

function unquoteString(s: string): string | null {
  if (s.length < 2) return null
  const quote = s[0]
  if ((quote !== "'" && quote !== '"') || s[s.length - 1] !== quote) return null
  const inner = s.slice(1, -1)
  let out = ''
  for (let i = 0; i < inner.length; i++) {
    const c = inner[i]!
    if (c === '\\') {
      if (i + 1 >= inner.length) return null
      const next = inner[++i]!
      switch (next) {
        case 'n':
          out += '\n'
          break
        case 'r':
          out += '\r'
          break
        case 't':
          out += '\t'
          break
        case '\\':
          out += '\\'
          break
        case "'":
          out += "'"
          break
        case '"':
          out += '"'
          break
        default:
          out += '\\' + next
          break
      }
    } else if (c === quote) {
      return null
    } else {
      out += c
    }
  }
  return out
}

function splitUnquoted(input: string, delim: string): string[] {
  const parts: string[] = []
  let current = ''
  let quote: string | null = null
  let escaped = false
  for (let i = 0; i < input.length; i++) {
    const c = input[i]!
    if (quote !== null) {
      current += c
      if (escaped) escaped = false
      else if (c === '\\') escaped = true
      else if (c === quote) quote = null
    } else if (c === "'" || c === '"') {
      quote = c
      current += c
    } else if (c === delim) {
      parts.push(current)
      current = ''
    } else {
      current += c
    }
  }
  parts.push(current)
  return parts
}

function splitOnceUnquoted(input: string, delim: string): [string, string] | null {
  let quote: string | null = null
  let escaped = false
  for (let i = 0; i < input.length; i++) {
    const c = input[i]!
    if (quote !== null) {
      if (escaped) escaped = false
      else if (c === '\\') escaped = true
      else if (c === quote) quote = null
    } else if (c === "'" || c === '"') {
      quote = c
    } else if (c === delim) {
      return [input.slice(0, i), input.slice(i + 1)]
    }
  }
  return null
}

function parseExpression(body: string): ParsedExpr | null {
  const trimmed = body.trim()
  if (!trimmed) return null
  const segments = splitUnquoted(trimmed, '|')
  const head = segments[0]!.trim()

  let base: BaseExpr
  const unquoted = unquoteString(head)
  if (unquoted !== null) {
    base = { kind: 'lit', value: unquoted }
  } else if (NULLISH_LITERALS.has(head)) {
    base = { kind: 'lit', value: '' }
  } else if (head === 'true' || head === 'false' || NUMBER_RE.test(head)) {
    base = { kind: 'lit', value: head }
  } else if (isValidVarName(head)) {
    base = { kind: 'var', name: head }
  } else {
    return null
  }

  const filters: FilterCall[] = []
  for (let i = 1; i < segments.length; i++) {
    const seg = segments[i]!.trim()
    if (!seg) continue
    const split = splitOnceUnquoted(seg, ':')
    const nameRaw = (split ? split[0] : seg).trim()
    if (!nameRaw) continue
    const args = split
      ? splitUnquoted(split[1], ',').map(part => {
          const p = part.trim()
          return unquoteString(p) ?? p
        })
      : []
    filters.push({ name: nameRaw, args })
  }

  return { base, filters }
}

function findCloseMustache(input: string, start: number): number {
  let quote: string | null = null
  let escaped = false
  for (let i = start; i < input.length; i++) {
    const c = input[i]!
    if (quote !== null) {
      if (escaped) escaped = false
      else if (c === '\\') escaped = true
      else if (c === quote) quote = null
    } else if (c === "'" || c === '"') {
      quote = c
    } else if (c === '}' && input[i + 1] === '}') {
      return i
    }
  }
  return -1
}

function findRawTagEnd(input: string, start: number): { end: number; isOpen: boolean } | null {
  const close = input.indexOf('%}', start + 2)
  if (close === -1) return null
  let inner = input.slice(start + 2, close).trim()
  if (inner.startsWith('-')) inner = inner.slice(1)
  if (inner.endsWith('-')) inner = inner.slice(0, -1)
  inner = inner.trim()
  if (inner === 'raw') return { end: close + 2, isOpen: true }
  if (inner === 'endraw') return { end: close + 2, isOpen: false }
  return null
}

function tokenize(input: string): Token[] {
  const tokens: Token[] = []
  let lit = ''
  let i = 0

  while (i < input.length) {
    if (input[i] === '{' && input[i + 1] === '%') {
      const open = findRawTagEnd(input, i)
      if (open?.isOpen) {
        let search = open.end
        let found: { start: number; end: number } | null = null
        while (true) {
          const pos = input.indexOf('{%', search)
          if (pos === -1) break
          const close = findRawTagEnd(input, pos)
          if (close && !close.isOpen) {
            found = { start: pos, end: close.end }
            break
          }
          search = pos + 2
        }
        if (found) {
          lit += input.slice(open.end, found.start)
          i = found.end
          continue
        }
      }
    }

    if (input[i] === '{' && input[i + 1] === '{') {
      const close = findCloseMustache(input, i + 2)
      if (close !== -1) {
        const raw = input.slice(i, close + 2)
        let inner = input.slice(i + 2, close)
        let trimLeft = false
        let trimRight = false
        if (inner.startsWith('-')) {
          trimLeft = true
          inner = inner.slice(1)
        }
        if (inner.endsWith('-')) {
          trimRight = true
          inner = inner.slice(0, -1)
        }
        const parsed = parseExpression(inner)
        if (parsed) {
          if (lit) {
            tokens.push({ kind: 'lit', text: lit })
            lit = ''
          }
          tokens.push({ kind: 'expr', raw, trimLeft, trimRight, parsed })
          i = close + 2
          continue
        } else {
          lit += raw
          i = close + 2
          continue
        }
      }
    }

    lit += input[i]!
    i++
  }

  if (lit) tokens.push({ kind: 'lit', text: lit })

  for (let idx = 0; idx < tokens.length; idx++) {
    const tok = tokens[idx]!
    if (tok.kind !== 'expr') continue
    if (tok.trimLeft && idx > 0) {
      const prev = tokens[idx - 1]!
      if (prev.kind === 'lit') prev.text = prev.text.trimEnd()
    }
    if (tok.trimRight && idx + 1 < tokens.length) {
      const next = tokens[idx + 1]!
      if (next.kind === 'lit') next.text = next.text.trimStart()
    }
  }

  return tokens
}

/** Split text into words using `change-case` v5 rules (matching Rust `split_case_words`). */
export function splitCaseWords(input: string): string[] {
  const chars = Array.from(input)
  const words: string[] = []
  let current = ''

  for (let i = 0; i < chars.length; i++) {
    const c = chars[i]!
    if (!LETTER_RE.test(c) && !DIGIT_RE.test(c)) {
      if (current) {
        words.push(current)
        current = ''
      }
      continue
    }
    if (current) {
      const prev = chars[i - 1]!
      const next = chars[i + 1]
      const boundaryLowerToUpper = (LOWER_RE.test(prev) || DIGIT_RE.test(prev)) && UPPER_RE.test(c)
      const boundaryAcronymToWord = UPPER_RE.test(prev) && UPPER_RE.test(c) && next !== undefined && LOWER_RE.test(next)
      if (boundaryLowerToUpper || boundaryAcronymToWord) {
        words.push(current)
        current = ''
      }
    }
    current += c
  }
  if (current) words.push(current)
  return words
}

function capitalizeWord(word: string): string {
  const chars = Array.from(word)
  if (!chars.length) return ''
  return chars[0]!.toUpperCase() + chars.slice(1).join('').toLowerCase()
}

function evalToString(value: EvalValue): string {
  return value.kind === 'str' ? value.value : value.value.join('')
}

function evalIsEmpty(value: EvalValue): boolean {
  return value.kind === 'str' ? value.value.length === 0 : value.value.length === 0
}

function normalizeFilterName(name: string): string {
  return name.replace(/[_-]/g, '').toLowerCase()
}

function parseIntArg(raw: string | undefined, fallback: number): number {
  if (raw === undefined || !/^-?\d+$/.test(raw)) return fallback
  const n = Number.parseInt(raw, 10)
  return Number.isSafeInteger(n) ? n : fallback
}

function percentEncode(input: string): string {
  const bytes = new TextEncoder().encode(input)
  let out = ''
  for (const b of bytes) {
    if (
      (b >= 0x41 && b <= 0x5a) ||
      (b >= 0x61 && b <= 0x7a) ||
      (b >= 0x30 && b <= 0x39) ||
      b === 0x2d ||
      b === 0x5f ||
      b === 0x2e ||
      b === 0x7e
    ) {
      out += String.fromCharCode(b)
    } else {
      out += '%' + b.toString(16).toUpperCase().padStart(2, '0')
    }
  }
  return out
}

function applySliceIndices(len: number, startArg: number, lengthArg: number): [number, number] {
  if (lengthArg <= 0 || len === 0) return [0, 0]
  let start = startArg < 0 ? len + startArg : startArg
  let count = lengthArg
  if (start < 0) {
    count += start
    start = 0
  }
  if (count <= 0 || start >= len) return [0, 0]
  return [start, Math.min(len, start + count)]
}

function applyFilter(value: EvalValue, filter: FilterCall): EvalValue {
  const key = normalizeFilterName(filter.name)
  const arg = (idx: number): string | undefined => filter.args[idx]

  switch (key) {
    // ---- All 12 `change-case` v5 functions (+ common aliases) ----
    case 'camelcase':
    case 'camel': {
      const words = splitCaseWords(evalToString(value))
      return {
        kind: 'str',
        value: words.map((w, i) => (i === 0 ? w.toLowerCase() : capitalizeWord(w))).join(''),
      }
    }
    case 'pascalcase':
    case 'pascal': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(capitalizeWord).join('') }
    }
    case 'snakecase':
    case 'snake': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toLowerCase()).join('_') }
    }
    case 'kebabcase':
    case 'kebab':
    case 'paramcase':
    case 'param':
    case 'slug':
    case 'slugify': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toLowerCase()).join('-') }
    }
    case 'capitalcase':
    case 'capital': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(capitalizeWord).join(' ') }
    }
    case 'constantcase':
    case 'constant': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toUpperCase()).join('_') }
    }
    case 'dotcase':
    case 'dot': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toLowerCase()).join('.') }
    }
    case 'nocase': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toLowerCase()).join(' ') }
    }
    case 'pascalsnakecase':
    case 'pascalsnake': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(capitalizeWord).join('_') }
    }
    case 'pathcase':
    case 'path': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(w => w.toLowerCase()).join('/') }
    }
    case 'sentencecase':
    case 'sentence': {
      const words = splitCaseWords(evalToString(value))
      return {
        kind: 'str',
        value: words.map((w, i) => (i === 0 ? capitalizeWord(w) : w.toLowerCase())).join(' '),
      }
    }
    case 'traincase':
    case 'train':
    case 'headercase':
    case 'header': {
      const words = splitCaseWords(evalToString(value))
      return { kind: 'str', value: words.map(capitalizeWord).join('-') }
    }

    // ---- Standard Shopify / Jekyll Liquid filters ----
    case 'upcase':
    case 'uppercase':
      return { kind: 'str', value: evalToString(value).toUpperCase() }
    case 'downcase':
    case 'lowercase':
      return { kind: 'str', value: evalToString(value).toLowerCase() }
    case 'capitalize':
      return { kind: 'str', value: capitalizeWord(evalToString(value)) }
    case 'strip':
    case 'trim':
      return { kind: 'str', value: evalToString(value).trim() }
    case 'lstrip':
      return { kind: 'str', value: evalToString(value).trimStart() }
    case 'rstrip':
      return { kind: 'str', value: evalToString(value).trimEnd() }
    case 'stripnewlines':
      return { kind: 'str', value: evalToString(value).replace(/[\r\n]/g, '') }
    case 'truncate': {
      const s = evalToString(value)
      const limit = parseIntArg(arg(0), 50)
      if (limit <= 0) return { kind: 'str', value: '' }
      const ellipsis = arg(1) ?? '...'
      const chars = Array.from(s)
      if (chars.length <= limit) return { kind: 'str', value: s }
      const ellChars = Array.from(ellipsis)
      if (ellChars.length >= limit) return { kind: 'str', value: ellChars.slice(0, limit).join('') }
      return { kind: 'str', value: chars.slice(0, limit - ellChars.length).join('') + ellipsis }
    }
    case 'truncatewords': {
      const s = evalToString(value)
      const limit = parseIntArg(arg(0), 15)
      if (limit <= 0) return { kind: 'str', value: '' }
      const ellipsis = arg(1) ?? '...'
      const trimmed = s.trim()
      const words = trimmed ? trimmed.split(/\s+/) : []
      if (words.length <= limit) return { kind: 'str', value: s }
      return { kind: 'str', value: words.slice(0, limit).join(' ') + ellipsis }
    }
    case 'replace': {
      const s = evalToString(value)
      const from = arg(0) ?? ''
      const to = arg(1) ?? ''
      return { kind: 'str', value: from ? s.split(from).join(to) : s }
    }
    case 'replacefirst': {
      const s = evalToString(value)
      const from = arg(0) ?? ''
      const to = arg(1) ?? ''
      if (!from) return { kind: 'str', value: s }
      const pos = s.indexOf(from)
      if (pos === -1) return { kind: 'str', value: s }
      return { kind: 'str', value: s.slice(0, pos) + to + s.slice(pos + from.length) }
    }
    case 'replacelast': {
      const s = evalToString(value)
      const from = arg(0) ?? ''
      const to = arg(1) ?? ''
      if (!from) return { kind: 'str', value: s }
      const pos = s.lastIndexOf(from)
      if (pos === -1) return { kind: 'str', value: s }
      return { kind: 'str', value: s.slice(0, pos) + to + s.slice(pos + from.length) }
    }
    case 'remove': {
      const s = evalToString(value)
      const target = arg(0) ?? ''
      return { kind: 'str', value: target ? s.split(target).join('') : s }
    }
    case 'removefirst': {
      const s = evalToString(value)
      const target = arg(0) ?? ''
      if (!target) return { kind: 'str', value: s }
      const pos = s.indexOf(target)
      if (pos === -1) return { kind: 'str', value: s }
      return { kind: 'str', value: s.slice(0, pos) + s.slice(pos + target.length) }
    }
    case 'removelast': {
      const s = evalToString(value)
      const target = arg(0) ?? ''
      if (!target) return { kind: 'str', value: s }
      const pos = s.lastIndexOf(target)
      if (pos === -1) return { kind: 'str', value: s }
      return { kind: 'str', value: s.slice(0, pos) + s.slice(pos + target.length) }
    }
    case 'prepend':
      return { kind: 'str', value: (arg(0) ?? '') + evalToString(value) }
    case 'append':
      return { kind: 'str', value: evalToString(value) + (arg(0) ?? '') }
    case 'default':
      return evalIsEmpty(value) ? { kind: 'str', value: arg(0) ?? '' } : value
    case 'slice': {
      const start = parseIntArg(arg(0), 0)
      const length = parseIntArg(arg(1), 1)
      if (value.kind === 'list') {
        const [lo, hi] = applySliceIndices(value.value.length, start, length)
        return { kind: 'list', value: value.value.slice(lo, hi) }
      }
      const chars = Array.from(value.value)
      const [lo, hi] = applySliceIndices(chars.length, start, length)
      return { kind: 'str', value: chars.slice(lo, hi).join('') }
    }
    case 'split': {
      const s = evalToString(value)
      const sep = arg(0)
      if (sep === undefined) return { kind: 'list', value: splitCaseWords(s) }
      if (sep === '') return { kind: 'list', value: Array.from(s) }
      return { kind: 'list', value: s.split(sep) }
    }
    case 'join': {
      const glue = arg(0) ?? ' '
      return value.kind === 'list' ? { kind: 'str', value: value.value.join(glue) } : value
    }
    case 'first': {
      if (value.kind === 'list') return { kind: 'str', value: value.value[0] ?? '' }
      return { kind: 'str', value: Array.from(value.value)[0] ?? '' }
    }
    case 'last': {
      if (value.kind === 'list') return { kind: 'str', value: value.value[value.value.length - 1] ?? '' }
      const chars = Array.from(value.value)
      return { kind: 'str', value: chars[chars.length - 1] ?? '' }
    }
    case 'reverse': {
      if (value.kind === 'list') return { kind: 'list', value: [...value.value].reverse() }
      return { kind: 'str', value: Array.from(value.value).reverse().join('') }
    }
    case 'size': {
      if (value.kind === 'list') return { kind: 'str', value: String(value.value.length) }
      return { kind: 'str', value: String(Array.from(value.value).length) }
    }
    case 'urlencode':
      return { kind: 'str', value: percentEncode(evalToString(value)) }
    case 'json':
      return { kind: 'str', value: JSON.stringify(evalToString(value)) }
    default:
      return value
  }
}

/** Extract unique Liquid variable names from a single string, preserving first-appearance order. */
export function extractVariables(text: string): string[] {
  if (!text.includes('{{')) return []
  const vars: string[] = []
  const seen = new Set<string>()
  for (const token of tokenize(text)) {
    if (token.kind === 'expr' && token.parsed.base.kind === 'var') {
      const { name } = token.parsed.base
      if (!seen.has(name)) {
        seen.add(name)
        vars.push(name)
      }
    }
  }
  return vars
}

/** Extract unique Liquid variable names across all templatable fields in canonical form order. */
export function extractTemplateVariables(fields: SessionTemplateFields): string[] {
  const vars: string[] = []
  const seen = new Set<string>()
  const scan = (text: string) => {
    for (const name of extractVariables(text)) {
      if (!seen.has(name)) {
        seen.add(name)
        vars.push(name)
      }
    }
  }
  scan(fields.sessionName)
  scan(fields.rootDir)
  scan(fields.instructions)
  scan(fields.model)
  scan(fields.contextWindow)
  scan(fields.reasoningEffort)
  scan(fields.mode)
  scan(fields.mcpServers)
  scan(fields.args)
  for (const row of fields.env) {
    scan(row.name)
    scan(row.value)
  }
  return vars
}

/** Render a single Liquid template string using the supplied variable values. */
export function renderTemplateString(text: string, values: Readonly<Record<string, string>>): string {
  if (!text.includes('{{') && !text.includes('{%')) return text
  let out = ''
  for (const token of tokenize(text)) {
    if (token.kind === 'lit') {
      out += token.text
    } else {
      let val: EvalValue =
        token.parsed.base.kind === 'lit'
          ? { kind: 'str', value: token.parsed.base.value }
          : { kind: 'str', value: values[token.parsed.base.name] ?? '' }
      for (const filter of token.parsed.filters) {
        val = applyFilter(val, filter)
      }
      out += evalToString(val)
    }
  }
  return out
}

/** Render all templatable fields of `SessionTemplateFields` using the supplied variable values. */
export function renderTemplateFields(
  fields: SessionTemplateFields,
  values: Readonly<Record<string, string>>,
): SessionTemplateFields {
  return {
    ...(fields.targetId ? { targetId: fields.targetId } : {}),
    sessionName: renderTemplateString(fields.sessionName, values),
    ...(fields.tool ? { tool: fields.tool } : {}),
    rootDir: renderTemplateString(fields.rootDir, values),
    instructions: renderTemplateString(fields.instructions, values),
    model: renderTemplateString(fields.model, values),
    contextWindow: renderTemplateString(fields.contextWindow, values),
    reasoningEffort: renderTemplateString(fields.reasoningEffort, values),
    mode: renderTemplateString(fields.mode, values),
    mcpServers: renderTemplateString(fields.mcpServers, values),
    args: renderTemplateString(fields.args, values),
    env: fields.env.map(row => ({
      name: renderTemplateString(row.name, values),
      value: renderTemplateString(row.value, values),
    })),
    ...(fields.proxy ? { proxy: fields.proxy } : {}),
    ...(fields.provider ? { provider: fields.provider } : {}),
  }
}

/** Return labeled pairs of every field that contains a Liquid tag, along with its rendered preview. */
export function previewRenderedTemplateFields(
  fields: SessionTemplateFields,
  values: Readonly<Record<string, string>>,
): Array<{ label: string; value: string }> {
  const rendered = renderTemplateFields(fields, values)
  const items: Array<{ label: string; value: string }> = []
  const add = (label: string, raw: string, resolved: string) => {
    if (raw.includes('{{') || raw.includes('{%')) items.push({ label, value: resolved })
  }
  add('Name', fields.sessionName, rendered.sessionName)
  add('Project directory', fields.rootDir, rendered.rootDir)
  add('Instructions', fields.instructions, rendered.instructions)
  add('Model', fields.model, rendered.model)
  add('Max context window', fields.contextWindow, rendered.contextWindow)
  add('Reasoning effort', fields.reasoningEffort, rendered.reasoningEffort)
  add('Agent mode', fields.mode, rendered.mode)
  add('MCP servers', fields.mcpServers, rendered.mcpServers)
  add('Arguments', fields.args, rendered.args)
  fields.env.forEach((row, index) => {
    if (row.name.includes('{{') || row.value.includes('{{')) {
      const r = rendered.env[index]!
      items.push({ label: `Env #${index + 1}`, value: `${r.name}=${r.value}` })
    }
  })
  return items
}
