export interface ShortcutKeyEvent {
  key: string
  metaKey: boolean
  ctrlKey: boolean
  altKey: boolean
  shiftKey: boolean
  isComposing: boolean
}

/** One definition for the terminal context menu and key handling. */
export function clearScreenShortcut(mac: boolean) {
  return {
    label: 'Clear screen',
    keys: mac ? '⌘K' : 'Ctrl+Shift+K',
    matches(event: ShortcutKeyEvent) {
      return (
        !event.isComposing &&
        event.key.toLowerCase() === 'k' &&
        !event.altKey &&
        (mac ? event.metaKey && !event.ctrlKey && !event.shiftKey : event.ctrlKey && event.shiftKey && !event.metaKey)
      )
    },
  }
}

/** Open or close Session TODO without conflicting with browser URL-bar (Cmd+L) or DevTools shortcuts. */
export function sessionTodoShortcut(mac: boolean) {
  return {
    label: 'Session TODO',
    keys: mac ? '⌘⇧L' : 'Ctrl+Shift+L',
    ariaKeyShortcuts: mac ? 'Meta+Shift+L' : 'Control+Shift+L',
    matches(event: ShortcutKeyEvent) {
      return (
        !event.isComposing &&
        event.key.toLowerCase() === 'l' &&
        event.shiftKey &&
        !event.altKey &&
        (mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey)
      )
    },
  }
}
