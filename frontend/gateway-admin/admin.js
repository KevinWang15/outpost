// This module is served only by the loopback listener. Never persist a token
// in the URL, cookies or web storage, even when the page is restored.
const el = id => document.getElementById(id)
let token = ''
let view
let page
let cursors = [null]
let pending = false

function message(id, text = '') {
  el(id).textContent = text
  el(id).hidden = !text
}

function lock(reason) {
  token = ''
  view = page = undefined
  cursors = [null]
  el('review').close()
  el('detail').close()
  el('console').hidden = true
  el('locked').hidden = false
  for (const id of ['metadata', 'rows', 'running']) el(id).replaceChildren()
  el('policy').reset()
  el('token').value = el('filter').value = el('phase').value = ''
  message('login-error', reason)
  el('token').focus()
}

el('lock').onclick = () => lock()
window.addEventListener('pagehide', () => lock())

async function api(path, update) {
  const key = token
  const response = await fetch('/api/' + path, {
    credentials: 'omit',
    cache: 'no-store',
    redirect: 'error',
    method: update ? 'PUT' : 'GET',
    headers: { Authorization: 'Bearer ' + key, ...(update && { 'Content-Type': 'application/json' }) },
    body: update && JSON.stringify(update),
  })
  const body = await response.text()
  if (!key || token !== key) throw new Error('Console locked.')
  if (response.status === 401) {
    lock('Check the current admin token. It changes on every restart.')
    throw new Error('Check the current admin token. It changes on every restart.')
  }
  if (!response.ok) throw new Error(body || 'The Gateway refused this request.')
  return JSON.parse(body)
}

function tab(log) {
  el('log').hidden = !log
  el('settings').hidden = log
  el(log ? 'log-tab' : 'settings-tab').setAttribute('aria-current', 'page')
  el(log ? 'settings-tab' : 'log-tab').removeAttribute('aria-current')
}
el('log-tab').onclick = () => tab(true)
el('settings-tab').onclick = () => tab(false)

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
    populate(await api('settings', update))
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

const names = {
  '/api/chat': 'Chat connection',
  'WS /api/chat input': 'Chat input',
  'WS /api/chat output': 'Chat output',
  'WS /api/terminal download': 'Terminal download',
  'WS /api/terminal upload': 'Terminal upload',
  'WS /api/terminal remove': 'Remove terminal file',
  'GET /api/targets': 'List machines',
  'GET /api/targets/{target_id}/sessions': 'List sessions',
  'POST /api/targets/{target_id}/sessions': 'Create session',
  'GET /api/targets/{target_id}/sessions/{session_id}': 'View session',
  'PATCH /api/targets/{target_id}/sessions/{session_id}': 'Update session',
  'POST /api/targets/{target_id}/sessions/{session_id}/connect': 'Connect to session',
  'POST /api/targets/{target_id}/sessions/{session_id}/terminate': 'Terminate session',
  'GET /api/targets/{target_id}/sessions/{session_id}/files': 'List session files',
  'POST /api/targets/{target_id}/sessions/{session_id}/files': 'Upload file',
  'GET /api/targets/{target_id}/sessions/{session_id}/files/{file_id}': 'Download file',
  'POST /api/targets/{target_id}/sessions/{session_id}/files/{file_id}/view': 'Create preview link',
  'DELETE /api/targets/{target_id}/sessions/{session_id}/files/{file_id}': 'Remove file',
  'GET /api/history/status': 'Index status',
  'POST /api/history/search': 'History search',
  'POST /api/history/context': 'Read context',
  'POST /api/history/message': 'Read message',
  '/api/gateway/servers/{id}/acknowledge': 'Audit notice',
}
const phases = { activity: 'Activity', request: 'Request', response: 'Response', acknowledgement: 'Acknowledged' }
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
    Event: phases[row.phase],
    Operation: row.operation,
    'Operation ID': row.operationId,
    'HTTP status': row.status,
    Results: row.resultCount,
    Bytes: row.bytes,
    'Current account': row.accountEmail,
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
async function review(row) {
  const dialog = el('review')
  const scope = new AbortController()
  const context = [
    row.accountEmail || row.accountId,
    row.serverName || row.serverId,
    row.time.slice(0, 19).replace('T', ' ') + ' UTC',
  ].join(' · ')
  el('review-context').textContent = context
  el('review-size').hidden = true
  el('review-bottom').hidden = true
  message('review-message', 'Reading recording…')
  dialog.showModal()
  dialog.onclose = () => {
    scope.abort()
    el('review-context').textContent = ''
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
    await player.openReview(scope.signal, (after, overview) =>
      api('audit/' + encodeURIComponent(row.operationId) + '?after=' + after + '&overview=' + overview),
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

function render() {
  if (!page) return
  const filter = el('filter').value.toLowerCase().trim()
  const phase = el('phase').value
  const rows = el('rows')
  rows.replaceChildren()
  for (const row of page.events) {
    const recording = row.sessionId != null && row.phase !== 'activity'
    const route = row.operation.replace(' /api/desktop/', ' /api/')
    const name = recording ? 'Remote terminal' : (names[route] ?? row.operation)
    const eventLabel = recording ? (row.phase === 'request' ? 'Attach' : 'Close') : phases[row.phase]
    if (phase && phase !== 'terminal' && row.phase !== phase) continue
    if (filter && ![name, eventLabel, ...Object.values(row)].join(' ').toLowerCase().includes(filter)) continue
    const tr = node('tr', '')
    const time = node('td', row.time.slice(11, 19))
    time.append(node('small', row.time.slice(0, 10)))
    const actor = node('td', '')
    actor.append(identity('span', row.accountEmail, row.accountId), identity('small', row.serverName, row.serverId))
    const operation = node('td', name)
    operation.title = row.operation
    const type = node('td', '')
    type.append(node('span', eventLabel, 'tag ' + row.phase))
    const outcome = node('td', row.status ?? '—', row.status >= 400 ? 'bad' : '')
    if (recording) {
      outcome.textContent = row.reason || 'Live or interrupted'
      if (row.durationUs != null) outcome.append(node('small', (row.durationUs / 1e6).toFixed(1) + ' s'))
    }
    if (row.resultCount != null)
      outcome.append(node('small', row.resultCount + (row.resultCount === 1 ? ' result' : ' results')))
    const open = node('td', '')
    const button = node('button', 'Details')
    button.setAttribute('aria-label', 'Details for event ' + row.seq)
    if (recording) {
      const play = node('button', 'Replay', 'replay')
      play.onclick = event => {
        event.stopPropagation()
        void review(row)
      }
      open.append(play)
    }
    open.append(button)
    tr.append(time, actor, operation, type, outcome, open)
    tr.onclick = () => details(row)
    rows.append(tr)
  }
  el('events').hidden = !rows.childElementCount
  message(
    'empty',
    rows.childElementCount
      ? ''
      : page.events.length
        ? 'No matching events on this page.'
        : page.recordings
          ? 'No terminal recordings available.'
          : view.running.auditRequired
            ? 'No events yet. Remote workspace access will appear here.'
            : 'Auditing is off. No earlier events are available.',
  )
  el('count').textContent =
    'Page ' + cursors.length + ' · ' + rows.childElementCount + ' of ' + page.events.length + ' events'
}

async function load(next) {
  el('phase').disabled = el('newer').disabled = el('older').disabled = el('refresh').disabled = true
  try {
    const before = next.at(-1)
    const recordings = el('phase').value === 'terminal'
    const result = await api('audit?recordings=' + recordings + (before ? '&before=' + before : ''))
    page = { ...result, recordings }
    cursors = next
    render()
  } catch (error) {
    page = undefined
    el('rows').replaceChildren()
    el('events').hidden = true
    el('count').textContent = ''
    message('empty', error.message)
  } finally {
    el('phase').disabled = el('refresh').disabled = false
    el('older').disabled = !page?.older
    el('newer').disabled = cursors.length < 2
  }
}

el('filter').oninput = render
el('phase').onchange = () => ((el('phase').value === 'terminal') === page?.recordings ? render() : load([null]))
el('older').onclick = () => load([...cursors, page.events.at(-1).seq])
el('newer').onclick = () => load(cursors.slice(0, -1))
el('refresh').onclick = async () => {
  try {
    showStatus(await api('settings'))
  } catch (error) {
    if (!token) return
    message('error', error.message)
  }
  await load([null])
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
    tab(true)
    await load([null])
  } catch (error) {
    lock(error.message)
  } finally {
    el('unlock').disabled = false
  }
}
