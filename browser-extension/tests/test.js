// Manual browser test of the pure helpers (no Node in this repo). The same cases are checked
// against a Rust mirror of audioOnlyUrl in crates/kinora-bridge (extension_files tests).
import { audioOnlyUrl, youtubeVideoId } from '../lib/audio_url.js';

const out = [];
let failed = 0;
const cases = await (await fetch('audio_url_cases.json')).json();
for (const c of cases) {
  const got = audioOnlyUrl(c.in);
  const ok = got === c.out;
  if (!ok) failed++;
  out.push(`${ok ? 'PASS' : 'FAIL'}  ${c.name}${ok ? '' : `\n      got:  ${got}\n      want: ${c.out}`}`);
}
for (const [u, id] of [
  ['https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1', 'dQw4w9WgXcQ'],
  ['https://m.youtube.com/shorts/abcDEF12345', 'abcDEF12345'],
  ['https://evil.example/watch?v=dQw4w9WgXcQ', null],
]) {
  const ok = youtubeVideoId(u) === id;
  if (!ok) failed++;
  out.push(`${ok ? 'PASS' : 'FAIL'}  youtubeVideoId ${u}`);
}
out.unshift(failed ? `${failed} FAILED` : 'ALL PASSED');
document.getElementById('out').textContent = out.join('\n');
