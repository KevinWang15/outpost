import { pager } from './pager.js'

const el = id => document.getElementById(id)

// The console owns the lifetime of a scan. One cancellable request at a time
// keeps the Gateway stateless and lets the operator review early matches.
export function deepSearch({ api, criteria, eventRow }) {
  const form = el('deep-form')
  const phrase = el('phrase')
  const table = el('matches')
  const rows = el('hits')
  const empty = el('deep-empty')
  const status = el('scan-status')
  const progress = el('scan-progress')
  const pages = pager('deep-pages', showPage)
  let scan
  let reading
  let recordings = []
  let total = 0
  let text = ''

  function busy(active) {
    el('stop').hidden = !active
    el('run').hidden = active
    phrase.disabled = active
    el('deep-filters').inert = active
  }

  function clearResults() {
    scan?.abort()
    reading?.abort()
    scan = reading = undefined
    pages.busy(false)
    table.inert = false
    recordings = []
    text = ''
    total = 0
    rows.replaceChildren()
    table.hidden = empty.hidden = el('skipped').hidden = el('progress').hidden = true
    status.textContent = empty.textContent = el('skipped').textContent = ''
    pages.show(1, 0)
    busy(false)
  }

  function reset() {
    form.reset()
    clearResults()
  }

  function search(row, signal, limit, skip = 0, through) {
    return api('audit/' + encodeURIComponent(row.operationId) + '/search', {
      method: 'POST',
      data: { text, limit, skip, through },
      signal,
    })
  }

  // Translate the requested range into offsets in the original recordings.
  // No persistent copy of terminal text or unbounded list of excerpts.
  async function showPage(number) {
    reading?.abort()
    reading = new AbortController()
    const { signal } = reading
    let offset = (number - 1) * pages.size
    const entries = []
    pages.busy(true)
    table.inert = true
    empty.hidden = false
    empty.textContent = 'Reading matches…'
    try {
      for (const { row, count, through } of recordings) {
        if (offset >= count) {
          offset -= count
          continue
        }
        const limit = Math.min(count - offset, pages.size - entries.length)
        const result = await search(row, signal, limit, offset, through)
        signal.throwIfAborted()
        if (result.hits.length !== limit) throw new Error('Recording changed. Search again.')
        for (const hit of result.hits) entries.push(eventRow(row, hit))
        offset = 0
        if (entries.length === pages.size) break
      }
      rows.replaceChildren(...entries)
      empty.hidden = true
      table.hidden = false
      pages.show(number, total)
    } catch (error) {
      if (!signal.aborted) empty.textContent = error.message
    } finally {
      if (!signal.aborted) {
        table.inert = false
        pages.busy(false)
      }
    }
  }

  form.oninput = clearResults
  el('clear-deep').onclick = () => {
    reset()
    phrase.focus()
  }
  el('stop').onclick = () => scan?.abort()

  form.onsubmit = async event => {
    event.preventDefault()
    clearResults()
    text = phrase.value.trim()
    if (!text || el('deep-from').valueAsNumber > el('deep-through').valueAsNumber) {
      empty.hidden = false
      empty.textContent = text ? 'Choose an end time at or after the start time.' : 'Enter a phrase to search for.'
      return
    }
    const params = criteria('deep-')
    params.set('phase', 'terminal')
    params.set('limit', 100)
    const controller = new AbortController()
    scan = controller
    const { signal } = controller
    let scanned = 0
    let skipped = 0
    busy(true)
    el('progress').hidden = false
    progress.removeAttribute('value')
    status.textContent = 'Finding recordings…'
    let outcome = 'Complete'
    function report(label) {
      progress.value = scanned
      status.textContent =
        label +
        ' · ' +
        scanned.toLocaleString() +
        ' of ' +
        progress.max.toLocaleString() +
        ' recordings · ' +
        total.toLocaleString() +
        (total === 1 ? ' match' : ' matches')
    }
    try {
      const first = await api('audit?' + params, { signal })
      signal.throwIfAborted()
      progress.max = first.total || 1
      report('Searching')
      for (let i = 0; i < first.starts.length; i++) {
        params.set('before', first.starts[i] + 1)
        const page = i === 0 ? first : await api('audit?' + params, { signal })
        for (const row of page.events) {
          signal.throwIfAborted()
          try {
            const result = await search(row, signal, pages.size - rows.childElementCount)
            signal.throwIfAborted()
            if (result.count) {
              recordings.push({ row, count: result.count, through: result.through })
              total += result.count
              for (const hit of result.hits) rows.append(eventRow(row, hit))
              table.hidden = false
            }
          } catch (error) {
            if (error.status !== 422) throw error
            skipped++
            el('skipped').hidden = false
            el('skipped').textContent = 'Incomplete or unreadable recordings skipped · ' + skipped
          }
          scanned++
          report('Searching')
        }
      }
    } catch (error) {
      if (scan !== controller) return
      outcome = signal.aborted ? 'Stopped' : 'Search interrupted'
      if (!signal.aborted) {
        empty.hidden = false
        empty.textContent = error.message
      }
    } finally {
      if (scan === controller) {
        scan = undefined
        busy(false)
        report(outcome)
        if (!scanned && !signal.aborted && empty.hidden) {
          status.textContent = 'No recordings in this range.'
        }
        if (scanned && !total && empty.hidden) {
          empty.hidden = false
          empty.textContent = 'No matches in the recordings searched.'
        }
        pages.show(1, total)
      }
    }
  }
  return reset
}
