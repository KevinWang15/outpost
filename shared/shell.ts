/** One POSIX shell word for any string. */
export const quote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`
export const shellJoin = (words: string[]) => words.map(quote).join(' ')
/** A word as a person would type it: unquoted when the shell would read it unchanged. */
export const shellWord = (value: string) => (/^[\w./~:@%+=,-]+$/.test(value) ? value : quote(value))

export const supportingPath =
  'export PATH="$PATH:$HOME/.local/bin:$HOME/.npm-global/bin:/opt/homebrew/bin:/usr/local/bin"'
