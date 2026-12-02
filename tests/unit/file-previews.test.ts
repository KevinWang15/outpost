import assert from 'node:assert/strict'
import test from 'node:test'
import Fastify from 'fastify'
import { FileViews, framedPage, sendFileView } from '../../backend/fileViews'
import { previewKind, previewLimit, type SessionFile } from '../../shared/sessionFiles'

const file = (name: string, mediaType = 'application/octet-stream', size = 10): SessionFile => ({
  id: 'f'.repeat(32),
  name,
  createdAt: '2026-12-02T12:00:00.000Z',
  size,
  mediaType: mediaType as SessionFile['mediaType'],
  source: 'published',
})

test('a preview kind comes from the stored image type or the document name', () => {
  assert.equal(previewKind(file('chart.bin', 'image/webp')), 'image')
  assert.equal(previewKind(file('notes.MD')), 'markdown')
  assert.equal(previewKind(file('notes.markdown')), 'markdown')
  assert.equal(previewKind(file('log.txt')), 'text')
  assert.equal(previewKind(file('report.pdf')), 'pdf')
  assert.equal(previewKind(file('page.htm')), 'html')
  for (const name of ['archive.zip', 'README', 'trailing.', 'x.constructor', 'x.__proto__', 'x.toString'])
    assert.equal(previewKind(file(name)), null, name)
  assert.equal(previewLimit('text'), 2 * 1024 * 1024)
  assert.equal(previewLimit('html'), 32 * 1024 * 1024)
})

test('a view URL is signed for one owner and file, and expires', t => {
  const views = new FileViews('secret')
  const owner = { userId: 'user', loginId: 'login' }
  const session = { targetId: 'target', sessionId: 'session', fileId: 'f'.repeat(32) }
  const token = views.url(owner, session).url.replace('/api/file-views/', '')
  assert.deepEqual(views.open(token), { owner, file: session })
  const channel = { channelId: 'channel', fileId: 'f'.repeat(32) }
  assert.deepEqual(views.open(views.url(owner, channel).url.replace('/api/file-views/', '')), { owner, file: channel })
  assert.equal(new FileViews('other').open(token), null, 'another server secret')
  assert.equal(views.open(token.slice(0, -2) + 'xx'), null, 'a changed signature')
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() + 11 * 60_000 })
  assert.equal(views.open(token), null, 'expired')
})

test('a framed page opens its links in a new window, after any doctype', () => {
  const framed = (html: string) => framedPage(Buffer.from(html)).toString()
  const base = '<base target="_blank">'
  assert.equal(framed('<!DOCTYPE html><p>x'), `<!DOCTYPE html>${base}<p>x`)
  assert.equal(framed('\ufeff  <!doctype html>\n<p>'), `\ufeff  <!doctype html>${base}\n<p>`)
  assert.equal(framed('<html><p>'), `${base}<html><p>`)
})

test('an HTML page is served sandboxed for a same-origin frame, a PDF for the browser viewer', async t => {
  const app = Fastify()
  t.after(() => app.close())
  const bytes = { html: Buffer.from('<!doctype html><h1>Report</h1>'), pdf: Buffer.from('%PDF-1.7\n') }
  app.get<{ Params: { name: string } }>('/view/:name', (request, reply) => {
    const name = request.params.name
    return sendFileView(reply, file(name), name.endsWith('.pdf') ? bytes.pdf : bytes.html)
  })
  const html = await app.inject('/view/report.html')
  assert.equal(html.statusCode, 200)
  assert.match(html.headers['content-type'] as string, /^text\/html/)
  const policy = html.headers['content-security-policy'] as string
  assert.match(policy, /^sandbox allow-scripts /)
  assert.doesNotMatch(policy, /allow-same-origin|allow-top-navigation/)
  assert.match(policy, /frame-ancestors 'self'/)
  assert.equal(html.headers['x-frame-options'], 'SAMEORIGIN')
  assert.equal(html.body, '<!doctype html><base target="_blank"><h1>Report</h1>')

  const pdf = await app.inject('/view/report.pdf')
  assert.equal(pdf.headers['content-type'], 'application/pdf')
  assert.equal(pdf.headers['content-security-policy'], "frame-ancestors 'self'")
  assert.match(pdf.headers['content-disposition'] as string, /^inline; filename\*=UTF-8''report\.pdf$/)

  for (const name of ['notes.md', 'photo.png']) assert.equal((await app.inject(`/view/${name}`)).statusCode, 415, name)
})
