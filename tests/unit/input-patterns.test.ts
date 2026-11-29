import assert from 'node:assert/strict'
import { readdir, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import test from 'node:test'

// Browsers compile an input's pattern with the `v` flag and ignore one that fails,
// so a pattern that is valid only without it silently stops checking the field.
test('every input pattern in the web app compiles as browsers compile it', async () => {
  const files = (await readdir('frontend', { recursive: true })).filter(file => file.endsWith('.tsx'))
  let checked = 0
  for (const file of files) {
    const source = await readFile(join('frontend', file), 'utf8')
    for (const [, pattern] of source.matchAll(/\bpattern="([^"]*)"/g)) {
      assert.doesNotThrow(() => new RegExp(`^(?:${pattern})$`, 'v'), `${file}: pattern="${pattern}"`)
      checked++
    }
  }
  assert.ok(checked > 0)
})
