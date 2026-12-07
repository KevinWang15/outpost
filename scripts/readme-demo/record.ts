import { execFileSync } from 'node:child_process'
import { copyFile, mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { setTimeout as pause } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import type { Locator, Page, TestInfo } from '@playwright/test'

const destination = fileURLToPath(new URL('../../docs/images/', import.meta.url))
const fps = 8

// Capture only the browser viewport. The pointer is a recording aid. All clicks
// and keystrokes below are dispatched by Playwright to the actual app controls.
export async function record(
  page: Page,
  info: TestInfo,
  scene: (click: (control: Locator) => Promise<void>, point: (control: Locator) => Promise<void>) => Promise<void>,
) {
  const frames = info.outputPath('frames')
  await mkdir(frames, { recursive: true })
  await page.evaluate(() => {
    const pointer = document.createElement('div')
    pointer.setAttribute('aria-hidden', 'true')
    pointer.setAttribute('popover', 'manual')
    pointer.style.cssText =
      'position:fixed;inset:auto;margin:0;left:-24px;top:-24px;transform:translate(-50%,-50%);width:18px;height:18px;border-radius:50%;border:2px solid #1963cf;background:#60a5fa44;box-shadow:0 0 0 2px white;pointer-events:none;padding:0'
    document.body.append(pointer)
    pointer.showPopover()
    document.addEventListener(
      'pointermove',
      e => {
        // Opening a modal puts it in the top layer above earlier popovers.
        pointer.hidePopover()
        pointer.showPopover()
        pointer.style.left = e.clientX + 'px'
        pointer.style.top = e.clientY + 'px'
      },
      true,
    )
  })
  let x = 35,
    y = 42
  await page.mouse.move(x, y)
  // Move the pointer onto a control, as a person would before using it.
  async function point(control: Locator) {
    await control.click({ trial: true })
    const rect = await control.boundingBox()
    if (!rect) throw new Error('Cannot point to a hidden demo control')
    const endX = rect.x + rect.width / 2,
      endY = rect.y + rect.height / 2
    const startX = x,
      startY = y
    for (let step = 1; step <= 10; step++) {
      const t = step / 10
      await page.mouse.move(startX + (endX - startX) * t, startY + (endY - startY) * t)
      await pause(26)
    }
    x = endX
    y = endY
    await pause(280)
  }
  async function click(control: Locator) {
    await point(control)
    await control.click()
    await pause(520)
  }
  let recording = true
  const capture = (async () => {
    let index = 0
    while (recording) {
      const start = performance.now()
      await page.screenshot({ path: join(frames, String(index++).padStart(5, '0') + '.png'), timeout: 5000 })
      await pause(Math.max(0, 1000 / fps - (performance.now() - start)))
    }
  })()
  try {
    await Promise.race([
      capture,
      (async () => {
        await pause(900)
        await scene(click, point)
        await pause(1800)
      })(),
    ])
  } finally {
    recording = false
    await capture
  }
  const gif = info.outputPath(info.title + '.gif')
  execFileSync('ffmpeg', [
    '-hide_banner',
    '-loglevel',
    'error',
    '-y',
    '-framerate',
    String(fps),
    '-i',
    join(frames, '%05d.png'),
    '-filter_complex',
    'split[a][b];[a]palettegen[p];[b][p]paletteuse=dither=bayer:bayer_scale=4:diff_mode=rectangle',
    '-loop',
    '0',
    gif,
  ])
  await mkdir(destination, { recursive: true })
  await copyFile(gif, join(destination, info.title + '.gif'))
}
