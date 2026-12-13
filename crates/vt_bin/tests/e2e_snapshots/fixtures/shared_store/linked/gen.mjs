import fs from 'node:fs';

// Writes `dist/app.txt` from `mode.txt`. With `fail` in it, writes
// `dist/marker.txt` and fails instead, like a build that stops halfway.
fs.mkdirSync('dist', { recursive: true });
const mode = fs.readFileSync('mode.txt', 'utf8').trim();
if (mode === 'fail') {
  fs.writeFileSync('dist/marker.txt', '');
  process.exitCode = 1;
} else {
  fs.writeFileSync('dist/app.txt', mode);
}
