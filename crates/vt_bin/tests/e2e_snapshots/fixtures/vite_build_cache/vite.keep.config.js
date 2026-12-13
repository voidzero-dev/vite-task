import { readFileSync } from 'node:fs';
import { defineConfig } from 'vite';

// Builds into `dist-keep` without emptying it, under a file name that
// `label.txt` picks, like a build whose file names carry a content hash: the
// scripts of older builds stay.
const label = readFileSync('label.txt', 'utf8').trim();

export default defineConfig({
  logLevel: 'silent',
  define: { APP_MODE: JSON.stringify(label) },
  build: {
    outDir: 'dist-keep',
    emptyOutDir: false,
    rollupOptions: {
      input: 'src/mode.js',
      output: { entryFileNames: `assets/main-${label}.js` },
    },
  },
});
