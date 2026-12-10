import assert from 'node:assert/strict'
import { test } from 'node:test'
import { clearScreenShortcut, sessionTodoShortcut } from '../../frontend/terminal/shortcuts'

const baseEvent = {
  key: 'l',
  metaKey: false,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  isComposing: false,
}

test('sessionTodoShortcut matches Ctrl+Shift+L on Windows/Linux and rejects non-matches', () => {
  const shortcut = sessionTodoShortcut(false)
  assert.equal(shortcut.keys, 'Ctrl+Shift+L')
  assert.equal(shortcut.ariaKeyShortcuts, 'Control+Shift+L')

  assert.equal(shortcut.matches({ ...baseEvent, key: 'L', ctrlKey: true, shiftKey: true }), true)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', ctrlKey: true, shiftKey: true }), true)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', ctrlKey: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', metaKey: true, shiftKey: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', ctrlKey: true, shiftKey: true, altKey: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', ctrlKey: true, shiftKey: true, isComposing: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'k', ctrlKey: true, shiftKey: true }), false)
})

test('sessionTodoShortcut matches Cmd+Shift+L on macOS and avoids Cmd+L browser address bar', () => {
  const shortcut = sessionTodoShortcut(true)
  assert.equal(shortcut.keys, '⌘⇧L')
  assert.equal(shortcut.ariaKeyShortcuts, 'Meta+Shift+L')

  assert.equal(shortcut.matches({ ...baseEvent, key: 'L', metaKey: true, shiftKey: true }), true)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', metaKey: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', ctrlKey: true, shiftKey: true }), false)
  assert.equal(shortcut.matches({ ...baseEvent, key: 'l', metaKey: true, shiftKey: true, ctrlKey: true }), false)
})

test('clearScreenShortcut matches platform conventions', () => {
  assert.equal(clearScreenShortcut(false).keys, 'Ctrl+Shift+K')
  assert.equal(clearScreenShortcut(true).keys, '⌘K')
  assert.equal(clearScreenShortcut(false).matches({ ...baseEvent, key: 'K', ctrlKey: true, shiftKey: true }), true)
  assert.equal(clearScreenShortcut(true).matches({ ...baseEvent, key: 'k', metaKey: true }), true)
})
