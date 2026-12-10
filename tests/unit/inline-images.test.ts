import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  parseImageCommand,
  parsePlacement,
  parseTileUri,
  placementSequence,
  removeImageSequence,
  tileUri,
} from '../../shared/inlineImages'

describe('inline image protocol helpers', () => {
  const id = '0123456789abcdef0123456789abcdef'

  it('round-trips standard, fixed, and cropped placements and tile URIs', () => {
    const plain = { id, cols: 12, rows: 4 }
    const plainSeq = placementSequence(plain)
    assert.deepEqual(parsePlacement(plainSeq.slice('\x1b]7502;'.length, -1)), plain)

    const cropped = { id, cols: 10, rows: 3, fixed: true as const, crop: { y: 36, h: 72 } }
    const croppedSeq = placementSequence(cropped)
    assert.deepEqual(parseImageCommand(croppedSeq.slice('\x1b]7502;'.length, -1)), {
      kind: 'place',
      placement: cropped,
    })

    const tile = { id, row: 1, left: 2, cols: 10, rows: 3, fixed: true as const, crop: { y: 36, h: 72 } }
    assert.deepEqual(parseTileUri(tileUri(tile)), tile)
    assert.equal(parsePlacement(`${id};10;3;fixed;y=36;h=0`), null)
    assert.equal(parseTileUri(`outpost-image:${id}/1/2/10/3/fixed/36/0`), null)
  })

  it('parses visible and per-id Kitty removal commands', () => {
    const visibleSeq = removeImageSequence({ scope: 'visible' })
    assert.deepEqual(parseImageCommand(visibleSeq.slice('\x1b]7502;'.length, -1)), {
      kind: 'remove',
      remove: { scope: 'visible' },
    })

    const idSeq = removeImageSequence({ scope: 'id', id })
    assert.deepEqual(parseImageCommand(idSeq.slice('\x1b]7502;'.length, -1)), {
      kind: 'remove',
      remove: { scope: 'id', id },
    })
    assert.equal(parseImageCommand('remove;not-a-valid-id'), null)
  })
})
