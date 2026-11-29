import type { HarnessId } from '../../shared/harnesses'
import { Antigravity } from './antigravity'
import { Claude } from './claude'
import { Codex } from './codex'
import { DeepSeek } from './deepseek'
import type { Harness } from './harness'
import { Kimi } from './kimi'
import { Nex } from './nex'
import { Omp, Pi } from './pi'

const adapters: Record<HarnessId, Harness> = {
  claude: new Claude(),
  codex: new Codex(),
  kimi: new Kimi(),
  deepseek: new DeepSeek(),
  antigravity: new Antigravity(),
  pi: new Pi(),
  omp: new Omp(),
  nex: new Nex(),
}
export const harness = (id: HarnessId) => adapters[id]
export const allHarnesses = () => Object.values(adapters)
