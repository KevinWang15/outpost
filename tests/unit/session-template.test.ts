// Session template Liquid + change-case engine tests.
// Mirrors `crates/outpost-protocol/src/template.rs` tests to guarantee Rust/TS parity.
import assert from 'node:assert/strict'
import test from 'node:test'
import {
  applyRenderedTemplateToDraft,
  draftToTemplateFields,
  emptySessionFormDraft,
  emptyTemplateFields,
  extractTemplateVariables,
  extractVariables,
  previewRenderedTemplateFields,
  renderTemplateFields,
  renderTemplateString,
} from '../../shared/sessionTemplate'

test('plain strings and non-Liquid braces pass through unchanged', () => {
  assert.deepEqual(extractVariables('Refactor billing'), [])
  assert.equal(renderTemplateString('Refactor billing', {}), 'Refactor billing')
  assert.deepEqual(extractVariables("docker ps --format '{{.Names}}'"), [])
  assert.equal(renderTemplateString("docker ps --format '{{.Names}}'", {}), "docker ps --format '{{.Names}}'")
  assert.equal(renderTemplateString('hello {{ world', {}), 'hello {{ world')
})

test('Liquid pipes including upcase and truncate match Shopify Liquid', () => {
  const vars = { name: 'billing refactor' }
  assert.equal(renderTemplateString('{{ name | upcase | truncate: 10 }}', vars), 'BILLING...')
  assert.equal(renderTemplateString("{{ name | upcase | truncate: 10, '' }}", vars), 'BILLING RE')
  assert.equal(renderTemplateString('{{ name | capitalize }}', vars), 'Billing refactor')
  assert.equal(renderTemplateString("{{ '  hello world  ' | strip | upcase }}", {}), 'HELLO WORLD')
})

test('all 12 change-case functions and common aliases work identically to Rust', () => {
  const vars = { x: 'fooBar_baz HTTPServer' }
  assert.equal(renderTemplateString('{{ x | camelCase }}', vars), 'fooBarBazHttpServer')
  assert.equal(renderTemplateString('{{ x | camel_case }}', vars), 'fooBarBazHttpServer')
  assert.equal(renderTemplateString('{{ x | pascalCase }}', vars), 'FooBarBazHttpServer')
  assert.equal(renderTemplateString('{{ x | snakeCase }}', vars), 'foo_bar_baz_http_server')
  assert.equal(renderTemplateString('{{ x | kebabCase }}', vars), 'foo-bar-baz-http-server')
  assert.equal(renderTemplateString('{{ x | paramCase }}', vars), 'foo-bar-baz-http-server')
  assert.equal(renderTemplateString('{{ x | capitalCase }}', vars), 'Foo Bar Baz Http Server')
  assert.equal(renderTemplateString('{{ x | constantCase }}', vars), 'FOO_BAR_BAZ_HTTP_SERVER')
  assert.equal(renderTemplateString('{{ x | dotCase }}', vars), 'foo.bar.baz.http.server')
  assert.equal(renderTemplateString('{{ x | noCase }}', vars), 'foo bar baz http server')
  assert.equal(renderTemplateString('{{ x | pascalSnakeCase }}', vars), 'Foo_Bar_Baz_Http_Server')
  assert.equal(renderTemplateString('{{ x | pathCase }}', vars), 'foo/bar/baz/http/server')
  assert.equal(renderTemplateString('{{ x | sentenceCase }}', vars), 'Foo bar baz http server')
  assert.equal(renderTemplateString('{{ x | trainCase }}', vars), 'Foo-Bar-Baz-Http-Server')
  assert.equal(renderTemplateString('{{ x | headerCase }}', vars), 'Foo-Bar-Baz-Http-Server')
  assert.equal(renderTemplateString("{{ x | split | join: ':' }}", vars), 'foo:Bar:baz:HTTP:Server')
})

test('Liquid string, list, default, slice, url_encode, and json filters work', () => {
  const vars = {
    s: 'a,b,c',
    empty_var: '',
    text: '  hello\nworld  ',
    path: 'feat/my app & more',
  }
  assert.equal(renderTemplateString("{{ s | split: ',' | reverse | join: '-' }}", vars), 'c-b-a')
  assert.equal(renderTemplateString("{{ s | split: ',' | first }}", vars), 'a')
  assert.equal(renderTemplateString("{{ s | split: ',' | last }}", vars), 'c')
  assert.equal(renderTemplateString("{{ s | split: ',' | size }}", vars), '3')
  assert.equal(renderTemplateString("{{ empty_var | default: 'fallback' }}", vars), 'fallback')
  assert.equal(renderTemplateString("{{ missing | default: '500k' }}", vars), '500k')
  assert.equal(renderTemplateString("{{ text | strip | strip_newlines | replace: 'hello', 'hi' }}", vars), 'hiworld')
  assert.equal(renderTemplateString("{{ 'aaa' | replace_first: 'a', 'b' | replace_last: 'a', 'c' }}", vars), 'bac')
  assert.equal(renderTemplateString("{{ 'foo-bar-foo' | remove_first: 'foo' | remove_last: 'foo' }}", vars), '-bar-')
  assert.equal(renderTemplateString("{{ 'core' | prepend: 'app-' | append: '-svc' }}", vars), 'app-core-svc')
  assert.equal(renderTemplateString("{{ 'abcdef' | slice: 1, 3 }}", vars), 'bcd')
  assert.equal(renderTemplateString("{{ 'abcdef' | slice: -2, 2 }}", vars), 'ef')
  assert.equal(renderTemplateString("{{ 'one two three four' | truncatewords: 2 }}", vars), 'one two...')
  assert.equal(renderTemplateString('{{ path | url_encode }}', vars), 'feat%2Fmy%20app%20%26%20more')
  assert.equal(renderTemplateString('{{ \'a "b"\' | json }}', vars), '"a \\"b\\""')
  assert.equal(renderTemplateString("{{ 'a|b,c:d' | replace: '|', '/' }}", vars), 'a/b,c:d')
  assert.equal(renderTemplateString("{{ 'ok' | nonexistent_filter }}", vars), 'ok')
})

test('whitespace control and raw blocks match Liquid semantics', () => {
  assert.equal(renderTemplateString('prefix   {{- name -}}   suffix', { name: 'api' }), 'prefixapisuffix')
  assert.equal(
    renderTemplateString('{% raw %}{{ name | upcase }}{% endraw %} -> {{ name | upcase }}', { name: 'api' }),
    '{{ name | upcase }} -> API',
  )
  assert.deepEqual(extractVariables('{% raw %}{{ ignored }}{% endraw %} {{ kept | kebabCase }}'), ['kept'])
})

test('extracts unique variables across all fields in canonical order and renders them', () => {
  const fields = {
    ...emptyTemplateFields(),
    sessionName: '{{ ticket | upcase }} - {{ feature | capitalCase }}',
    rootDir: '~/dev/{{ repo | kebabCase }}',
    instructions: 'Implement {{ feature }} for {{ ticket }} in {{ repo }}.',
    model: "{{ model | default: 'gpt-5' }}",
    contextWindow: "{{ ctx | default: '500k' }}",
    reasoningEffort: '{{ effort | downcase }}',
    mode: '{{ mode }}',
    mcpServers: '{"docs":{"type":"http","url":"https://{{ env }}.example.com/mcp"}}',
    args: '--tag {{ ticket | kebabCase }}',
    env: [{ name: '{{ env | constantCase }}_TOKEN', value: '{{ token }}' }],
  }
  assert.deepEqual(extractTemplateVariables(fields), [
    'ticket',
    'feature',
    'repo',
    'model',
    'ctx',
    'effort',
    'mode',
    'env',
    'token',
  ])

  const rendered = renderTemplateFields(fields, {
    ticket: 'eng-42',
    feature: 'session templates',
    repo: 'Outpost App',
    effort: 'HIGH',
    mode: 'code',
    env: 'staging',
    token: 'secret',
  })
  assert.equal(rendered.sessionName, 'ENG-42 - Session Templates')
  assert.equal(rendered.rootDir, '~/dev/outpost-app')
  assert.equal(rendered.instructions, 'Implement session templates for eng-42 in Outpost App.')
  assert.equal(rendered.model, 'gpt-5')
  assert.equal(rendered.contextWindow, '500k')
  assert.equal(rendered.reasoningEffort, 'high')
  assert.equal(rendered.mcpServers, '{"docs":{"type":"http","url":"https://staging.example.com/mcp"}}')
  assert.equal(rendered.args, '--tag eng-42')
  assert.deepEqual(rendered.env[0], { name: 'STAGING_TOKEN', value: 'secret' })

  const preview = previewRenderedTemplateFields(fields, { ticket: 'eng-42', feature: 'templates', repo: 'outpost' })
  assert.equal(preview.find(item => item.label === 'Name')?.value, 'ENG-42 - Templates')
  assert.equal(preview.find(item => item.label === 'Project directory')?.value, '~/dev/outpost')
})

test('converts drafts and gracefully handles unavailable tool/proxy/provider when applying', () => {
  const draft = emptySessionFormDraft('claude')
  draft.name = 'Review {{ pr }}'
  draft.rootDir = '~/dev/app'
  draft.launch.proxy = 'p1'
  draft.launch.provider = 'prov1'
  const fields = draftToTemplateFields(draft, 'target-1')
  assert.equal(fields.targetId, 'target-1')
  assert.equal(fields.tool, 'claude')

  const applied = applyRenderedTemplateToDraft(emptySessionFormDraft('codex'), fields, {
    availableTools: ['codex'],
    availableProxyIds: [],
    availableProviderIds: [],
  })
  assert.equal(applied.draft.tool, 'codex')
  assert.equal(applied.draft.launch.proxy, '')
  assert.equal(applied.draft.launch.provider, '')
  assert.equal(applied.warnings.length, 3)
})
