// How long each frame of a native scene shows, in seconds. Shared by the README
// GIFs and the promo video.
// Hold the starting point and result long enough to read. Intermediate frames
// come from changing the input and selecting the match inside GPUI.
const typing = (prefix, count) => Array.from({ length: count }, (_, i) => [prefix + i, i === count - 1 ? 1.7 : 0.16])
export const timelines = {
  'desktop-agents': [
    ['agents-start', 2.6],
    ['agents-step-0', 0.9],
    ['agents-step-1', 0.9],
    ['agents-payments-done', 2.6],
    ['agents-indexer-done', 2.2],
    ['agents-indexer', 4],
  ],
  'desktop-history': [
    ['history-ask', 2.4],
    ['history-search', 2.6],
    ['history-context', 1.6],
    ['history-answer', 5],
  ],
  'desktop-files': [
    ['files-start', 1.8],
    ['files-sent', 2.6],
    ['files-panel', 2.2],
    ['files-image', 2.8],
    ['files-proposal', 4],
  ],
  'desktop-upload': [
    ['upload-start', 2],
    ['upload-menu', 2.6],
    ['upload-progress-0', 0.5],
    ['upload-progress-1', 0.5],
    ['upload-progress-2', 0.5],
    ['upload-progress-3', 0.5],
    ['upload-pasted', 2.4],
    ['upload-answer', 4.5],
  ],
  'desktop-servers': [
    ['desktop-two-servers-split', 2.2],
    ['desktop-two-servers', 2.6],
    ['desktop-two-servers-picker', 1.8],
    ...typing('picker-', 8),
    ['selected', 3],
  ],
  'desktop-images': [
    ['image-start', 1.2],
    ['image-inline', 3],
    ['image-viewer', 3],
  ],
  'desktop-find': [['selected', 1.6], ['find', 1.3], ...typing('find-', 6), ['next-match', 2.6]],
  'desktop-todo': [
    ['todo-start', 2.0],
    ['todo-drawer', 2.8],
    ['todo-added', 2.2],
    ['todo-typed', 2.2],
    ['todo-answer', 3.8],
  ],
  'desktop-delegate': [
    ['delegate-ask', 2.2],
    ['delegate-sent', 2.4],
    ['delegate-working', 1.6],
    ['delegate-replied', 2.4],
    ['delegate-done', 4.0],
  ],
  // Only the promo video shows a pasted screenshot's placeholder; no GIF does.
  'desktop-paste': [
    ['paste-start', 1.4],
    ['paste-image', 1.6],
    ['paste-answer', 3],
  ],
}
