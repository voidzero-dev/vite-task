import { playwright } from '@vitest/browser-playwright';
import { defineConfig } from 'vitest/config';
import { DefaultReporter } from 'vitest/node';

class NoTestSummaryReporter extends DefaultReporter {
  reportTestSummary() {}
}

// Playwright launches Chromium with `--no-sandbox` unless `chromiumSandbox`
// is set. Keep the browser's own sandbox on, as an unmodified browser runs:
// on Linux it adds a seccomp filter of its own, which traps syscalls into
// Chromium's `SIGSYS` handler.
//
// Playwright does not ship a Windows ARM64 Chromium build (it downloads x64
// `chrome-headless-shell-win64`), which a native ARM64 preload DLL cannot
// inject into. Use pre-installed native ARM64 Microsoft Edge instead.
const playwrightOptions = {
  launchOptions: {
    chromiumSandbox: true,
    ...(process.platform === 'win32' && process.arch === 'arm64' ? { channel: 'msedge' } : {}),
  },
};

export default defineConfig({
  plugins: [
    {
      name: 'browser-server-port',
      // Vitest's fixed default browser server port (63315) can fall inside a
      // Windows excluded port range, where listening fails with EACCES and
      // Vite does not fall back to another port. Port 0 lets the OS choose.
      // Vitest replaces `test.api.port: 0` with the default and prints an
      // "API started at" line when `test.api` is set, so override the port
      // after Vitest resolves `test.api`.
      enforce: 'post',
      config: {
        order: 'post',
        handler(config) {
          config.test.api.port = 0;
        },
      },
    },
  ],
  test: {
    // Prevent Vitest's default 300ms slow-test threshold from printing extra
    // per-test lines on slower CI runners and breaking snapshot stability.
    slowTestThreshold: Number.POSITIVE_INFINITY,
    reporters: [new NoTestSummaryReporter({ summary: false }), 'json'],
    outputFile: { json: 'dist/result.json' },
    browser: {
      enabled: true,
      headless: true,
      provider: playwright(playwrightOptions),
      instances: [{ browser: 'chromium' }],
    },
  },
});
