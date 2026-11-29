// The chat hub with real chat hosts and the scripted ACP agent (chat-harness.ts).
import assert from 'node:assert/strict'
import test from 'node:test'
import { chatLimits } from '../../shared/chatApi'
import { chatHarness, pause, until } from './chat-harness'

test('chat hub: channels pass the floor, sessions message each other, schedules fire', async () => {
  const chat = await chatHarness(['Coder', 'Writer', 'Reviewer'])
  try {
    const hub = await chat.startHub()
    const [coder, writer, reviewer] = chat.sessions
    const { owner } = chat
    const listed = chat.received.flatMap(message => (message.type === 'sessions' ? [message.sessions] : [])).at(-1)
    // The list is most recently used first; each session gets a handle from its name.
    assert.deepEqual(listed?.map(item => item.handle).sort(), ['coder', 'reviewer', 'writer'])
    const channel = await hub.saveChannel(owner, {
      name: 'release',
      topic: 'Ship 1.2',
      members: [chat.ref(coder), chat.ref(writer)],
    })

    // A user message reaches only the member it mentions; its reply comes back.
    await hub.post(owner, channel.id, 'post1', '@coder check the build')
    const reply = await until(
      () => chat.messages().find(message => message.author.kind === 'session' && message.author.handle === 'coder'),
      'the coder reply',
    )
    assert.match(
      reply.text,
      /^Fixture reply to: the user: coder check the build\n\nYou are coder in the Outpost channel #release \(Ship 1\.2\)/,
    )
    assert.deepEqual(reply.mentions, [])
    assert.equal(reply.hop, 1)
    // The activity log follows the message from the post to the answer.
    assert.deepEqual(
      chat.logged.filter(entry => entry.kind === 'message').map(entry => [entry.type, entry.message]),
      [
        ['posted', 'You posted in #release for @coder'],
        ['delivered', '@coder received a message from #release'],
        ['answered', '@coder answered a message from #release'],
      ],
    )
    assert.ok(reply.turn)
    assert.equal(chat.deliveries().filter(item => item.sessionId === writer.id).length, 0)
    // The same post key is one post.
    assert.equal((await hub.post(owner, channel.id, 'post1', '@coder check the build')).duplicate, true)

    // Members that keep passing the floor are stopped after the hop limit.
    await hub.post(owner, channel.id, 'post2', '@coder pass the floor')
    const stopped = await until(
      () => chat.messages().find(message => message.author.kind === 'outpost' && /stopped passing/.test(message.text)),
      'the floor limit',
      60_000,
    )
    const chain = chat.messages().filter(message => message.root === stopped.root && message.author.kind === 'session')
    assert.equal(chain.at(-1)!.hop, 6)
    assert.deepEqual(
      chain.slice(0, 3).map(message => (message.author.kind === 'session' ? message.author.handle : '')),
      ['coder', 'writer', 'coder'],
    )

    // Session-to-session: the reviewer replies, and the reply returns to the coder.
    const coderLink = await hub.link(owner, chat.ref(coder))
    coderLink.ensure(true)
    await until(() => coderLink.state === 'live', 'the coder link')
    const sent = await coderLink.request({
      type: 'prompt',
      key: 'ask-reviewer',
      origin: { kind: 'user' },
      prompt: [{ type: 'text', text: 'message @reviewer: please review the release notes' }],
      files: [],
    })
    assert.equal(sent.ok, true, sent.message ?? 'Request failed')
    const back = await until(
      () =>
        chat
          .deliveries()
          .find(
            item =>
              item.sessionId === coder.id &&
              item.source.kind === 'session' &&
              item.source.reply &&
              item.state === 'done',
          ),
      'the reply delivery',
      60_000,
    )
    assert.equal(back.source.kind === 'session' && back.source.from.sessionId, reviewer.id)
    const reviewerTurn = chat
      .deliveries()
      .find(item => item.sessionId === reviewer.id && item.source.kind === 'session')!
    assert.equal(reviewerTurn.state, 'done')

    // A schedule fires into the session's own chat and records its run.
    const schedule = await hub.saveSchedule(owner, {
      name: 'Morning check',
      ...chat.ref(writer),
      prompt: 'Summarize overnight changes',
      when: { kind: 'repeat', cron: '0 9 * * 1-5', timeZone: 'UTC' },
      enabled: true,
    })
    await hub.runSchedule(owner, schedule.id)
    const ran = await until(
      () =>
        chat.received.flatMap(message =>
          message.type === 'schedule' && message.schedule.lastRun ? [message.schedule] : [],
        )[0],
      'the schedule run',
    )
    assert.equal(ran.lastRun!.ok, true)
    await assert.rejects(
      hub.saveSchedule(owner, { ...schedule, when: { kind: 'repeat', cron: '61 * * * *', timeZone: 'UTC' } }),
      /Invalid minute/,
    )
  } finally {
    await chat.close()
  }
})

test('a chat host with no viewers and nothing to do stops; one with a viewer keeps running', async () => {
  const chat = await chatHarness(['Coder'], { idleMs: 400 })
  try {
    const hub = await chat.startHub()
    const [coder] = chat.sessions
    const link = await hub.link(chat.owner, chat.ref(coder))
    link.ensure(true)
    await until(() => link.state === 'live' && link.info?.state === 'ready', 'a ready chat')
    await pause(1000)
    assert.ok(chat.hosts.has(coder.id), 'a connected host keeps running')
    link.dispose()
    await until(() => !chat.hosts.has(coder.id), 'the idle host to stop', 5000)
  } finally {
    await chat.close()
  }
})

test('a file the agent publishes appears in its turn and in its channel reply', async () => {
  const chat = await chatHarness(['Coder'])
  try {
    const hub = await chat.startHub()
    const [coder] = chat.sessions
    const channel = await hub.saveChannel(chat.owner, { name: 'files', topic: '', members: [chat.ref(coder)] })
    await hub.post(chat.owner, channel.id, 'p1', '@coder publish report.txt')
    const reply = await until(
      () => chat.messages().find(message => message.author.kind === 'session'),
      'the reply with its file',
    )
    assert.deepEqual(
      reply.files.map(file => [file.name, file.size]),
      [['report.txt', 'Fixture file report.txt\n'.length]],
    )
    // The session's own transcript has the file in the turn that published it.
    const entry = chat.hosts.get(coder.id)!.journal.entries.find(item => item.kind === 'file')
    assert.ok(entry?.kind === 'file' && entry.turn === reply.turn?.turn && entry.file.id === reply.files[0].id)
  } finally {
    await chat.close()
  }
})

test('files the user attaches reach the agent as links it can read, in its session and through a channel', async () => {
  const chat = await chatHarness(['Coder', 'Writer'])
  try {
    const hub = await chat.startHub()
    const [coder, writer] = chat.sessions
    const { owner } = chat

    // A session's own chat: the file is already in its files; the prompt links it.
    const notes = await chat.files.receive(null, coder.id, 'notes v2.txt', Buffer.from('Ship on Friday\n'))
    assert.equal(notes.source, 'received')
    const link = await hub.link(owner, chat.ref(coder))
    link.ensure(true)
    await until(() => link.state === 'live', 'the coder link')
    const sent = await link.request({
      type: 'prompt',
      key: 'with-file',
      origin: { kind: 'user' },
      prompt: [{ type: 'text', text: 'summarize' }],
      files: [notes.id],
    })
    assert.equal(sent.ok, true, sent.message ?? 'Request failed')
    const turn = (sent.data as { turn: string }).turn
    const queued = link.journal.entries.find(entry => entry.kind === 'queued' && entry.turn === turn)
    const block = queued?.kind === 'queued' ? queued.prompt.find(item => item.type === 'resource_link') : undefined
    assert.ok(block?.type === 'resource_link' && block.name === 'notes v2.txt' && block.uri.startsWith('file:///'))
    const text = () =>
      link.journal.entries
        .flatMap(entry =>
          entry.kind === 'update' &&
          entry.turn === turn &&
          entry.update.sessionUpdate === 'agent_message_chunk' &&
          entry.update.content.type === 'text'
            ? [entry.update.content.text]
            : [],
        )
        .join('')
    await until(() => text().includes('(read notes v2.txt: Ship on Friday)'), 'the agent reading the file')
    const missing = await link.request({
      type: 'prompt',
      key: 'missing-file',
      origin: { kind: 'user' },
      prompt: [{ type: 'text', text: 'summarize' }],
      files: ['0'.repeat(32)],
    })
    assert.equal(missing.ok, false)
    assert.match(missing.message ?? '', /no longer in this session/)

    // A channel post: the upload is kept with the channel, then copied into the
    // mentioned member's own files and linked in its prompt.
    const channel = await hub.saveChannel(owner, {
      name: 'docs',
      topic: '',
      members: [chat.ref(coder), chat.ref(writer)],
    })
    const brief = await hub.stageFile(owner, channel.id, 'brief.md', Buffer.from('# Launch brief\n'))
    await hub.post(owner, channel.id, 'post-brief', '@writer read this', [brief.id])
    const post = chat.messages().find(message => message.key === 'post-brief')!
    assert.deepEqual(
      post.files.map(file => file.name),
      ['brief.md'],
    )
    assert.deepEqual(
      (await hub.channelFiles(owner, channel.id)).map(file => file.id),
      [brief.id],
    )
    assert.equal((await hub.readChannelFile(owner, channel.id, brief.id)).bytes.toString(), '# Launch brief\n')
    const reply = await until(
      () => chat.messages().find(message => message.author.kind === 'session' && message.author.handle === 'writer'),
      'the writer reply',
    )
    assert.match(reply.text, /\[attached: brief\.md\]/)
    assert.match(reply.text, /\(read brief\.md: # Launch brief\)/)
    // A staged upload is used once.
    await assert.rejects(hub.post(owner, channel.id, 'post-again', '@writer again', [brief.id]), /expired/)
  } finally {
    await chat.close()
  }
})

test('channel files reach a native terminal and only that turn’s published files come back after reconnect', async () => {
  const chat = await chatHarness(['Builder'], { terminal: ['Builder'] })
  try {
    const first = await chat.startHub()
    const [builder] = chat.sessions
    const channel = await first.saveChannel(chat.owner, { name: 'files', topic: '', members: [chat.ref(builder)] })
    const brief = await first.stageFile(chat.owner, channel.id, 'brief.txt', Buffer.from('review this file'))
    await first.post(chat.owner, channel.id, 'draft', '@builder review', [brief.id])
    const request = await until(() => chat.terminal.typed[0], 'the terminal to accept the channel post')
    assert.equal(request.files.length, 1)
    assert.equal((await chat.files.read(null, builder.id, request.files[0])).bytes.toString(), 'review this file')
    await until(
      () => chat.deliveries().find(d => d.via === 'terminal' && d.state === 'sent'),
      'the saved terminal receipt',
    )
    first.close()
    const stored = await chat.files.receive(null, builder.id, 'report.txt', Buffer.from('review completed'))
    const published = { ...stored, source: 'published' as const }
    chat.terminal.answer(request.key, 'Reviewed', [published])
    const second = await chat.startHub()
    const reply = await until(() => chat.messages().find(m => m.author.kind === 'session'), 'the channel reply')
    assert.deepEqual(reply.files, [published])
    await second.post(chat.owner, channel.id, 'again', '@builder anything else?')
    const next = await until(() => chat.terminal.typed[1], 'the next terminal delivery')
    chat.terminal.answer(next.key, 'Done')
    const last = await until(() => chat.messages().find(m => m.text === 'Done'), 'the next channel reply')
    assert.deepEqual(last.files, [])
  } finally {
    await chat.close()
  }
})

test('a chat agent messages a session running in a terminal, and its reply comes back', async () => {
  const chat = await chatHarness(['Coder', 'Builder'], { terminal: ['Builder'] })
  try {
    const hub = await chat.startHub()
    const [coder, builder] = chat.sessions
    const link = await hub.link(chat.owner, chat.ref(coder))
    link.ensure(true)
    await until(() => link.state === 'live' && link.info?.state === 'ready', 'a ready chat')
    const sent = await link.request({
      type: 'prompt',
      key: 'to-terminal',
      origin: { kind: 'user' },
      prompt: [{ type: 'text', text: 'message @builder: please run the tests' }],
      files: [],
    })
    assert.equal(sent.ok, true, sent.message ?? 'Request failed')
    // The message goes to the terminal, marked with its sender.
    const typed = await until(() => chat.terminal.typed.find(item => item.session === builder.id), 'the typed message')
    assert.match(typed.text, /^\[Outpost: .*@coder.*\]\n/)
    assert.match(typed.text, /please run the tests/)
    const delivery = chat.deliveries().find(item => item.sessionId === builder.id)!
    assert.equal(delivery.via, 'terminal')
    chat.terminal.answer(typed.key, 'All 42 tests pass')
    await until(() => chat.deliveries().find(item => item.sessionId === builder.id)?.state === 'done', 'its reply')
    // The reply reaches the coder's chat as a new turn.
    const reply = await until(
      () => chat.deliveries().find(item => item.sessionId === coder.id && item.source.kind === 'session'),
      'the reply delivery',
    )
    await until(() => chat.deliveries().find(item => item.id === reply.id)?.state === 'done', 'the reply turn')
    assert.ok(
      chat.hosts
        .get(coder.id)!
        .journal.entries.some(
          entry => entry.kind === 'queued' && JSON.stringify(entry.prompt).includes('All 42 tests pass'),
        ),
    )
  } finally {
    await chat.close()
  }
})

test("agents' tools: machines, channel posts within their channels, other sessions' files, and a send limit", async () => {
  const chat = await chatHarness(['Coder', 'Writer'])
  try {
    const hub = await chat.startHub()
    const [coder, writer] = chat.sessions
    const call = (tool: string, args: Record<string, unknown> = {}) =>
      hub.agent(chat.owner, chat.ref(coder), tool, args)
    assert.deepEqual(await call('list_machines'), {
      machines: [{ machine: 'Workstation', sessions: 2, reachable: true }],
    })
    const listed = (await call('list_sessions')) as { sessions: { handle: string }[]; channels: string[] }
    assert.deepEqual(
      listed.sessions.map(item => item.handle),
      ['@writer'],
    )

    const channel = await hub.saveChannel(chat.owner, {
      name: 'release',
      topic: '',
      members: [chat.ref(coder), chat.ref(writer)],
    })
    assert.deepEqual(((await call('list_sessions')) as { channels: string[] }).channels, ['#release'])
    assert.deepEqual(await call('post_to_channel', { channel: '#release', message: 'Notes are drafted' }), {
      posted: true,
      channel: '#release',
    })
    await until(() => chat.messages().find(message => message.text === 'Notes are drafted'), 'the post')
    const post = chat.messages().find(message => message.text === 'Notes are drafted')!
    assert.equal(post.author.kind === 'session' && post.author.sessionId, coder.id)
    assert.equal(post.channelId, channel.id)
    await assert.rejects(call('post_to_channel', { channel: '#elsewhere', message: 'Hi' }), /not in #elsewhere/)

    // A file the writer received, copied into the coder's session.
    await chat.files.receive(null, writer.id, 'plan.txt', Buffer.from('The plan\n'))
    const fetched = (await call('fetch_file', { session: '@writer', file: 'plan.txt' })) as {
      file: { id: string; name: string }
    }
    assert.equal(fetched.file.name, 'plan.txt')
    assert.deepEqual((await chat.files.read(null, coder.id, fetched.file.id)).bytes, Buffer.from('The plan\n'))
    await assert.rejects(call('fetch_file', { session: '@writer', file: 'missing.txt' }), /has no file missing\.txt/)

    // Posts and messages share a per-minute limit.
    for (let index = 1; index < chatLimits.sendsPerMinute; index++)
      await call('post_to_channel', { channel: 'release', message: `Update ${index}` })
    await assert.rejects(call('post_to_channel', { channel: 'release', message: 'One too many' }), /Too many/)
  } finally {
    await chat.close()
  }
})

test('an agent reads what another session is doing and starts a new session that reports back', async () => {
  const chat = await chatHarness(['Coder', 'Reviewer'])
  try {
    const hub = await chat.startHub()
    const [coder, reviewer] = chat.sessions
    const { owner } = chat
    type Read = {
      running: boolean
      id: string
      note?: string
      activity?: string
      turns?: {
        status: string
        from: string
        prompt: string
        reply: string
        steps: number
        tools: string[]
        waitingFor?: string
      }[]
    }
    const call = (tool: string, args: Record<string, unknown> = {}) =>
      hub.agent(owner, chat.ref(coder), tool, args) as Promise<Record<string, unknown>>
    const read = (session: string, turns?: number) =>
      call('read_session', { session, ...(turns ? { turns } : {}) }) as Promise<Read>
    const reading = async (label: string, check: (seen: Read) => boolean, session = 'reviewer', turns = 2) => {
      for (const deadline = Date.now() + 20_000; Date.now() < deadline; await pause(100)) {
        const seen = await read(session, turns)
        if (check(seen)) return seen
      }
      throw new Error(`Timed out waiting for ${label}`)
    }

    // The session list names each session's ID, for search_history.
    const listed = (await call('list_sessions')) as { sessions: { handle: string; id: string }[] }
    assert.deepEqual(
      listed.sessions.map(item => [item.handle, item.id]),
      [['@reviewer', reviewer.id]],
    )

    // Reading a stopped session does not start it.
    const stopped = await read('@reviewer')
    assert.equal(stopped.running, false)
    assert.match(stopped.note!, new RegExp(`sessionId ${reviewer.id}`))
    assert.equal(chat.hosts.has(reviewer.id), false)

    const link = await hub.link(owner, chat.ref(reviewer))
    link.ensure(true)
    await until(() => link.state === 'live', 'the reviewer chat')
    const prompt = (key: string, text: string) =>
      link.request({ type: 'prompt', key, origin: { kind: 'user' }, prompt: [{ type: 'text', text }], files: [] })
    await prompt('check', 'Check the build')
    await reading('the finished turn', seen => seen.turns?.at(-1)?.status === 'done')
    // A turn that waits for the user's approval shows what it waits for.
    await prompt('approval', 'Please ask permission first')
    const waiting = await reading('the waiting turn', seen => Boolean(seen.turns?.at(-1)?.waitingFor), 'Reviewer')
    assert.equal(waiting.running, true)
    assert.deepEqual(
      waiting.turns!.map(turn => [
        turn.status,
        turn.from,
        turn.prompt,
        turn.reply,
        turn.steps,
        turn.tools,
        turn.waitingFor,
      ]),
      [
        [
          'done',
          'the user',
          'Check the build',
          'Fixture reply to: Check the build',
          1,
          ['Run fixture check'],
          undefined,
        ],
        [
          'running',
          'the user',
          'Please ask permission first',
          '',
          1,
          ['Run fixture check'],
          'approval: Run fixture check',
        ],
      ],
    )
    assert.deepEqual(
      (await read('reviewer', 1)).turns!.map(turn => turn.prompt),
      ['Please ask permission first'],
    )
    await assert.rejects(read('reviewer', 11), /from 1 to 10/)
    const asked = link.journal.entries.find(entry => entry.kind === 'permission')
    assert.ok(asked?.kind === 'permission')
    await link.request({ type: 'permission', request: asked.id, optionId: 'allow' })

    // A new session gets the task as a message from this session and replies to it.
    await assert.rejects(call('start_session', { name: 'Docs', message: 'Hi', tool: 'emacs' }), /tool is one of/)
    await assert.rejects(call('start_session', { name: 'Docs', message: 'Hi', machine: 'Elsewhere' }), /No machine/)
    await assert.rejects(call('start_session', { name: '', message: 'Hi' }), /not valid/)
    const started = await call('start_session', {
      name: 'Docs',
      message: 'Write the release notes',
      instructions: 'You write documentation.',
    })
    assert.deepEqual(chat.started, [
      {
        input: { name: 'Docs', rootDir: coder.rootDir, tool: 'claude', instructions: 'You write documentation.' },
        by: '@coder',
      },
    ])
    assert.equal(started.session, '@docs')
    const back = await until(
      () =>
        chat
          .deliveries()
          .find(item => item.sessionId === coder.id && item.source.kind === 'session' && item.source.reply),
      'the reply to the starting session',
    )
    await until(() => chat.deliveries().find(item => item.id === back.id)?.state === 'done', 'the reply turn')
    const docs = await read('@docs')
    assert.deepEqual(
      docs.turns!.map(turn => [turn.from, turn.prompt.split('\n')[0], turn.reply.split('\n')[0]]),
      [['From Coder', 'Write the release notes', 'Fixture reply to: Write the release notes']],
    )

    // At most a few an hour; one that could not be created does not count.
    await assert.rejects(call('start_session', { name: 'docs', message: 'Again' }), /already exists/)
    for (let index = 2; index <= chatLimits.sessionStartsPerHour; index++)
      await call('start_session', { name: `Helper ${index}`, message: 'Look into it' })
    await assert.rejects(call('start_session', { name: 'One more', message: 'Look' }), /started 5 sessions/)
    assert.equal(chat.started.length, chatLimits.sessionStartsPerHour)
    // Each started session answers, and its reply reaches this one.
    await until(
      () =>
        chat.deliveries().length === 2 * chatLimits.sessionStartsPerHour &&
        chat.deliveries().every(item => item.state === 'done'),
      'every first message and its reply',
    )
  } finally {
    await chat.close()
  }
})
