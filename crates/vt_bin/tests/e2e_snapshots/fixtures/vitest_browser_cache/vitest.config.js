import { playwright } from '@vitest/browser-playwright';
import { defineConfig } from 'vitest/config';
import { DefaultReporter } from 'vitest/node';

class NoTestSummaryReporter extends DefaultReporter {
  reportTestSummary() {}
}

// Keep each browser's own sandbox on, as an unmodified browser runs: on Linux
// each adds seccomp filters of its own, which trap syscalls into the
// browser's `SIGSYS` handlers.
//
// Playwright launches Chromium with `--no-sandbox` unless `chromiumSandbox`
// is set. Firefox's content sandbox is on by default; set its level anyway,
// to Firefox's default on each platform.
//
// Playwright has no Windows ARM64 build of Chromium or Firefox (it downloads
// x64 ones), which a native ARM64 preload DLL cannot inject into. Use the
// pre-installed native ARM64 Microsoft Edge and Firefox instead; Playwright
// drives an installed Firefox over WebDriver BiDi.
const windowsArm64 = process.platform === 'win32' && process.arch === 'arm64';

const chromium = playwright({
  launchOptions: {
    chromiumSandbox: true,
    ...(windowsArm64 ? { channel: 'msedge' } : {}),
  },
});

const firefoxSandboxLevel = { linux: 6, darwin: 3, win32: 9 }[process.platform];
// Work around a Windows-only shutdown deadlock in Playwright's bundled Firefox:
// `StartupOSIntegration.onStartupIdle` -> `CustomIconManager` ->
// `SelectableProfileService` can re-initialize `ProfilesDatastoreService`
// during `profile-change-teardown`, leaking an unclosed `<storeID>.sqlite`
// `AsyncShutdown` blocker when a short test exits soon after launch.
// An invalid path segment in `toolkit.profiles.storeID` makes `PathUtils.join`
// fail cleanly before `Sqlite.openConnection` runs; disabling Nimbus's
// datastore integration keeps Nimbus from touching the uninitialized service.
const firefoxUserPrefs = {
  'security.sandbox.content.level': firefoxSandboxLevel,
  ...(process.platform === 'win32'
    ? {
        'nimbus.profilesdatastoreservice.enabled': false,
        'toolkit.profiles.storeID': 'disabled/store',
      }
    : {}),
};
const firefox = playwright({
  launchOptions: {
    firefoxUserPrefs,
    ...(windowsArm64 ? { channel: 'moz-firefox' } : {}),
  },
});

export default defineConfig({
  plugins: [
    {
      name: 'browser-server-address',
      // Listen on an IP address instead of the default `localhost`. On Windows
      // that listens only on `::1`, but Firefox tries `127.0.0.1` first for
      // WebSockets and sometimes gives up when it is refused. Vitest before
      // 5.2.0 then hangs even though it reconnects (vitest-dev/vitest#10166).
      //
      // Vitest's fixed default browser server port (63315) can fall inside a
      // Windows excluded port range, where listening fails with EACCES and
      // Vite does not fall back to another port. Port 0 lets the OS choose.
      // Vitest replaces `test.api.port: 0` with the default and prints an
      // "API started at" line when `test.api` is set, so override both
      // after Vitest resolves `test.api`.
      enforce: 'post',
      config: {
        order: 'post',
        handler(config) {
          config.test.api.host = '127.0.0.1';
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
      // Each task picks one instance with `--browser`.
      instances: [
        { browser: 'chromium', provider: chromium },
        { browser: 'firefox', provider: firefox },
      ],
    },
  },
});
