/** Read the `outpost://login/<state>/<code>` link the server sends Desktop after sign-in. */
export function parseDesktopLoginCallback(value: string) {
  const match = /^outpost:\/\/login\/([A-Za-z0-9_-]{43})\/([A-Za-z0-9_-]{43}|denied)$/.exec(value)
  if (!match) throw new Error('Invalid Outpost sign-in callback.')
  return { state: match[1], code: match[2] }
}
