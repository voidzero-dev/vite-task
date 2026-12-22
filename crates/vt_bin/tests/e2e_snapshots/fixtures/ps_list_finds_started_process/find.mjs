import { spawn } from 'node:child_process';
import { once } from 'node:events';
import path from 'node:path';
import psList from 'ps-list';

// Start a process and wait until it runs.
const child = spawn(process.execPath, ['-e', 'console.log("ready"); process.stdin.resume()'], {
  stdio: ['pipe', 'pipe', 'inherit'],
});
await once(child.stdout, 'data');

// Look it up among the running processes, as an "is it running?" check does.
const entry = (await psList()).find((listed) => listed.pid === child.pid);
const name = path.basename(process.execPath);
console.log(
  entry?.name === name
    ? 'found the started process by name'
    : `the started process is named ${entry?.name}, not ${name}`,
);

child.stdin.end();
await once(child, 'exit');
