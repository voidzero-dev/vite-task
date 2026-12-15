/**
 * Builds, for one OS, the artifact dependencies that `stable-rust-*` tags
 * replace with prebuilt files, and puts them in `<out-dir>` under their names
 * as assets of the tag's GitHub Release.
 *
 * Usage: node build-artifact-deps.ts <linux|macos|windows> <out-dir>
 *
 * Run at the root of the checkout, with the repository's nightly toolchain.
 */
import { copyFileSync, mkdirSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { artifactDeps, assetName } from './artifact-deps.ts';
import { fail, run } from './exec.ts';

const [os, outDir, ...rest] = process.argv.slice(2);
const toBuild = os === undefined ? undefined : artifactDeps[os];
if (toBuild === undefined || outDir === undefined || rest.length > 0) {
  fail('usage: node build-artifact-deps.ts <linux|macos|windows> <out-dir>');
}

// Pin the target directory, which Cargo configuration can move.
const targetDir = resolve(process.env['CARGO_TARGET_DIR'] ?? 'target');

mkdirSync(outDir, { recursive: true });
for (const dep of toBuild) {
  const env: NodeJS.ProcessEnv = { ...process.env, CARGO_TARGET_DIR: targetDir };
  if (dep.rustflags !== undefined) {
    env['RUSTFLAGS'] = dep.rustflags;
  }
  const target = dep.glibc === undefined ? dep.target : `${dep.target}.${dep.glibc}`;
  run(
    'cargo',
    [...dep.build, '--locked', '--release', '--package', dep.package, '--target', target],
    { env },
  );
  copyFileSync(join(targetDir, dep.target, 'release', dep.file), join(outDir, assetName(dep)));
}
