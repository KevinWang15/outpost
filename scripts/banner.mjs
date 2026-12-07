// Render the README banner, docs/images/banner.png, from scripts/banner.html.
// Usage: node scripts/banner.mjs
import { chromium } from '@playwright/test'
import sharp from 'sharp'

// The page loads its fonts and logo from the repository, by relative path.
const browser = await chromium.launch({ args: ['--allow-file-access-from-files'] })
try {
  const page = await browser.newPage({ viewport: { width: 1600, height: 560 }, deviceScaleFactor: 2 })
  await page.goto(new URL('./banner.html', import.meta.url).href)
  await page.evaluate(async () => {
    const { fonts, images } = globalThis.document
    await fonts.ready
    await Promise.all([...images].map(image => image.decode()))
    if (![...fonts].every(font => font.status === 'loaded')) throw new Error('A banner font did not load')
  })
  const path = new URL('../docs/images/banner.png', import.meta.url).pathname
  // The banner's rounded corners stay transparent. A 256-colour palette keeps it
  // near a quarter of the size, with no visible difference.
  const shot = await page.locator('.banner').screenshot({ omitBackground: true })
  await sharp(shot).png({ palette: true, quality: 95, effort: 10, compressionLevel: 9 }).toFile(path)
  console.log(path)
} finally {
  await browser.close()
}
