# Make the promo video

The promo video introduces Outpost in about three minutes. It opens on the problem: more and more coding agents run on remote machines, and reaching them over SSH is rough. Then it answers each problem and shows how Outpost works, in a 3D world of machines, sessions, the server and your devices, and takes a fast tour of the features through the same product demos as the README, recorded again at twice the resolution. Two narrators trade lines over a music bed. Everything is generated, so the video can be made again after the product changes.

## What you need

- Everything the [README demos](../readme-demo/README.md) need: Node.js 24, the Desktop build prerequisites, Python 3, FFmpeg, and on Linux a virtual display with a software Vulkan renderer.
- An [ElevenLabs](https://elevenlabs.io/) API key, for the voices and the music.

## Make it

```sh
npm ci
npm run build:terminal
ELEVENLABS_API_KEY=… node scripts/promo-video/audio.mjs
node scripts/promo-video/record.mjs
node scripts/promo-video/render.mjs
```

The steps write to the ignored `test-results/promo-video/` directory:

- `audio.mjs` writes one take per line of narration, with its word timings, and a music bed, to `audio/`. It records a line again when its words or speaker change and keeps the other takes. The music is composed to the timeline, so run `render.mjs --plan` first, and delete `music.mp3` to compose it again after the timeline changes.
- `record.mjs` records the README demos for video into `recordings/`. Web scenes keep every frame Chromium paints and the pointer's path, and native scenes keep their full-size frames, including a few that only the video uses, such as a pasted screenshot's placeholder. It doesn't touch the README GIFs or `docs/images/`.
- `render.mjs` builds the timeline from the takes and the recordings, draws each frame of [the stage](stage/) in Chromium, and mixes the soundtrack. It writes `outpost.mp4`, at 1920×1080 and 30 frames a second, and `outpost.srt` with the same captions the picture shows.

To check one moment, render stills, such as `node scripts/promo-video/render.mjs --still 12,48.5`. `--from 50 --to 70` renders a part, `--plan` prints only the timeline, and `--mix` mixes the soundtrack again over a picture that's already rendered.

## Update the video in the README

The project README plays a copy under GitHub's 10 MB attachment limit: 720p, with a light denoise that takes out the film grain, in two passes. Set the video bitrate so the file comes to about 9.5 MB, in kbit/s 76000 ÷ the video's length in seconds, less 86 for the sound. For a 174-second video that's 350:

```sh
cd test-results/promo-video
filters='hqdn3d=1.5:1.5:6:6,scale=1280:720:flags=lanczos'
ffmpeg -i outpost.mp4 -vf "$filters" -c:v libx264 -preset veryslow -tune animation -b:v 350k -pass 1 -an -f null /dev/null
ffmpeg -i outpost.mp4 -vf "$filters" -c:v libx264 -preset veryslow -tune animation -b:v 350k -pass 2 \
  -c:a aac -b:a 80k -pix_fmt yuv420p -movflags +faststart outpost-readme.mp4
```

Drag `outpost-readme.mp4` into an issue or pull request comment on GitHub, then put the `https://github.com/user-attachments/assets/…` address it gives on a line of its own in the README. Leave the address bare: signed-in visitors can't play a video in a `<video>` tag.

## Change it

- The words are in [script.mjs](script.mjs): each scene's lines, who speaks them, the phrases its picture reacts to, and the pause after it. After changing a line, run `audio.mjs` again. The timeline follows the takes.
- Each take is cut just after the last letter ElevenLabs places, because takes can end in a stray half syllable.
- The music's lift lands on "Meet Outpost": `render.mjs` finds the loudest rise near the start of the score's Lift section and lines it up with the words.
- The scenes are in [scenes.js](stage/scenes.js). The 3D world is in [world.js](stage/world.js), with three.js, and the recordings' frames, pointer and highlight boxes are in [ui.js](stage/ui.js).
- Which recordings each feature shows, when they start, and which boxes point at what, are listed in `render.mjs`. A box gives a rectangle as fractions of the recording, and when it shows: from a native frame until another, or from a recorded click.
- Every animation is a function of time, so a frame always comes out the same, whichever order it's rendered in.
