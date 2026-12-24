/**
 * Writes `crates/fspy/THIRD-PARTY-LICENSES`, the notices for the third-party
 * code in the prebuilt files that `crates/fspy/build.rs` embeds: the preloads,
 * and the macOS binaries that it downloads. Cargo's dependency graph doesn't
 * show either to a consumer of a `prebuilt-*` tag.
 *
 * Usage: node third-party-licenses.ts
 *
 * Run at the root of a checkout with submodules, with the repository's
 * toolchain. CI fails if this changes the file, so run it after a change to
 * the preloads' dependencies or to `MACOS_BINARY_DOWNLOADS`.
 */
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { artifactDeps } from './artifact-deps.ts';
import { fail, output, run } from './exec.ts';

/** The part of a `cargo metadata` package this reads. */
interface Package {
  name: string;
  version: string;
  license: string | null;
  authors: string[];
  source: string | null;
  manifest_path: string;
}

const noticeFile = 'crates/fspy/THIRD-PARTY-LICENSES';

// coreutils has modified copies of these crates in its own source: `utf-8` in
// `wc` and `shell-words` in `env`. Search the source for others when updating
// coreutils. It also copies from `rand`, which it links too.
const cratesCopiedByCoreutils = ['utf-8 0.7.6', 'shell-words 1.1.0'];

const temporaryDir = mkdtempSync(join(tmpdir(), 'third-party-licenses-'));
process.on('exit', () => rmSync(temporaryDir, { recursive: true, force: true }));

function download(url: string): string {
  return output('curl', ['-fsSL', '--retry', '3', url]);
}

/** Unpacks the `.tar.gz` file at `url` and returns the folder it is in. */
function downloadArchive(url: string): string {
  const dir = join(temporaryDir, basename(url));
  mkdirSync(dir);
  const archive = join(dir, 'archive.tar.gz');
  run('curl', ['-fsSL', '--retry', '3', '--output', archive, url]);
  run('tar', ['-xzf', archive, '-C', dir]);
  return dir;
}

function cargoMetadata(args: readonly string[]): Package[] {
  const metadata = output('cargo', ['metadata', '--format-version', '1', ...args]);
  return (JSON.parse(metadata) as { packages: Package[] }).packages;
}

/** The crates, as `<name> <version>`, that Cargo links for any of `targets`. */
function linkedCrates(targets: readonly string[], args: readonly string[]): string[] {
  return targets.flatMap((target) =>
    output('cargo', [
      'tree',
      '--locked',
      '--target',
      target,
      '--edges',
      'normal,no-proc-macro',
      '--prefix',
      'none',
      '--format',
      '{p}',
      ...args,
    ])
      .split('\n')
      .filter((line) => line !== '')
      .map((line) => line.split(' ', 2).join(' ').replace(' v', ' ')),
  );
}

/** Finds a crate's license files, and those of C sources bundled with it. */
function licenseFiles(dir: string): string[] {
  return readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile() && !/\.(c|h|rs)$/.test(entry.name))
    .map((entry) => join(entry.parentPath, entry.name))
    .filter((path) =>
      /[/\\](licen[sc]es?|copying|copyright|notice|unlicense)[^/\\]*([/\\][^/\\]+)?$/i.test(path),
    )
    .sort();
}

function isMit(text: string): boolean {
  return text.includes('Permission is hereby granted, free of charge');
}

function isLicenseText(text: string): boolean {
  return (
    isMit(text) ||
    /TERMS AND CONDITIONS|Redistribution and use|CC0 1\.0 Universal|unencumbered|'as-is'/.test(text)
  );
}

const standardTexts = new Map<string, string>();

/** The text of `license` for a crate that has no license file. */
function standardText(license: string, copyright: string): string {
  const id = ['MIT', 'Apache-2.0', 'BSD-3-Clause'].find((name) =>
    license.split(/[ /()]+/).includes(name),
  );
  if (id === undefined) {
    fail(`no standard text for the license '${license}' of ${copyright}`);
  }
  let text = standardTexts.get(id);
  if (text === undefined) {
    text = download(
      `https://raw.githubusercontent.com/spdx/license-list-data/v3.27.0/text/${id}.txt`,
    );
    standardTexts.set(id, text);
  }
  return id === 'Apache-2.0'
    ? `Copyright ${copyright}\n\n${text}`
    : text.replace(/<year> <(copyright holders|owner)>/, () => copyright);
}

const texts = new Map<string, { text: string; usedBy: Set<string> }>();

function addText(content: string, usedBy: string): void {
  const text = content
    .replaceAll('\r\n', '\n')
    .replaceAll(/[ \t]+$/gm, '')
    .replace(/^\n+/, '')
    .trimEnd();
  // Copies of a license often differ only in line breaks and indentation.
  const key = text.replaceAll(/\s+/g, ' ').trim();
  const entry = texts.get(key) ?? { text, usedBy: new Set() };
  texts.set(key, entry);
  entry.usedBy.add(usedBy);
}

const sections: string[] = [];

function addSection(title: string, components: readonly string[], crates: readonly Package[]) {
  const byLabel = new Map(crates.map((crate) => [`${crate.name} ${crate.version}`, crate]));
  // Sorted, so that a changed dependency doesn't move the others.
  const entries = [...byLabel].sort(([a], [b]) => (a < b ? -1 : 1));
  const crateLines = entries.map(([label, crate]) => {
    const { name, version, license, authors, manifest_path: manifest } = crate;
    if (license === null) {
      fail(`${label} has no license field`);
    }
    let contents = licenseFiles(dirname(manifest)).map((path) => readFileSync(path, 'utf8'));
    // Where MIT is one of the choices, the Apache license isn't needed.
    if (/\bMIT\b/.test(license) && !license.includes(' AND ') && contents.some(isMit)) {
      contents = contents.filter((text) => !/^\s*Apache License/i.test(text));
    }
    // Some crates have no license file, or one that only names the licenses.
    if (!contents.some(isLicenseText)) {
      const names = authors.map((author) => author.replace(/ *<.*>/, ''));
      contents.push(standardText(license, names.join(', ') || `The ${name} authors`));
    }
    for (const text of contents) {
      addText(text, label);
    }
    return `${label} (${license}) https://crates.io/crates/${name}/${version}`;
  });
  const lines = [...components, ...crateLines];
  sections.push(`${title}:\n\n${lines.map((line) => `- ${line}\n`).join('')}`);
}

const rust = 'Rust standard library';
const rustLine = `${rust} (MIT OR Apache-2.0) https://github.com/rust-lang/rust/blob/main/COPYRIGHT`;
addText(standardText('MIT', 'The Rust Project Contributors'), rust);

// The macOS binaries.
const buildScript = readFileSync('crates/fspy/build.rs', 'utf8');
const urls = [...buildScript.matchAll(/^ +url: "(.+)",$/gm)].map((match) => match[1] ?? '');
const coreutilsUrls = urls.filter((url) => url.includes('/uutils/coreutils/'));
const [coreutilsVersion, ...otherCoreutils] = new Set(
  coreutilsUrls.map((url) => /\/download\/([^/]+)\//.exec(url)?.[1]),
);
const oilsUrls = urls.filter((url) => url.includes('/oils-for-unix-build/'));
const [oilsRelease, ...otherOils] = new Set(
  oilsUrls.map((url) => /\/oils-for-unix-([^/]+-git-[0-9a-f]{40})\//.exec(url)?.[1]),
);
if (
  coreutilsVersion === undefined ||
  oilsRelease === undefined ||
  otherCoreutils.length + otherOils.length > 0 ||
  coreutilsUrls.length + oilsUrls.length !== urls.length
) {
  fail('update this script for the new downloads in crates/fspy/build.rs');
}

const coreutilsDir = join(
  downloadArchive(
    `https://github.com/uutils/coreutils/archive/refs/tags/${coreutilsVersion}.tar.gz`,
  ),
  `coreutils-${coreutilsVersion}`,
);
// The features of the release build: see its .github/workflows/CICD.yml.
const coreutilsArgs = [
  '--manifest-path',
  join(coreutilsDir, 'Cargo.toml'),
  '--features',
  'feat_os_macos',
];
const coreutilsTargets = ['aarch64-apple-darwin', 'x86_64-apple-darwin'];
const coreutilsCrates = new Set([
  ...linkedCrates(coreutilsTargets, coreutilsArgs),
  ...cratesCopiedByCoreutils,
]);
// The paths in the binaries also show the crates that the standard library
// links, which aren't in coreutils' lockfile.
for (const url of coreutilsUrls) {
  const path = join(downloadArchive(url), basename(url, '.tar.gz'), 'coreutils');
  const binary = readFileSync(path, 'latin1');
  for (const [, name, version] of binary.matchAll(
    /(?:registry\/src\/[^/]+|rust\/deps)\/([\w-]+?)-(\d+\.\d+\.\d+[^/]*)\//g,
  )) {
    coreutilsCrates.add(`${name} ${version}`);
  }
}
const coreutilsPackages = new Map(
  cargoMetadata([
    '--locked',
    ...coreutilsArgs,
    ...coreutilsTargets.flatMap((target) => ['--filter-platform', target]),
  ]).map((crate) => [`${crate.name} ${crate.version}`, crate]),
);
addText(readFileSync(join(coreutilsDir, 'LICENSE'), 'utf8'), 'uutils coreutils');
addSection(
  `coreutils ${coreutilsVersion}, embedded on macOS`,
  [
    `uutils coreutils ${coreutilsVersion} (MIT) https://github.com/uutils/coreutils/tree/${coreutilsVersion}`,
    rustLine,
  ],
  [...coreutilsCrates].flatMap((label) => {
    const crate = coreutilsPackages.get(label);
    if (crate !== undefined) {
      // coreutils' license covers the crates of its own workspace.
      return crate.source === null ? [] : [crate];
    }
    const [name, version] = label.split(' ');
    const id = `${name}-${version}`;
    const dir = downloadArchive(`https://static.crates.io/crates/${name}/${id}.crate`);
    return cargoMetadata(['--no-deps', '--manifest-path', join(dir, id, 'Cargo.toml')]);
  }),
);

// Oils' own license also names yajl, which only its Python build uses. The
// C++ build has code from Python: `os_path`, the pgen2 parser, and parts of the
// `mycpp` runtime.
const [oilsVersion, oilsCommit] = oilsRelease.split('-git-');
const oilsFiles = `https://raw.githubusercontent.com/oils-for-unix/oils/${oilsCommit}`;
addText(download(`${oilsFiles}/LICENSE.txt`), 'Oils for Unix');
addText(download(`${oilsFiles}/Python-2.7.13/LICENSE`), 'Python');
addSection(
  `oils-for-unix ${oilsVersion}, embedded on macOS`,
  [
    `Oils for Unix ${oilsVersion} (Apache-2.0) https://github.com/oils-for-unix/oils/tree/${oilsCommit}`,
    'Python 2.7.13 (Python-2.0) https://www.python.org',
  ],
  [],
);

// The preloads.
const packages = cargoMetadata(['--locked']);
const preloadDeps = Object.values(artifactDeps)
  .flat()
  .filter((dep) => dep.crate === 'fspy');
for (const preload of new Set(preloadDeps.map((dep) => dep.package))) {
  const targets = preloadDeps.filter((dep) => dep.package === preload).map((dep) => dep.target);
  const crates = new Set(linkedCrates(targets, ['--package', preload]));
  const components = [rustLine];
  if (crates.has('fspy_detours_sys 0.0.0')) {
    components.unshift('Microsoft Detours (MIT) https://github.com/microsoft/Detours');
    addText(readFileSync('crates/fspy_detours_sys/detours/LICENSE', 'utf8'), 'Microsoft Detours');
  }
  addSection(
    preload,
    components,
    packages.filter(
      // This repository's license covers its own crates.
      ({ name, version, source }) => source !== null && crates.has(`${name} ${version}`),
    ),
  );
}

writeFileSync(
  noticeFile,
  `Third-party code in the prebuilt files that fspy embeds. Generated by
packages/tools/src/prebuilt/third-party-licenses.ts; do not edit.

${sections.join('\n')}
License texts. A crate without a license file has the standard text, with the
authors from its manifest.
${Array.from(
  texts.values(),
  ({ text, usedBy }) => `
${'-'.repeat(80)}
${[...usedBy].join(', ')}

${text}
`,
).join('')}`,
);
console.log(`wrote ${texts.size} license texts to ${noticeFile}`);
