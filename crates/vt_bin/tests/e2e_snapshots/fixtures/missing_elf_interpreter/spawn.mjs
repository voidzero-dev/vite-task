import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import path from 'node:path';

// Bun's musl build, as a `node_modules` installed on Alpine holds it. Its ELF
// interpreter is musl's dynamic loader, which a glibc system lacks.
const arch = process.arch === 'arm64' ? 'aarch64' : 'x64';
const manifest = createRequire(import.meta.url).resolve(
  `@oven/bun-linux-${arch}-musl/package.json`,
);
const bun = path.join(path.dirname(manifest), 'bin', 'bun');

const result = spawnSync(bun, ['--version'], { stdio: 'inherit' });
console.log(result.error ? `spawn failed: ${result.error.code}` : `exited with ${result.status}`);
