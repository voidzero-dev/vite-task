import { defineConfig } from 'vite';

// One output folder per target, each emptied by its own build.
const target = process.env.TARGET;

export default defineConfig({
  logLevel: 'silent',
  build: {
    outDir: `dist/${target}`,
    rollupOptions: {
      input: `src/${target}.js`,
      output: { entryFileNames: 'index.js' },
    },
  },
});
