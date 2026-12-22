import { spawnSync } from 'node:child_process';

function run(command, args) {
  const { status, stdout, stderr } = spawnSync(command, args, { encoding: 'utf8' });
  // `vt run` prints the command first, and a blank line at the end.
  const output = [stdout.replace(/^\$ .*\n/, ''), stderr].map((text) => text.trimEnd()).join('');
  return { status, output };
}

const outside = run('codex', ['sandbox', '-P', ':workspace', 'vtt', 'print', 'sandboxed']);
const inside = run('vt', ['run', 'sandboxed']);

if (inside.status === outside.status && inside.output === outside.output) {
  console.log('same result inside and outside `vt run`');
} else {
  console.log(`different result inside \`vt run\`: exit code ${inside.status}\n${inside.output}`);
}
