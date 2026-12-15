const get = id => document.getElementById(id)
const frame = document.querySelector('iframe')
const stage = document.querySelector('main')
const screen = get('screen')
const keyboard = get('keyboard')
const device = get('device')
const width = get('width')
const height = get('height')
const params = new URLSearchParams(location.search)
if (import.meta.env.OUTPOST_LIVE) screen.value = 'live'
let fit = true

function dimension(field, value) {
  const number = Number(value)
  if (Number.isInteger(number) && number >= Number(field.min) && number <= Number(field.max)) field.value = number
  else field.value = field.defaultValue
}
function resize() {
  const w = width.valueAsNumber
  const h = height.valueAsNumber
  const padding = parseFloat(getComputedStyle(stage).padding) * 2
  const border = 2 * frame.clientLeft
  const scale = fit
    ? Math.max(
        0.1,
        Math.min(1, (stage.clientWidth - padding) / (w + border), (stage.clientHeight - padding) / (h + border)),
      )
    : 1
  frame.width = w
  frame.height = h
  frame.style.transform = 'scale(' + scale + ')'
  get('phone').style.width = (w + border) * scale + 'px'
  get('phone').style.height = (h + border) * scale + 'px'
  get('zoom').textContent = (fit ? 'Fit · ' : 'Actual · ') + Math.round(scale * 100) + '%'
}
function update() {
  const sizes = [width.value, height.value]
  const preset = sizes.join('x')
  device.value =
    [...device.options].find(opt => opt.value === preset || opt.value === [height.value, width.value].join('x'))
      ?.value || 'custom'
  params.set('screen', screen.value)
  params.set('width', width.value)
  params.set('height', height.value)
  if (keyboard.value === 'auto') params.delete('keyboard')
  else params.set('keyboard', keyboard.value)
  const phone = new URLSearchParams({ screen: screen.value })
  if (params.has('keyboard')) phone.set('keyboard', keyboard.value)
  get('expand').href = './phone.html?' + phone
  history.replaceState(null, '', '?' + params)
  resize()
}
function launch() {
  const live = screen.value === 'live'
  get('status').textContent = live ? 'Live server' : 'Local samples'
  get('source').textContent = live ? import.meta.env.OUTPOST_SERVER : 'Offline · Terminal input stays in this tab'
  update()
  frame.src = get('expand').href
}
function refocusEditor() {
  frame.contentDocument.querySelector('textarea[inputmode="text"]')?.focus({ preventScroll: true })
}
for (const field of [screen, keyboard]) {
  if ([...field.options].some(o => o.value === params.get(field.id))) field.value = params.get(field.id)
}
keyboard.onchange = () => {
  frame.contentDocument.documentElement.dataset.keyboard = keyboard.value
  update()
  refocusEditor()
}
for (const field of [width, height]) {
  dimension(field, params.get(field.id))
  field.onchange = () => {
    dimension(field, field.value)
    update()
  }
}
device.onchange = () => {
  if (device.value === 'custom') return width.select()
  const sizes = device.value.split('x')
  if (width.valueAsNumber > height.valueAsNumber) sizes.reverse()
  ;[width.value, height.value] = sizes
  update()
  refocusEditor()
}
get('rotate').onclick = () => {
  ;[width.value, height.value] = [height.value, width.value]
  update()
  refocusEditor()
}
get('zoom').onclick = () => {
  fit = !fit
  resize()
  refocusEditor()
}
screen.onchange = get('reload').onclick = launch
new ResizeObserver(resize).observe(stage)
if (import.meta.hot)
  import.meta.hot.on('phone:building', () => {
    get('status').classList.add('busy')
    get('status').textContent = 'Rebuilding…'
  })
launch()
