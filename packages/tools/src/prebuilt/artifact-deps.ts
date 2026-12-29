/**
 * The artifact dependencies that `prebuilt-*` tags replace with prebuilt
 * files, by the OS that builds them, and the names those files take as assets
 * of the tag's GitHub Release.
 */

import { extname } from 'node:path';

export interface ArtifactDep {
  /** The Cargo subcommand that builds it, with any flags it needs. */
  build: readonly string[];
  package: string;
  target: string;
  /** The file Cargo builds. */
  file: string;
  /** The package whose build script downloads it. */
  crate: string;
  /** What the build script picks it by. */
  key: string;
  /** The file's name as an asset of the tag's GitHub Release, unique in it. */
  asset: string;
  /** The glibc version cargo-zigbuild links against, appended to the target. */
  glibc?: string;
  /** Replaces the rustflags from Cargo configuration. */
  rustflags?: string;
}

/**
 * An fspy preload. fspy picks it by the arch and OS that fspy is built for,
 * `<arch>-<os>`: it doesn't depend on the target's C library.
 */
function preload(
  build: readonly string[],
  target: string,
  file: string,
  archOs: string,
): ArtifactDep {
  const cratePackage = `fspy_preload_${archOs.split('-')[1]}`;
  const asset = `fspy-preload-${archOs}${extname(file)}`;
  return { build, package: cratePackage, target, file, crate: 'fspy', key: archOs, asset };
}

/**
 * vt's Node addon. It links against the target's C library, so vt picks it
 * by the whole target that vt is built for. `platform` names the target in
 * the asset's name.
 */
function napiClient(
  build: readonly string[],
  target: string,
  file: string,
  platform: string,
  options: Pick<ArtifactDep, 'glibc' | 'rustflags'> = {},
): ArtifactDep {
  const asset = `vt-client-napi-${platform}.node`;
  return {
    build,
    package: 'vt_client_napi',
    target,
    file,
    crate: 'vt',
    key: target,
    asset,
    ...options,
  };
}

// The oldest glibc that this repository's CI builds for.
const glibc = '2.17';
// Node addons on musl link musl dynamically, as musl Node does. Replacing the
// rustflags also drops the musl linker wrapper in .cargo/config.toml, which
// links with the host `cc` on Linux, so cargo-zigbuild's zig links instead.
const musl = { rustflags: '-C target-feature=-crt-static' };

export const artifactDeps: Readonly<Record<string, readonly ArtifactDep[]>> = {
  linux: [
    preload(['build'], 'x86_64-unknown-none', 'fspy_preload_linux', 'x86_64-linux'),
    preload(['build'], 'aarch64-unknown-none-softfloat', 'fspy_preload_linux', 'aarch64-linux'),
    napiClient(
      ['zigbuild'],
      'x86_64-unknown-linux-gnu',
      'libvt_client_napi.so',
      'x86_64-linux-gnu',
      { glibc },
    ),
    napiClient(
      ['zigbuild'],
      'aarch64-unknown-linux-gnu',
      'libvt_client_napi.so',
      'aarch64-linux-gnu',
      { glibc },
    ),
    napiClient(
      ['zigbuild'],
      'x86_64-unknown-linux-musl',
      'libvt_client_napi.so',
      'x86_64-linux-musl',
      musl,
    ),
    napiClient(
      ['zigbuild'],
      'aarch64-unknown-linux-musl',
      'libvt_client_napi.so',
      'aarch64-linux-musl',
      musl,
    ),
  ],
  macos: [
    // The default feature is for commands that select the crate itself: see its
    // Cargo.toml.
    preload(
      ['build', '--no-default-features'],
      'aarch64-apple-darwin',
      'libfspy_preload_macos.dylib',
      'aarch64-macos',
    ),
    preload(
      ['build', '--no-default-features'],
      'x86_64-apple-darwin',
      'libfspy_preload_macos.dylib',
      'x86_64-macos',
    ),
    napiClient(['build'], 'aarch64-apple-darwin', 'libvt_client_napi.dylib', 'aarch64-macos'),
    napiClient(['build'], 'x86_64-apple-darwin', 'libvt_client_napi.dylib', 'x86_64-macos'),
  ],
  // Cross-compiled with cargo-xwin. The preload's default feature is off for
  // the same reason as on macOS.
  windows: [
    preload(
      ['xwin', 'build', '--no-default-features'],
      'x86_64-pc-windows-msvc',
      'fspy_preload_windows.dll',
      'x86_64-windows',
    ),
    preload(
      ['xwin', 'build', '--no-default-features'],
      'aarch64-pc-windows-msvc',
      'fspy_preload_windows.dll',
      'aarch64-windows',
    ),
    napiClient(['xwin', 'build'], 'x86_64-pc-windows-msvc', 'vt_client_napi.dll', 'x86_64-windows'),
    napiClient(
      ['xwin', 'build'],
      'aarch64-pc-windows-msvc',
      'vt_client_napi.dll',
      'aarch64-windows',
    ),
  ],
};
