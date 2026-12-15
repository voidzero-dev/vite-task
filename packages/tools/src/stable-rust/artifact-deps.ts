/**
 * The artifact dependencies that `stable-rust-*` tags replace with prebuilt
 * files, by the OS that builds them, and the names those files take as assets
 * of the tag's GitHub Release.
 */

export interface ArtifactDep {
  /** The Cargo subcommand that builds it. */
  build: readonly string[];
  package: string;
  target: string;
  /** The file Cargo builds. */
  file: string;
  /** The package whose build script downloads it. */
  crate: string;
  /** What the build script picks it by. */
  key: string;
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
  return { build, package: cratePackage, target, file, crate: 'fspy', key: archOs };
}

export const artifactDeps: Readonly<Record<string, readonly ArtifactDep[]>> = {
  linux: [
    preload(['build'], 'x86_64-unknown-none', 'fspy_preload_linux', 'x86_64-linux'),
    preload(['build'], 'aarch64-unknown-none-softfloat', 'fspy_preload_linux', 'aarch64-linux'),
  ],
  macos: [
    preload(['build'], 'aarch64-apple-darwin', 'libfspy_preload_macos.dylib', 'aarch64-macos'),
    preload(['build'], 'x86_64-apple-darwin', 'libfspy_preload_macos.dylib', 'x86_64-macos'),
  ],
  // Cross-compiled with cargo-xwin.
  windows: [
    preload(
      ['xwin', 'build'],
      'x86_64-pc-windows-msvc',
      'fspy_preload_windows.dll',
      'x86_64-windows',
    ),
    preload(
      ['xwin', 'build'],
      'aarch64-pc-windows-msvc',
      'fspy_preload_windows.dll',
      'aarch64-windows',
    ),
  ],
};

/** The file's name as an asset of the tag's GitHub Release, unique in it. */
export function assetName(dep: ArtifactDep): string {
  return `${dep.crate}-${dep.key}-${dep.file}`;
}
