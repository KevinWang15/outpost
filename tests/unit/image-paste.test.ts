import assert from 'node:assert/strict'
import test from 'node:test'
import { imagePlan, pasteProblem } from '../../frontend/terminal/imagePaste'
import { imageProblem } from '../../shared/images'

const mib = 1024 * 1024
function file(size: number, type = 'image/png') {
  return { size, type } as File
}

test('image paste quality observes thresholds and leaves small and original images alone', () => {
  assert.equal(imagePlan(file(2 * mib - 1), 'bandwidth', true), null)
  assert.equal(imagePlan(file(16 * mib), 'original', true), null)
  assert.equal(imagePlan(file(2 * mib), 'auto', true)?.bandwidth, false)
  assert.equal(imagePlan(file(8 * mib), 'auto', false), null)
  assert.ok(imagePlan(file(8 * mib), 'auto', true))
  const photo = file(8 * mib, 'image/jpeg')
  assert.equal(imagePlan(photo, 'auto', false), null)
  assert.equal(imagePlan(photo, 'auto', true)?.photo, true)
  assert.equal(imagePlan(photo, 'bandwidth', false)?.bandwidth, true)
  assert.equal(imagePlan(file(3 * mib, 'image/gif'), 'bandwidth', true), null)
})

test('larger images are accepted only as bounded input to compression', () => {
  const large = file(16 * mib + 1)
  assert.ok(imageProblem(large))
  assert.equal(pasteProblem(large, 'auto'), null)
  assert.ok(pasteProblem(large, 'original'))
  assert.ok(pasteProblem(file(129 * mib), 'auto'))
  assert.ok(pasteProblem(file(20 * mib, 'image/gif'), 'bandwidth'))
  assert.ok(pasteProblem(file(20 * mib, 'image/svg+xml'), 'bandwidth'))
  assert.ok(pasteProblem(file(0), 'auto'))
})
