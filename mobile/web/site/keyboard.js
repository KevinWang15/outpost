document.documentElement.dataset.keyboard = new URLSearchParams(location.search).get('keyboard') || 'auto'
const keyboard = document.getElementById('virtual-keyboard')
const letters = ['qwertyuiop', 'asdfghjkl', 'zxcvbnm']
const numbers = ['1234567890', '-/:;()$&@"', ".,?!'"]
const symbols = ['[]{}#%^*+=', '_\\|~<>€£¥•', ".,?!'"]
let layout = letters
let shift = false

// GPUI Web owns the focused textarea, the selection and the input session.
// Emulate a software keyboard edit, including the browser's cancellable beforeinput.
function edit(key) {
  const field = document.querySelector('textarea[inputmode="text"]')
  if (!field) return
  field.focus({ preventScroll: true })
  const inputType = { Backspace: 'deleteContentBackward', Return: 'insertLineBreak' }[key] || 'insertText'
  const data = inputType === 'insertText' ? key : null
  const event = { bubbles: true, inputType, data }
  if (!field.dispatchEvent(new InputEvent('beforeinput', { ...event, cancelable: true }))) return

  let start = field.selectionStart
  const end = field.selectionEnd
  if (key === 'Backspace' && start === end) {
    if (!start) return
    const segments = new Intl.Segmenter().segment(field.value)
    start = segments.containing(start - 1).index
  }
  field.setRangeText(data ?? (key === 'Return' ? '\n' : ''), start, end, 'end')
  field.dispatchEvent(new InputEvent('input', event))
}

function press(key) {
  if (key === 'Shift') shift = !shift
  else if (key === '123') layout = numbers
  else if (key === '#+=') layout = symbols
  else if (key === 'ABC') layout = letters
  else {
    edit(key)
    if (!shift || key === 'Backspace') return
  }
  if (key !== 'Shift') shift = false
  draw()
}

function draw() {
  const [top, middle, bottom] = layout.map(row => [...(shift ? row.toUpperCase() : row)])
  const modifier = layout === letters ? 'Shift' : layout === numbers ? '#+=' : '123'
  const rows = [
    top,
    middle,
    [modifier, ...bottom, 'Backspace'],
    [layout === letters ? '123' : 'ABC', ',', ' ', '.', 'Return'],
  ]
  keyboard.replaceChildren()
  for (const keys of rows) {
    const row = document.createElement('div')
    for (const key of keys) {
      const button = document.createElement('button')
      button.tabIndex = -1
      button.dataset.key = key
      button.textContent = { Shift: '⇧', Backspace: '⌫', Return: '↵', ' ': 'space' }[key] || key
      button.setAttribute('aria-label', key === ' ' ? 'Space' : key)
      if (key === 'Shift') button.setAttribute('aria-pressed', String(shift))
      if (key.length > 1) button.className = 'action'
      button.onclick = () => press(key)
      row.append(button)
    }
    keyboard.append(row)
  }
}
// Keep focus on the text input through a tap, including taps on Shift and 123.
keyboard.onpointerdown = event => event.preventDefault()
new ResizeObserver(() => {
  if (!keyboard.offsetHeight && (shift || layout !== letters)) {
    shift = false
    layout = letters
    draw()
  }
}).observe(keyboard)
draw()
