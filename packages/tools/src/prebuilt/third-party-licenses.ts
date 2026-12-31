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
 * the preloads' dependencies, the toolchain or `MACOS_BINARY_DOWNLOADS`.
 */
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, dirname, join } from 'node:path';
import { artifactDeps } from './artifact-deps.ts';
import { fail, output, run } from './exec.ts';

/** The part of a `cargo metadata` package this reads. */
interface Package {
  name: string;
  version: string;
  license: string | null;
  repository: string | null;
  source: string | null;
  manifest_path: string;
}

const noticeFile = 'crates/fspy/THIRD-PARTY-LICENSES';

const github = 'https://raw.githubusercontent.com';

// The downloads whose sources, including the crates, were searched for copied
// code. After an update, search the new sources, and update the notices in this
// script.
const reviewedCoreutils = '0.4.0';
const reviewedOils = '0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7';

// The toolchain that built coreutils' release binaries.
const coreutilsToolchain = '1.85.0';

// The license and copyright lines of crates that have no license text, in the
// crate or in its repository.
const reviewedNotices: Readonly<Record<string, readonly [license: string, copyright: string]>> = {
  // From the header of src/lib.rs.
  'file_diff 1.0.0': ['BSD-3-Clause', 'Copyright (c) 2014, Ethan Pailes\nAll Rights Reserved'],
  // From COPYING.
  'siphasher 1.0.1': [
    'MIT',
    'Copyright 2012-2016 The Rust Project Developers.\nCopyright 2016-2024 Frank Denis.',
  ],
};

// Notices that the license files of a crate don't have: those in its source
// files, and the licenses of code that it copied.
const extraNotices: Readonly<Record<string, readonly string[]>> = {
  bigdecimal: ['src/lib.rs'],
  chrono: ['src/format/parse.rs', `${github}/x-hgg-x/tz-rs/v0.6.0/LICENSE-MIT`],
  clap_builder: [
    `${github}/contain-rs/vec-map/be5e1fa3c26e351761b33010ddbdaf5f05dbcc33/LICENSE-MIT`,
  ],
  'crc-fast': [`${github}/corsix/fast-crc32/1511b2444374ab7f29415630fc65945cd627c74f/LICENSE.md`],
  ctrlc: ['src/lib.rs'],
  gimli: ['src/constants.rs'],
  libm: ['src/math/exp2.rs', 'src/math/pow.rs'],
};

const temporaryDir = mkdtempSync(join(tmpdir(), 'third-party-licenses-'));
process.on('exit', () => rmSync(temporaryDir, { recursive: true, force: true }));

function download(url: string): string {
  return output('curl', ['-fsSL', '--retry', '3', url]);
}

/** Unpacks the `.tar.gz` file at `url` and returns the folder it is in. */
function downloadArchive(url: string): string {
  const dir = join(temporaryDir, basename(url));
  if (existsSync(dir)) {
    return dir;
  }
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

/** The published crates that Cargo links for any of `targets`. */
function linkedCrates(
  manifest: string,
  targets: readonly string[],
  args: readonly string[],
): Package[] {
  const linked = new Set(
    targets.flatMap((target) =>
      output('cargo', [
        'tree',
        '--locked',
        '--manifest-path',
        manifest,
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
        // `<name> v<version> (<source>)`
        .map((line) => line.split(' ', 2).join(' ')),
    ),
  );
  return cargoMetadata(['--locked', '--all-features', '--manifest-path', manifest]).filter(
    ({ name, version, source }) => source !== null && linked.has(`${name} v${version}`),
  );
}

/** Downloads the `rust-src` component of `toolchain` and returns its folder. */
function rustSource(toolchain: string): string {
  const nightly = /^nightly-(.+)$/.exec(toolchain)?.[1];
  const name = `rust-src-${nightly === undefined ? toolchain : 'nightly'}`;
  const path = nightly === undefined ? name : `${nightly}/${name}`;
  return join(downloadArchive(`https://static.rust-lang.org/dist/${path}.tar.gz`), name);
}

function rustCommit(source: string): string {
  return readFileSync(join(source, 'git-commit-hash'), 'utf8').trim();
}

/** The folder of the standard library's crates in the `rust-src` component. */
function rustLibrary(source: string): string {
  return join(source, 'rust-src/lib/rustlib/src/rust/library');
}

function isLicenseFile(name: string): boolean {
  return (
    /^(licen[sc]e|copying|copyright|notice|unlicense)/i.test(name) && !/\.(c|h|rs)$/.test(name)
  );
}

/** Finds the license files in `dir`, such as those of C sources in a crate. */
function licenseFiles(dir: string): string[] {
  return readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
    .filter(
      (entry) =>
        isLicenseFile(entry.name) || basename(entry.parentPath).toLowerCase() === 'licenses',
    )
    .map((entry) => join(entry.parentPath, entry.name))
    .sort();
}

/** The license files of a crate at the revision it was published from. */
function upstreamLicenseFiles({ repository, manifest_path: manifest }: Package): string[] {
  const vcsInfo = join(dirname(manifest), '.cargo_vcs_info.json');
  if (repository === null || !existsSync(vcsInfo)) {
    return [];
  }
  const { git, path_in_vcs: path } = JSON.parse(readFileSync(vcsInfo, 'utf8')) as {
    git: { sha1: string };
    path_in_vcs?: string;
  };
  const archive = downloadArchive(`${repository}/archive/${git.sha1}.tar.gz`);
  const root = readdirSync(archive).find((name) => name.endsWith(git.sha1)) ?? '';
  // The crates of a workspace can share the license files in its root.
  for (let dir = join(root, path ?? ''); dir !== '.'; dir = dirname(dir)) {
    const names = readdirSync(join(archive, dir)).filter(isLicenseFile).sort();
    if (names.length > 0) {
      return names.map((name) => join(archive, dir, name));
    }
  }
  return [];
}

function isLicenseText(text: string): boolean {
  return /Permission is hereby granted|TERMS AND CONDITIONS|Redistribution and use|CC0 1\.0 Universal|unencumbered|'as-is'/.test(
    text,
  );
}

/** Reads the license files whose terms the notices use. */
function readLicenses(paths: readonly string[], license: string): string[] {
  const contents = paths.map((path) => readFileSync(path, 'utf8'));
  // Where MIT is one of the choices, the Apache license isn't needed.
  const usesMit =
    /\bMIT\b/.test(license) &&
    !license.includes(' AND ') &&
    contents.some((text) => text.includes('Permission is hereby granted, free of charge'));
  return contents.filter(
    (text) =>
      !/^\s*GNU GENERAL PUBLIC LICENSE/i.test(text) &&
      !(usesMit && /^\s*Apache License/i.test(text)),
  );
}

function standardText(license: string, copyright: string): string {
  const template = download(`${github}/spdx/license-list-data/v3.27.0/text/${license}.txt`);
  return template.replace(/^Copyright \(c\) <year> .*$/m, () => copyright);
}

function crateLicenses(crate: Package, license: string): string[] {
  const files = licenseFiles(dirname(crate.manifest_path));
  const contents = readLicenses(files, license);
  if (contents.some(isLicenseText)) {
    return contents;
  }
  const upstream = readLicenses(upstreamLicenseFiles(crate), license);
  if (upstream.some(isLicenseText)) {
    return upstream;
  }
  const label = `${crate.name} ${crate.version}`;
  const notice = reviewedNotices[label];
  if (notice === undefined) {
    fail(`${label} has no license text; review its copyright and add it to reviewedNotices`);
  }
  return [standardText(...notice)];
}

/** The comment that has the copyright notice of a source file. */
function sourceNotice(source: string): string {
  const marker = /^ *(?:\/\/|\/\*|\*\/|\*|#(?=\s|$)|\.\\")-? ?/;
  const lines = source.split('\n');
  const isComment = (line: string | undefined) => line !== undefined && marker.test(line);
  const notice = lines.findIndex((line) => isComment(line) && /copyright/i.test(line));
  if (notice === -1) {
    fail(`no copyright notice in the source file that starts with: ${lines[0]}`);
  }
  let start = notice;
  while (isComment(lines[start - 1])) {
    start -= 1;
  }
  let end = notice + 1;
  while (isComment(lines[end])) {
    end += 1;
  }
  return lines
    .slice(start, end)
    .map((line) => line.replace(marker, '').replace(/ *\*\/$/, ''))
    .join('\n');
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
    const { name, version, license } = crate;
    if (license === null) {
      fail(`${label} has no license field`);
    }
    for (const text of crateLicenses(crate, license)) {
      addText(text, label);
    }
    for (const notice of extraNotices[name] ?? []) {
      addText(
        notice.startsWith('https:')
          ? download(notice)
          : sourceNotice(readFileSync(join(dirname(crate.manifest_path), notice), 'utf8')),
        label,
      );
    }
    return `${label} (${license}) https://crates.io/crates/${name}/${version}`;
  });
  const lines = [...components, ...crateLines];
  sections.push(`${title}:\n\n${lines.map((line) => `- ${line}\n`).join('')}`);
}

/** Adds the license texts of the standard library, and returns its line. */
function addRust(toolchain: string, source: string): string {
  // Without a nightly's date, so that only a change to its crates shows up.
  const label = `Rust standard library ${toolchain.replace(/-.*/, '')}`;
  const files = [
    join(source, 'LICENSE-MIT'),
    // `vendor` has the published crates, of which this links only some.
    ...licenseFiles(rustLibrary(source)).filter((path) => !/[/\\]vendor[/\\]/.test(path)),
  ];
  for (const text of readLicenses(files, 'MIT OR Apache-2.0')) {
    addText(text, label);
  }
  // `core` has tables of Unicode data. `core` and `std` have copies of code from
  // `memchr` and `crossbeam-channel`.
  addText(
    download(`${github}/rust-lang/rust/${rustCommit(source)}/LICENSES/Unicode-3.0.txt`),
    label,
  );
  for (const path of ['core/src/slice/memchr.rs', 'std/src/sync/mpmc/mod.rs']) {
    addText(sourceNotice(readFileSync(join(rustLibrary(source), path), 'utf8')), label);
  }
  // Rust 1.85.0 still gets this from crates.io, so it is in the list of crates.
  const builtins = join(rustLibrary(source), 'compiler-builtins/compiler-builtins/Cargo.toml');
  const licenses = ['(MIT OR Apache-2.0)', 'Unicode-3.0'];
  if (existsSync(builtins)) {
    const license = /^license = "(.+)"$/m.exec(readFileSync(builtins, 'utf8'))?.[1];
    if (license === undefined) {
      fail(`${builtins} has no license`);
    }
    licenses.push(...license.split(' AND '));
  }
  return `${label} (${[...new Set(licenses)].join(' AND ')}) https://github.com/rust-lang/rust`;
}

// Distributed toolchains have this feature.
const stdFeatures = ['--features', 'backtrace'];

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
if (coreutilsVersion !== reviewedCoreutils || oilsRelease !== reviewedOils) {
  fail('search the new coreutils or Oils sources for copied code; see reviewedCoreutils');
}

const coreutilsDir = join(
  downloadArchive(
    `https://github.com/uutils/coreutils/archive/refs/tags/${coreutilsVersion}.tar.gz`,
  ),
  `coreutils-${coreutilsVersion}`,
);
const coreutilsRust = rustSource(coreutilsToolchain);
for (const url of coreutilsUrls) {
  const path = join(downloadArchive(url), basename(url, '.tar.gz'), 'coreutils');
  if (!readFileSync(path).includes(`/rustc/${rustCommit(coreutilsRust)}/`)) {
    fail(`Rust ${coreutilsToolchain} did not build ${url}; update coreutilsToolchain`);
  }
}
// Code that coreutils copied into its own source. Its notices can differ from
// those of the published crates.
const randAdapter = 'src/uu/shuf/src/rand_read_adapter.rs';
const randNotice = sourceNotice(readFileSync(join(coreutilsDir, randAdapter), 'utf8'));
const copiedByCoreutils = [
  {
    name: 'GNU dircolors',
    license: 'FSF permissive notice',
    path: 'src/uucore/src/lib/features/colors.rs',
    text: sourceNotice(download(`${github}/coreutils/coreutils/v9.1/src/dircolors.hin`)),
  },
  {
    name: 'shell-words',
    license: 'MIT',
    path: 'src/uu/env/src/split_iterator.rs',
    text: download(`${github}/tmiasko/shell-words/v1.1.0/LICENSE-MIT`),
  },
  {
    // The help text is from the manual page. Its notice includes the one of
    // `id.c`. The university withdrew the advertising clause of older copies.
    name: 'BSD id',
    license: 'BSD-3-Clause',
    path: 'src/uu/id/src/id.rs',
    text: sourceNotice(download(`${github}/freebsd/freebsd-src/release/14.0.0/usr.bin/id/id.1`)),
  },
  {
    name: 'immeta',
    license: 'MIT',
    path: 'src/uu/od/src/byteorder_io.rs',
    text: download(`${github}/netvl/immeta/4460ee4fd3de34b670961b5b3bb11bd5e5c310f1/LICENSE`),
  },
  {
    name: 'rand',
    license: 'MIT',
    path: randAdapter,
    text: standardText('MIT', (randNotice.match(/^Copyright .+$/gm) ?? []).join('\n')),
  },
  {
    name: 'utf-8',
    license: 'MIT',
    path: 'src/uu/wc/src/utf8/mod.rs',
    text: readFileSync(join(coreutilsDir, 'src/uu/wc/src/utf8/LICENSE'), 'utf8'),
  },
  {
    name: 'Cargo',
    license: 'MIT',
    path: 'src/uucore/src/lib/features/fs.rs',
    text: download(
      `${github}/rust-lang/cargo/2e4cfc2b7d43328b207879228a2ca7d427d188bb/LICENSE-MIT`,
    ),
  },
];
const macosTargets = ['aarch64-apple-darwin', 'x86_64-apple-darwin'];
addText(readFileSync(join(coreutilsDir, 'LICENSE'), 'utf8'), 'uutils coreutils');
addSection(
  `coreutils ${coreutilsVersion}, embedded on macOS`,
  [
    `uutils coreutils ${coreutilsVersion} (MIT) https://github.com/uutils/coreutils/tree/${coreutilsVersion}`,
    addRust(coreutilsToolchain, coreutilsRust),
    ...copiedByCoreutils.map(({ name, license, path, text }) => {
      const label = `Code from ${name} in coreutils`;
      addText(text, label);
      return `${label} (${license}) https://github.com/uutils/coreutils/blob/${coreutilsVersion}/${path}`;
    }),
  ],
  [
    // The features of the release build: see its .github/workflows/CICD.yml.
    ...linkedCrates(join(coreutilsDir, 'Cargo.toml'), macosTargets, [
      '--features',
      'feat_os_macos',
    ]),
    ...linkedCrates(join(rustLibrary(coreutilsRust), 'std/Cargo.toml'), macosTargets, stdFeatures),
  ],
);

// Oils' own license also names yajl, which only its Python build uses.
const [oilsVersion, oilsCommit] = oilsRelease.split('-git-');
const oilsFiles = `${github}/oils-for-unix/oils/${oilsCommit}`;
addText(download(`${oilsFiles}/LICENSE.txt`), 'Oils for Unix');
addText(download(`${oilsFiles}/Python-2.7.13/LICENSE`), 'Python 2.7.13');
addText(sourceNotice(download(`${oilsFiles}/pgen2/parse.py`)), 'Python 2.7.13');
// Oils doesn't say which 3.7 release. This was the latest one when it copied
// the grammar.
addText(download(`${github}/python/cpython/v3.7.3/LICENSE`), 'Python 3.7');
addSection(
  `oils-for-unix ${oilsVersion}, embedded on macOS`,
  [
    `Oils for Unix ${oilsVersion} (Apache-2.0) https://github.com/oils-for-unix/oils/tree/${oilsCommit}`,
    // Python's license requires a summary of the changes.
    `Python 2.7.13 (Python-2.0.1) https://www.python.org
  Changes: this build has only parts of Python, translated to or rewritten in
  C++. Path joining takes two arguments. The pgen2 parser takes the token label
  from its caller, and has no callback that converts the tree. String splitting
  supports only a one-character separator, and strip() removes only space, tab,
  CR and LF.`,
    `Python 3.7 (Python-2.0.1) https://www.python.org
  Changes: the expression grammar and the syntax tree definition are adapted to
  the YSH language, and compiled to C++.`,
  ],
  [],
);

// The preloads.
const toolchain = /^channel = "(.+)"$/m.exec(readFileSync('rust-toolchain.toml', 'utf8'))?.[1];
if (toolchain === undefined) {
  fail('rust-toolchain.toml has no channel');
}
const rust = rustSource(toolchain);
const rustLine = addRust(toolchain, rust);
const preloadDeps = Object.values(artifactDeps)
  .flat()
  .filter((dep) => dep.crate === 'fspy');
for (const preload of new Set(preloadDeps.map((dep) => dep.package))) {
  const targets = preloadDeps.filter((dep) => dep.package === preload).map((dep) => dep.target);
  const components = [rustLine];
  if (preload === 'fspy_preload_windows') {
    components.unshift('Microsoft Detours (MIT) https://github.com/microsoft/Detours');
    addText(readFileSync('crates/fspy_detours_sys/detours/LICENSE', 'utf8'), 'Microsoft Detours');
  }
  addSection(preload, components, [
    ...linkedCrates('Cargo.toml', targets, ['--package', preload]),
    // The Linux preload uses `alloc` without `std`.
    ...(preload === 'fspy_preload_linux'
      ? linkedCrates(join(rustLibrary(rust), 'alloc/Cargo.toml'), targets, [])
      : linkedCrates(join(rustLibrary(rust), 'std/Cargo.toml'), targets, stdFeatures)),
  ]);
}

const linkedNames = new Set(sections.join('').match(/^- \S+(?= \d)/gm));
for (const name of Object.keys(extraNotices)) {
  if (!linkedNames.has(`- ${name}`)) {
    fail(`${name} is no longer linked; remove it from extraNotices`);
  }
}

writeFileSync(
  noticeFile,
  `Third-party code in the prebuilt files that fspy embeds. Generated by
packages/tools/src/prebuilt/third-party-licenses.ts; do not edit.

${sections.join('\n')}
License texts:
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
