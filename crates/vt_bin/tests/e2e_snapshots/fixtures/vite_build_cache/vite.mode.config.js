import { defineConfig } from 'vite';

// Every mode builds into `dist-mode`, which each build empties, under a file
// name that carries the mode.
const mode = process.env.APP_MODE;

export default defineConfig({
  logLevel: 'silent',
  define: { APP_MODE: JSON.stringify(mode) },
  build: {
    outDir: 'dist-mode',
    rollupOptions: {
      input: 'src/mode.js',
      output: { entryFileNames: `assets/main-${mode}.js` },
    },
  },
});
