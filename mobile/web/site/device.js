// The system browser covers the running phone until Outpost returns its
// login link. Rust validates that the link matches the pending sign-in.
const server = import.meta.env.OUTPOST_SERVER
const browser = document.getElementById('browser')
const frame = browser.querySelector('iframe')

async function choose(clipboard) {
  if (clipboard) {
    for (const item of await navigator.clipboard.read()) {
      const type = item.types.find(t => t.startsWith('image/'))
      if (type) return new File([await item.getType(type)], 'clipboard', { type })
    }
    throw Error('Copy an image first.')
  }
  return new Promise(resolve => {
    const picker = document.createElement('input')
    picker.type = 'file'
    picker.onchange = () => resolve(picker.files[0] ?? null)
    picker.oncancel = () => resolve(null)
    picker.click()
  })
}

export function install(callback) {
  const viewer = document.getElementById('visualization')
  const chart = viewer.querySelector('iframe')
  viewer.querySelector('button').onclick = () => viewer.close()
  viewer.onclose = () => chart.removeAttribute('srcdoc')
  browser.querySelector('button').onclick = () => browser.close()
  browser.querySelector('strong').textContent = new URL(server).host
  browser.onclose = () => frame.removeAttribute('src')
  window.addEventListener('message', event => {
    if (
      browser.open &&
      event.source === frame.contentWindow &&
      event.origin === location.origin &&
      typeof event.data === 'string' &&
      event.data.startsWith('outpost://login/')
    )
      callback(event.data)
  })
  let activity
  window.outpostPhone = {
    async permission() {
      return 'Notification' in window && (await Notification.requestPermission()) === 'granted'
    },
    notify(finished, sound) {
      if (window.Notification?.permission !== 'granted') return
      activity = new Notification('Outpost', {
        body: finished ? 'An agent finished a turn' : 'An agent needs you',
        tag: 'outpost-activity',
        silent: !sound,
      })
      activity.onclick = () => window.focus()
    },
    clearNotifications() {
      activity?.close()
      activity = undefined
    },
    server: () => server,
    preview(html) {
      chart.srcdoc = html
      viewer.showModal()
      chart.focus()
      return true
    },
    open(value) {
      const url = new URL(value)
      if (url.origin === server && url.pathname === '/desktop/authorize') {
        frame.src = url.pathname + url.search
        browser.showModal()
        frame.focus()
      } else if (['https:', 'http:'].includes(url.protocol)) {
        window.open(url, '_blank', 'noopener,noreferrer')
      } else return false
      return true
    },
    dismiss: () => browser.close(),
    choose,
    chime() {
      const audio = new AudioContext()
      const note = audio.createOscillator()
      const volume = audio.createGain()
      volume.gain.value = 0.08
      volume.gain.exponentialRampToValueAtTime(0.001, audio.currentTime + 0.25)
      note.connect(volume).connect(audio.destination)
      note.start()
      note.stop(audio.currentTime + 0.25)
      note.onended = () => audio.close()
    },
  }
}
