/**
 * Builds a crate that depends on fspy and vt at a `stable-rust-*` tag, the
 * way a consumer does, and checks that fspy tracks a file the crate reads.
 * Then checks that Node loads the tag's vt addon for the target.
 *
 * Usage: node check.ts <repository> <tag> <prebuilt-dir> [<target>]
 *
 * `<repository>` is a local clone that has `<tag>`; Cargo fetches fspy and vt
 * from it by git URL. `<prebuilt-dir>` has the files of the tag's GitHub
 * Release, which may not exist yet; the build scripts read the files from
 * there instead of downloading them. The crate is built in a temporary folder
 * outside this repository, so it uses the default toolchain (set
 * `RUSTUP_TOOLCHAIN` to pick another) and none of this repository's Cargo
 * configuration. `<target>` defaults to the host, and the Node running this
 * script must run on it.
 */
import { copyFileSync, cpSync, mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { artifactDeps, assetName } from './artifact-deps.ts';
import { fail, output, run } from './exec.ts';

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
  ['add', 'fspy', 'vt', '--git', pathToFileURL(resolve(repository)).href, '--tag', tag],
  options,
);
run('cargo', ['run', ...(target === undefined ? [] : ['--target', target])], {
  ...options,
  env: { ...process.env, VITE_TASK_PREBUILT_DIR: resolve(prebuiltDir) },
});

// The addon vt embeds for the target. Like the `cargo` calls, `rustc` runs in
// the crate to use the default toolchain.
const napiClientTarget = target ?? /^host: (.+)$/m.exec(output('rustc', ['-vV'], options))?.[1];
const napiClientDep = Object.values(artifactDeps)
  .flat()
  .find((dep) => dep.crate === 'vt' && dep.key === napiClientTarget);
if (napiClientDep === undefined) {
  fail(`vt has no prebuilt addon for ${napiClientTarget}`);
}
const napiClient = join(crate, 'vt_client_napi.node');
copyFileSync(join(prebuiltDir, assetName(napiClientDep)), napiClient);
process.dlopen({ exports: {} }, napiClient);
console.log(`Node loaded vt's addon for ${napiClientTarget}`);
