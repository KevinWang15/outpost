# Record the Outpost demos

Run the capture locally on a Mac or Linux development machine. The native scenes use the real GPUI renderer with sample sessions and scripted terminal output. The web scenes use Playwright against a fresh local Outpost server and machine service per scene, with fixture coding tools. Recording uses its own workspace and requires no provider account.

## First run

Install Node.js 24, the native Desktop build prerequisites (including Rust), Python 3, and FFmpeg. Linux needs a graphical display or a virtual display with a software Vulkan renderer. The [onboarding container](../onboarding-capture/Dockerfile) lists the native Linux dependencies.

```sh
npm ci
cargo build --locked -p outpost-server -p outpost-machine
npx playwright install chromium
npm run docs:demo
```

The command writes seventeen looping GIFs to `docs/images/`. The README and the in-app guide share some of them; `desktop-agents`, `desktop-history`, `desktop-files`, `desktop-upload`, `desktop-todo`, `desktop-delegate`, `providers`, and `web-terminal` appear in the README, `proxy` in neither, and `desktop-find`, `shared-files`, and `activity` only in the guide. Leave loopback ports 3128, 4197, and 4198 free. The proxy scene runs a stand-in proxy on 3128 that answers Outpost's proxy test itself. To use an installed Google Chrome instead of Playwright Chromium, set `OUTPOST_DEMO_BROWSER=chrome`.

## Update one section

Pass one or more scene names to capture just those demos. Native-only runs need the Rust toolchain and FFmpeg. Web-only runs need the machine binary, browser, and FFmpeg.

```sh
npm run docs:demo -- desktop-agents desktop-history desktop-files desktop-upload
npm run docs:demo -- desktop-servers desktop-images desktop-find desktop-todo desktop-delegate
npm run docs:demo -- local-machine new-session
npm run docs:demo -- channel shared-files activity proxy providers web-terminal
```

Edit [the native capture](../../desktop/native/workspace/onboarding_screenshots.rs) for the agents overview, history search, files from an agent, dropped uploads, the multi-server picker, scrollback search, or the inline image viewer. Its headless window has no macOS window buttons, so the capture turns off the title bar space Desktop keeps for them; a Mac and a Linux machine record the same layout. Edit [the browser scenes](scenes.spec.ts) for machine setup, creating sessions, Chat, files, activity, proxies, or the web terminal. The web terminal scene scripts the terminal's output; the page and its message box are the app's own. [The capture script](capture.mjs) chooses the scenes, and [timelines.mjs](timelines.mjs) sets how long each native frame shows. Intermediate PNGs live in the ignored `test-results/readme-demo/` directory. Open the GIF at README width and check the first frame, the interaction, and the end state before committing.

The [promo video](../promo-video/README.md) records the same scenes at video quality, with `OUTPOST_DEMO_VIDEO` set to a directory. In that mode the capture writes frames there and leaves the GIFs alone.

For the separate still images, use `npm run docs:capture` for the workspace and web terminal, or `npm run onboarding:capture` for the [onboarding screenshots](../onboarding-capture/README.md). `npm run docs:banner` draws the README banner from [banner.html](../banner.html), which you can also open in a browser.
