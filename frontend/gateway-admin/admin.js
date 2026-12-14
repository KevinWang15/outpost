import { pager } from './pager.js'
import { deepSearch } from './deep.js'

// This module is served only by the loopback listener. Never persist a token
// in the URL, cookies or web storage, even when the page is restored.
const el = id => document.getElementById(id)
let token = ''
let view
let snapshot
let searchRequest
let searchTimer
const pages = pager('log-pages', (page, resize) => load(resize ? undefined : page))
let pending = false

function message(id, text = '') {
  el(id).textContent = text
  el(id).hidden = !text
}

function lock(reason) {
  cancelSearch()
  resetFilters()
  expandFilters(false)
  token = ''
  view = snapshot = undefined
  pages.show(1, 0)
  clearDeep()
  el('review').close()
  el('detail').close()
  el('console').hidden = true
  el('locked').hidden = false
  for (const id of ['metadata', 'rows', 'running']) el(id).replaceChildren()
  el('policy').reset()
  el('token').value = ''
  message('login-error', reason)
  el('token').focus()
}

el('lock').onclick = () => lock()
window.addEventListener('pagehide', () => lock())

async function api(path, { method = 'GET', data, signal } = {}) {
  const key = token
  const response = await fetch('/api/' + path, {
    signal,
    credentials: 'omit',
    cache: 'no-store',
    redirect: 'error',
    method,
    headers: { Authorization: 'Bearer ' + key, ...(data && { 'Content-Type': 'application/json' }) },
    body: data && JSON.stringify(data),
  })
  const body = await response.text()
  if (!key || token !== key) throw new Error('Console locked.')
  if (response.status === 401) {
    lock('Check the current admin token. It changes on every restart.')
    throw new Error('Check the current admin token. It changes on every restart.')
  }
  if (!response.ok)
    throw Object.assign(new Error(body || 'The Gateway refused this request.'), { status: response.status })
  return JSON.parse(body)
}

const tabs = ['log', 'deep', 'settings']
function tab(active) {
  for (const name of tabs) {
    el(name).hidden = name !== active
    const button = el(name + '-tab')
    if (name === active) button.setAttribute('aria-current', 'page')
    else button.removeAttribute('aria-current')
  }
}
for (const name of tabs) el(name + '-tab').onclick = () => tab(name)

function node(tag, text, className = '') {
  const item = document.createElement(tag)
  item.textContent = text
  item.className = className
  return item
}

function describe(id, entries) {
  el(id).replaceChildren()
  for (const [key, value] of Object.entries(entries)) {
    if (value != null) el(id).append(node('dt', key), node('dd', value))
  }
}

function showStatus(data) {
  const status = el('status')
  status.textContent = data.auditFailed
    ? 'Audit failed'
    : data.running.auditRequired
      ? 'Auditing required'
      : 'Auditing off'
  status.className = 'pill ' + (data.auditFailed ? 'bad' : data.running.auditRequired ? 'good' : '')
  el('failed').hidden = !data.auditFailed
  el('restart').hidden = !data.restartRequired
}

function populate(data) {
  view = data
  showStatus(data)
  el('version').textContent = 'v' + data.version
  el('audit').checked = data.saved.auditRequired
  el('first-setup').hidden = data.hasJournal
  el('signup').checked = data.saved.signupOpen
  el('signup').disabled = !data.signupAllowed
  if (!data.signupAllowed) el('signup-help').textContent = 'Configure email delivery on this host to enable signup.'
  el('minimum').value = data.saved.minimumVersion
  el('notice').value = data.saved.notice
  describe('running', {
    Auditing: data.running.auditRequired ? 'Required' : 'Off',
    'Employee notice': data.running.auditRequired ? data.running.notice : null,
    'Minimum version': data.running.minimumVersion,
    Signup: data.running.signupOpen ? 'Open' : 'Closed',
  })
  message('error')
  changed()
}

function draft() {
  return {
    auditRequired: el('audit').checked,
    notice: el('audit').checked ? el('notice').value : view.saved.notice,
    minimumVersion: el('minimum').value.trim(),
    signupOpen: el('signup').checked,
  }
}

function changed() {
  const settings = draft()
  el('notice-field').hidden = !settings.auditRequired
  el('notice').required = settings.auditRequired
  el('retained').hidden = settings.auditRequired || !view.hasJournal
  const dirty = Object.keys(settings).some(key => view.saved[key] !== settings[key])
  el('save').disabled = pending || !dirty
  el('changes').textContent = dirty ? 'Unsaved changes' : view.restartRequired ? 'Saved for restart' : ''
}
el('policy').oninput = changed

async function settings(update) {
  pending = true
  el('fields').disabled = el('reload').disabled = el('save').disabled = true
  try {
    populate(await api('settings', update && { method: 'PUT', data: update }))
  } catch (error) {
    message('error', error.message)
  } finally {
    pending = el('fields').disabled = el('reload').disabled = false
    if (view) changed()
  }
}
el('reload').onclick = () => settings()
el('policy').onsubmit = event => {
  event.preventDefault()
  const next = draft()
  if (
    view.saved.auditRequired &&
    !next.auditRequired &&
    !window.confirm('Turn off auditing after the next Gateway restart? Earlier records will be kept.')
  )
    return
  settings({ revision: view.revision, settings: next })
}

const explanations = {
  activity: 'WebSocket activity recorded before forwarding. Message contents are excluded.',
  request:
    'Recorded before dispatch. A request without a matching response may still be running or have an uncertain outcome.',
  response: 'Recorded before release. A response does not confirm delivery to the client.',
  acknowledgement: 'The notice fingerprint identifies the configured employee notice at the time of acknowledgement.',
}

function details(row) {
  describe('metadata', {
    Sequence: row.seq,
    'Time (UTC)': row.time,
    Event: row.eventLabel,
    Operation: row.operation,
    'Operation ID': row.operationId,
    'HTTP status': row.status,
    Results: row.resultCount,
    Bytes: row.bytes,
    'Current account': row.accountEmail,
    'Account name': row.accountName,
    'Account ID': row.accountId,
    'Login ID': row.loginId,
    'Current server': row.serverName,
    'Server ID': row.serverId,
    'Machine ID': row.targetId,
    'Session ID': row.sessionId,
    'Close reason': row.reason,
    'Policy revision': row.revision,
    'Notice SHA-256': row.noticeSha256,
  })
  el('explanation').textContent = explanations[row.phase]
  el('detail').showModal()
}
el('close').onclick = () => el('detail').close()

let reviewAssets
function snippet(element, hit) {
  element.hidden = !hit
  element.replaceChildren()
  if (hit) element.append(hit.before, node('mark', hit.matched), hit.after)
}

async function review(row, hit) {
  const dialog = el('review')
  const scope = new AbortController()
  const context = [
    row.accountEmail || row.accountId,
    row.serverName || row.serverId,
    row.time.slice(0, 19).replace('T', ' ') + ' UTC',
  ].join(' · ')
  el('review-context').textContent = context
  snippet(el('review-hit'), hit)
  el('review-size').hidden = true
  el('review-bottom').hidden = true
  message('review-message', 'Reading recording…')
  dialog.showModal()
  dialog.onclose = () => {
    scope.abort()
    el('review-context').textContent = ''
    snippet(el('review-hit'))
  }
  el('review-close').onclick = () => dialog.close()
  if (!reviewAssets) {
    const style = node('link', '')
    style.rel = 'stylesheet'
    style.href = '/review.css'
    document.head.append(style)
    reviewAssets = Promise.all([
      import('/review.js'),
      new Promise((resolve, reject) => {
        style.onload = resolve
        style.onerror = reject
      }),
    ])
  }
  try {
    const [player] = await reviewAssets.catch(() => {
      reviewAssets = undefined
      throw new Error('Playback assets unavailable. Build the client and rebuild the Gateway.')
    })
    if (!dialog.open || scope.signal.aborted) return
    await player.openReview(
      scope.signal,
      (after, overview) =>
        api('audit/' + encodeURIComponent(row.operationId) + '?after=' + after + '&overview=' + overview, {
          signal: scope.signal,
        }),
      hit,
    )
  } catch (error) {
    if (scope.signal.aborted || !token) return
    if (dialog.open) message('review-message', error.message)
  }
}

function identity(tag, name, id) {
  const label = node(tag, name || (id.length > 16 ? id.slice(0, 8) + '…' + id.slice(-4) : id))
  label.title = name || id
  return label
}

function eventRow(row, hit) {
  const recording = row.sessionId != null && row.phase !== 'activity'
  const tr = node('tr', '')
  const time = node('td', row.time.slice(11, 19))
  time.append(node('small', row.time.slice(0, 10)))
  const actor = node('td', '')
  actor.append(identity('span', row.accountEmail, row.accountId), identity('small', row.serverName, row.serverId))

  tr.append(time, actor)
  if (hit) {
    const text = node('td', '', 'excerpt')
    snippet(text, hit)
    const seconds = Math.floor(hit.atUs / 10000) / 100
    const position = !hit.opening
      ? Math.floor(seconds / 60) + ':' + (seconds % 60).toFixed(2).padStart(5, '0')
      : 'Opening'
    tr.append(text, node('td', position))
  } else {
    const operation = node('td', row.operationLabel)
    operation.title = row.operation
    const type = node('td', '')
    type.append(node('span', row.eventLabel, 'tag ' + row.phase))
    const outcome = node('td', row.status ?? '—', row.status >= 400 ? 'bad' : '')
    if (recording) {
      outcome.textContent = row.reason || 'Live or interrupted'
      if (row.durationUs != null) outcome.append(node('small', (row.durationUs / 1e6).toFixed(1) + ' s'))
    }
    if (row.resultCount != null)
      outcome.append(node('small', row.resultCount + (row.resultCount === 1 ? ' result' : ' results')))
    tr.append(operation, type, outcome)
  }
  const open = node('td', '')
  const button = node('button', 'Details')
  button.setAttribute('aria-label', 'Details for event ' + row.seq)
  if (recording) {
    const play = node('button', 'Replay', 'replay')
    play.onclick = event => {
      event.stopPropagation()
      void review(row, hit)
    }
    open.append(play)
  }
  open.append(button)
  tr.append(open)
  tr.onclick = () => details(row)
  return tr
}

function render(events, filtered) {
  el('rows').replaceChildren(...events.map(row => eventRow(row)))
  el('events').hidden = !events.length
  message(
    'empty',
    events.length
      ? ''
      : filtered
        ? 'No events match these filters.'
        : view.running.auditRequired
          ? 'No events yet. Remote workspace access will appear here.'
          : 'Auditing is off. No earlier events are available.',
  )
}

function expandFilters(show) {
  el('more-filters').hidden = !show
  el('more').setAttribute('aria-expanded', String(show))
}

function outcomes() {
  const phase = el('phase').value
  const select = el('outcome')
  const previous = select.value
  const choices =
    phase === 'terminal'
      ? { '': 'All recordings', ended: 'Ended', unfinished: 'Live or interrupted' }
      : {
          '': 'All statuses',
          success: '1xx – 3xx',
          errors: 'All errors (4xx – 5xx)',
          client: 'Client errors (4xx)',
          server: 'Server errors (5xx)',
        }
  const visible = ['', 'response', 'terminal'].includes(phase)
  el('outcome-field').hidden = !visible
  select.replaceChildren(...Object.entries(choices).map(([value, name]) => new Option(name, value)))
  if (visible && previous in choices) select.value = previous
}

function resetFilters() {
  el('filters').reset()
  outcomes()
  message('filter-count')
  el('clear').disabled = true
}

function criteria(prefix = '') {
  const params = new URLSearchParams()
  for (const id of ['account', 'server']) {
    const value = el(prefix + id).value.trim()
    if (value) params.set(id, value)
  }
  // datetime-local exposes the entered wall time as UTC milliseconds. Include
  // the full last minute selected in the Through field.
  if (el(prefix + 'from').value) params.set('from', el(prefix + 'from').valueAsNumber)
  if (el(prefix + 'through').value) params.set('until', el(prefix + 'through').valueAsNumber + 60000)
  return params
}

const clearDeep = deepSearch({ api, criteria, eventRow })

function filters() {
  const params = criteria()
  message('filter-count', params.size || '')
  if (el('filter').value.trim()) params.set('q', el('filter').value.trim())
  for (const id of ['phase', 'outcome']) {
    if (el(id).value) params.set(id, el(id).value)
  }
  el('clear').disabled = !params.size && el('filters').checkValidity()
  return params
}

function cancelSearch() {
  clearTimeout(searchTimer)
  searchRequest?.abort()
}

function markSearching(active) {
  pages.busy(active)
  el('events').inert = active
  el('refresh').disabled = active
  if (!active) return
  if (el('events').hidden) message('empty', 'Searching…')
}

async function load(number) {
  cancelSearch()
  const params = filters()
  const filtered = params.size > 0
  params.set('limit', pages.size)
  if (number) params.set('before', snapshot.starts[number - 1] + 1)
  const request = new AbortController()
  searchRequest = request
  markSearching(true)
  try {
    if (!el('filters').checkValidity()) throw new Error('Enter a complete UTC date and time.')
    if (el('from').valueAsNumber > el('through').valueAsNumber)
      throw new Error('Choose an end time at or after the start time.')
    const result = await api('audit?' + params, { signal: request.signal })
    if (request.signal.aborted) return
    if (!number) snapshot = { starts: result.starts, total: result.total }
    render(result.events, filtered)
    pages.show(number ?? 1, snapshot.total)
  } catch (error) {
    if (request.signal.aborted) return
    snapshot = undefined
    el('rows').replaceChildren()
    el('events').hidden = true
    pages.show(1, 0)
    message('empty', error.message)
  } finally {
    if (!request.signal.aborted) markSearching(false)
  }
}

el('more').onclick = () => expandFilters(el('more-filters').hidden)
el('clear').onclick = () => {
  resetFilters()
  load()
  el('filter').focus()
}
el('filters').onsubmit = event => {
  event.preventDefault()
  load()
}
el('filters').oninput = event => {
  if (event.target === el('phase')) outcomes()
  if (event.target.tagName === 'SELECT') return load()
  cancelSearch()
  markSearching(true)
  filters()
  searchTimer = setTimeout(load, 250)
}
outcomes()
el('refresh').onclick = async () => {
  try {
    showStatus(await api('settings'))
  } catch (error) {
    if (!token) return
    message('error', error.message)
  }
  await load()
}

el('login').onsubmit = async event => {
  event.preventDefault()
  el('unlock').disabled = true
  token = el('token').value.trim()
  el('token').value = ''
  try {
    populate(await api('settings'))
    el('locked').hidden = true
    el('console').hidden = false
    tab('log')
    await load()
  } catch (error) {
    lock(error.message)
  } finally {
    el('unlock').disabled = false
  }
}
