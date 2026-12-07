// The promo video's narration: two voices trading lines, one scene after another.
// Each line is its own take. `cues` name moments the picture reacts to, as phrases
// spoken in the scene; `hold` is the pause after the scene's last line.
export const voices = {
  // ElevenLabs premade voices: "Sarah", confident and warm, and "Eric", smooth and trustworthy.
  sarah: {
    id: 'EXAVITQu4vr4xnSDxMaL',
    settings: { stability: 0.42, similarity_boost: 0.8, style: 0.3, use_speaker_boost: true, speed: 1.04 },
  },
  eric: {
    id: 'cjVigY5qzO86Huf0OWal',
    settings: { stability: 0.45, similarity_boost: 0.8, style: 0.25, use_speaker_boost: true, speed: 1.04 },
  },
}
export const model = 'eleven_multilingual_v2'

export const scenes = [
  {
    id: 'hook',
    lines: [
      [
        'sarah',
        'Coding agents have changed how we build software. Claude Code, Codex, Kimi. They can work for hours on their own.',
      ],
      [
        'eric',
        'And more and more, that work runs on remote machines. A workstation at home, a GPU box, a server in the cloud. Usually, more than one.',
      ],
    ],
    cues: {
      codex: 'Codex',
      kimi: 'Kimi',
      hours: 'for hours',
      machine: 'remote machines',
      workstation: 'A workstation',
      gpu: 'a GPU box',
      cloud: 'a server in the cloud',
      more: 'more than one',
    },
    hold: 0.8,
  },
  {
    id: 'friction',
    lines: [
      ['eric', 'But reaching them is still rough.'],
      ['sarah', 'Your SSH connection drops, and the agent goes down with it.'],
      ['eric', "A screenshot won't paste into a remote terminal."],
      ['sarah', "And with sessions on every machine, you don't know which one is waiting for you."],
      ['eric', 'Every one of those costs you time. And an agent left waiting gets nothing done.'],
    ],
    cues: {
      rough: 'still rough',
      drops: 'connection drops',
      down: 'goes down',
      screenshot: 'A screenshot',
      paste: "won't paste",
      sessions: 'with sessions',
      waiting: 'waiting for you',
      costs: 'costs you time',
      nothing: 'gets nothing done',
    },
    hold: 0.6,
  },
  {
    id: 'reveal',
    lines: [['sarah', 'Meet Outpost. It fixes all of that.']],
    cues: { meet: 'Meet Outpost', fixes: 'fixes all of that' },
    hold: 0.6,
  },
  {
    id: 'how',
    lines: [
      ['eric', "Here's how. Each of your machines runs a small Outpost service, which hosts your agents' sessions."],
      ['sarah', 'An Outpost server connects them to you, in Outpost Desktop, or in the browser on your phone.'],
    ],
    cues: {
      service: 'Outpost service',
      sessions: 'which hosts',
      server: 'An Outpost server',
      desktop: 'Outpost Desktop',
      phone: 'on your phone',
    },
    hold: 0.6,
  },
  {
    id: 'tour',
    lines: [['sarah', "It can do so much. Let's take a quick tour."]],
    cues: { much: 'so much', tour: 'quick tour' },
    hold: 0.6,
  },
  {
    id: 'window',
    lines: [
      ['eric', 'It starts with one window. Agents from every machine sit side by side, in tabs and split panes.'],
      ['sarah', 'When one finishes and waits for you, its tab rings a bell, even in the background.'],
    ],
    cues: {
      one: 'one window',
      side: 'side by side',
      finishes: 'When one finishes',
      bell: 'rings a bell',
      background: 'in the background',
    },
    hold: 0.6,
  },
  {
    id: 'resume',
    lines: [
      [
        'sarah',
        'Close your laptop, or lose your connection, and your agents keep working. Their sessions run on the machine, not on your laptop.',
      ],
      ['eric', 'Pick one up again from any device, even your phone. Answer its question, and it carries right on.'],
    ],
    cues: {
      close: 'Close your laptop',
      lose: 'lose your connection',
      working: 'keep working',
      machine: 'on the machine',
      pick: 'Pick one up',
      phone: 'even your phone',
      answer: 'Answer its question',
      carries: 'carries right on',
    },
    hold: 0.6,
  },
  {
    id: 'files',
    lines: [
      [
        'sarah',
        "Files go both ways. Drag a log onto a session, and it's uploaded to the machine, with its path in the prompt.",
      ],
      ['eric', 'Paste a screenshot, and it just works, like in a local terminal.'],
      [
        'sarah',
        'And when an agent has something to show you, like screenshots of its work, or the proposal it just wrote, it sends them back. They land in the top-right corner of your terminal, ready to open.',
      ],
    ],
    cues: {
      both: 'both ways',
      drag: 'Drag a log',
      uploaded: "it's uploaded",
      path: 'its path',
      paste: 'Paste a screenshot',
      screenshot: 'a screenshot',
      works: 'it just works',
      show: 'something to show you',
      sends: 'sends them back',
      land: 'They land',
      corner: 'top-right corner',
      open: 'ready to open',
    },
    hold: 0.6,
  },
  {
    id: 'history',
    lines: [
      ['eric', "Now, here's the one you'll love."],
      [
        'sarah',
        'Every agent can search what every other agent has done. All your coding tools, on all your machines, searched by meaning.',
      ],
      ['eric', 'So Claude Code can find how Codex fixed this exact bug last month, on another machine.'],
    ],
    cues: {
      love: "you'll love",
      every: 'Every agent can search',
      tools: 'All your coding tools',
      meaning: 'by meaning',
      claude: 'So Claude Code',
      fixed: 'Codex fixed',
      another: 'on another machine',
    },
    hold: 0.6,
  },
  {
    id: 'web',
    lines: [
      [
        'sarah',
        'Your server has a web app, too. Add a machine, and watch it come online, with its coding tools ready.',
      ],
      ['eric', "Then start a session in the browser, and it's there on every device."],
    ],
    cues: {
      web: 'a web app',
      machine: 'Add a machine',
      online: 'come online',
      start: 'start a session',
      every: 'every device',
    },
    hold: 0.6,
  },
  {
    id: 'chat',
    lines: [
      [
        'sarah',
        "When one agent isn't enough, let them team up. A builder and a reviewer, on different machines, in one channel.",
      ],
      ['eric', 'Mention the one who should answer, and share the files they both need.'],
    ],
    cues: {
      team: 'team up',
      builder: 'A builder',
      reviewer: 'a reviewer',
      channel: 'one channel',
      mention: 'Mention the one',
      share: 'share the files',
    },
    hold: 0.6,
  },
  {
    id: 'servers',
    lines: [
      ['eric', 'And if you keep work and personal projects separate, so can Outpost.'],
      [
        'sarah',
        'Run one server inside your company network, and another in the cloud. One window holds both, and they never mix.',
      ],
    ],
    cues: {
      separate: 'projects separate',
      company: 'company network',
      cloud: 'in the cloud',
      both: 'holds both',
      mix: 'never mix',
    },
    hold: 0.6,
  },
  {
    id: 'proxy',
    lines: [['eric', 'Behind a proxy? Set it once on the machine, test it, and choose it for any session.']],
    cues: { behind: 'Behind a proxy', set: 'Set it once', test: 'test it', choose: 'choose it' },
    hold: 0.6,
  },
  {
    id: 'activity',
    lines: [['sarah', 'And everything that happens is on the record, ready to send to your own webhooks.']],
    cues: { record: 'on the record', webhooks: 'your own webhooks' },
    hold: 0.6,
  },
  {
    id: 'outro',
    lines: [
      ['eric', "That's Outpost."],
      ['sarah', 'Your agents, on your machines, through your own servers.'],
      ['eric', 'Free and open source. Get it on GitHub.'],
    ],
    cues: { name: "That's Outpost", agents: 'Your agents', free: 'Free and open source', github: 'Get it on GitHub' },
    hold: 2.6,
  },
]
