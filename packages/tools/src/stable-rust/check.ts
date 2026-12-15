/**
 * Builds a crate that depends on fspy at a `stable-rust-*` tag, the way a
 * consumer does, and checks that fspy tracks a file the crate reads.
 *
 * Usage: node check.ts <repository> <tag> <prebuilt-dir> [<target>]
 *
 * `<repository>` is a local clone that has `<tag>`; Cargo fetches fspy from it
 * by git URL. `<prebuilt-dir>` has the files of the tag's GitHub Release, which
 * may not exist yet; fspy's build script reads its preload from there instead
 * of downloading it. The crate is built in a temporary folder outside this
 * repository, so it uses the default toolchain (set `RUSTUP_TOOLCHAIN` to pick
 * another) and none of this repository's Cargo configuration.
 */
import { cpSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { fail, run } from './exec.ts';

const [repository, tag, prebuiltDir, target, ...rest] = process.argv.slice(2);
if (repository === undefined || tag === undefined || prebuiltDir === undefined || rest.length > 0) {
  fail('usage: node check.ts <repository> <tag> <prebuilt-dir> [<target>]');
}

const crate = mkdtempSync(join(tmpdir(), 'stable-rust-check-'));
cpSync(join(import.meta.dirname, 'check'), crate, { recursive: true });

const options = { cwd: crate };
run('cargo', ['--version'], options);
run(
  'cargo',
  ['add', 'fspy', '--git', pathToFileURL(resolve(repository)).href, '--tag', tag],
  options,
);
run('cargo', ['run', ...(target === undefined ? [] : ['--target', target])], {
  ...options,
  env: { ...process.env, VITE_TASK_PREBUILT_DIR: resolve(prebuiltDir) },
});
