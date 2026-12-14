// Both result sets have a stable order. The audit journal uses page boundaries,
// while Deep search translates a page into offsets inside matching recordings.
export function pager(id, change) {
  const host = document.getElementById(id)
  host.append(document.getElementById('paging').content.cloneNode(true))
  const find = selector => host.querySelector(selector)
  const size = find('select')
  const input = find('input')
  const numbers = find('.numbers')
  const jump = find('.jump')
  const previous = find('.previous')
  const next = find('.next')
  const first = find('.first')
  const last = find('.last')
  const deep = id === 'deep-pages'
  if (deep) {
    previous.textContent = 'Previous'
    next.textContent = 'Next'
  }
  let current = 1
  const go = page => {
    if (page === current) return
    change(page)
    host.closest('.card').scrollIntoView({ block: 'start' })
  }
  first.onclick = () => go(1)
  previous.onclick = () => go(current - 1)
  next.onclick = () => go(current + 1)
  last.onclick = () => go(Number(input.max))
  jump.onsubmit = event => {
    event.preventDefault()
    go(input.valueAsNumber)
  }
  size.onchange = () => change(1, true)
  return {
    get size() {
      return Number(size.value)
    },
    busy(active) {
      host.inert = active
    },
    show(page, total) {
      current = page
      const pages = Math.ceil(total / this.size)
      host.hidden = !total
      if (!total) return
      const from = (page - 1) * this.size + 1
      const to = Math.min(total, page * this.size)
      find('[role=status]').textContent =
        from.toLocaleString() + '–' + to.toLocaleString() + ' of ' + total.toLocaleString()
      jump.hidden = pages < 2
      input.max = pages
      input.value = page
      find('.jump span').textContent = 'of ' + pages.toLocaleString()
      first.disabled = previous.disabled = page <= 1
      last.disabled = next.disabled = page >= pages
      numbers.replaceChildren()
      const start = Math.max(1, Math.min(page - 2, pages - 4))
      for (let n = start; n <= Math.min(start + 4, pages); n++) {
        const button = document.createElement('button')
        button.textContent = n
        button.setAttribute('aria-label', 'Page ' + n)
        if (n === page) button.setAttribute('aria-current', 'page')
        button.onclick = () => go(n)
        numbers.append(button)
      }
    },
  }
}
