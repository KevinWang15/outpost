// `outpost-terminal agent nex NEX`: Nex's ACP server. Nex's session/load
// replays the conversation after it has answered, where a prompt queued at
// start could take the replay as its own. This opens conversations with
// session/resume instead and replays them from the session file first.
import { Nex } from '../harnesses/nex'
import { relay } from './relay'
import { resumeAsLoad } from './replay'

export function nexAgent(executable: string) {
  const harness = new Nex()
  return relay(
    executable,
    ['acp'],
    resumeAsLoad(sessionId => harness.messages(harness.home(process.env), sessionId), 'Nex'),
  )
}
