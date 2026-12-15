/**
 * Commits, on top of the checked-out commit, versions of the crates with
 * artifact dependencies that stable Rust can build, and tags that commit.
 *
 * Usage: node make-commit.ts <prebuilt-dir> <tag> <download-url>
 *
 * Run at the root of a clean checkout of the commit to make usable with
 * stable Rust, with the repository's nightly toolchain. `<prebuilt-dir>` has
 * the files that build-artifact-deps.ts built from this commit for every OS.
 * The new commit, on no branch, removes the artifact dependencies, which
 * stable Cargo can't parse. Instead, each crate's `prebuilt.txt` lists its
 * prebuilt files as `<key> <sha256> <url>`, with each URL under
 * `<download-url>`, the tag's GitHub Release; its build script downloads the
 * file it needs from there.
 */
import { readFileSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, join, relative } from 'node:path';
import { artifactDeps, assetName } from './artifact-deps.ts';
import { fail, output, run } from './exec.ts';

/** The part of `cargo metadata --no-deps` output this reads. */
interface Metadata {
  packages: {
    name: string;
    manifest_path: string;
    dependencies: {
      name: string;
      kind: 'dev' | 'build' | null;
      target: string | null;
      artifact?: object | null;
    }[];
  }[];
}

const [prebuiltDir, tag, downloadUrl, ...rest] = process.argv.slice(2);
if (
  prebuiltDir === undefined ||
  tag === undefined ||
  downloadUrl === undefined ||
  rest.length > 0
) {
  fail('usage: node make-commit.ts <prebuilt-dir> <tag> <download-url>');
}
if (output('git', ['status', '--porcelain']) !== '') {
  fail('the checkout has uncommitted changes');
}
const sourceCommit = output('git', ['rev-parse', 'HEAD']).trim();

const metadata = JSON.parse(
  output('cargo', ['metadata', '--format-version', '1', '--no-deps']),
) as Metadata;
const deps = Object.values(artifactDeps).flat();
const manifests: string[] = [];
for (const crateName of new Set(deps.map((dep) => dep.crate))) {
  const cratePackage = metadata.packages.find(({ name }) => name === crateName);
  const artifactDependencies =
    cratePackage?.dependencies.filter((dependency) => dependency.artifact != null) ?? [];
  if (cratePackage === undefined || artifactDependencies.length === 0) {
    fail(`${crateName} has no artifact dependencies to remove`);
  }
  for (const { name, kind, target } of artifactDependencies) {
    run('cargo', [
      'remove',
      '--package',
      crateName,
      ...(kind === null ? [] : [`--${kind}`]),
      ...(target === null ? [] : ['--target', target]),
      name,
    ]);
  }

  const lines = deps
    .filter((dep) => dep.crate === crateName)
    .map((dep) => {
      const sha256 = createHash('sha256')
        .update(readFileSync(join(prebuiltDir, assetName(dep))))
        .digest('hex');
      return `${dep.key} ${sha256} ${downloadUrl}/${assetName(dep)}\n`;
    });
  const manifest = relative('.', join(dirname(cratePackage.manifest_path), 'prebuilt.txt'));
  writeFileSync(
    manifest,
    `# <key> <sha256> <url> of each prebuilt file; see build.rs.\n${lines.join('')}`,
  );
  manifests.push(manifest);
}

// The new commit belongs to no branch; only its tag points at it.
const short = sourceCommit.slice(0, 8);
run('git', ['checkout', '--quiet', '--detach']);
run('git', ['add', '--all']);
run('git', ['commit', '--quiet', '--file', '-'], {
  input: `chore: make ${short} usable with stable Rust

Removes the artifact dependencies, which need nightly Cargo. Instead,
the build scripts download the files built from ${short}, which
these list:

${manifests.join('\n')}
`,
  stdio: ['pipe', 'inherit', 'inherit'],
});
// A lightweight tag whatever the git configuration; fails if the tag exists.
run('git', ['update-ref', `refs/tags/${tag}`, 'HEAD', '']);
run('git', ['show', '--stat', '--format=%H%n%n%B', 'HEAD']);
