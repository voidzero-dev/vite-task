import { execSync } from 'node:child_process';

import { defineConfig } from 'vite';

import config from './vite.config.js';

/** Whether an editor runs, looked up as Vite's dev server does to open a file in it. */
function editorRuns() {
  try {
    const processes = execSync('ps x -o comm=', { stdio: ['pipe', 'pipe', 'ignore'] });
    return processes.includes('/Visual Studio Code.app/');
  } catch {
    return 'unknown';
  }
}

export default defineConfig({
  ...config,
  plugins: [
    {
      name: 'runs-ps',
      buildStart() {
        console.log(`editor runs: ${editorRuns()}`);
      },
    },
  ],
});
