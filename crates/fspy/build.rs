use std::{
    env,
    fmt::Write as _,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

fn download(url: &str) -> anyhow::Result<Vec<u8>> {
    let curl = Command::new("curl")
        .args([
            "-f", // fail on HTTP errors
            "-L", // follow redirects
            url,
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let output = curl.wait_with_output()?;
    if !output.status.success() {
        bail!("curl exited with status {} trying to download {}", output.status, url);
    }
    Ok(output.stdout)
}

fn unpack_tar_gz(tarball: impl Read, path: &str) -> anyhow::Result<Vec<u8>> {
    use flate2::read::GzDecoder;
    use tar::Archive;

    let tar = GzDecoder::new(tarball);
    let mut archive = Archive::new(tar);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path_bytes().as_ref() == path.as_bytes() {
            let mut data = Vec::<u8>::with_capacity(entry.size().try_into().unwrap());
            entry.read_to_end(&mut data)?;
            return Ok(data);
        }
    }
    bail!("Path {path} not found in tar gz")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        write!(&mut s, "{b:02x}").unwrap();
    }
    s
}

struct BinaryDownload {
    /// On-disk filename in `OUT_DIR`.
    name: &'static str,
    /// Env var published via `cargo:rustc-env`, through which
    /// `vt_materialized_artifact::artifact!` finds and embeds the binary.
    /// The SHA-256 is published as the binary's hash, under the same name
    /// with `_HASH` appended.
    env_var: &'static str,
    /// GitHub release asset URL.
    url: &'static str,
    /// Path of the binary within the tarball.
    path_in_targz: &'static str,
    /// SHA-256 of the extracted binary. Doubles as the cache key: an
    /// already-extracted binary in `OUT_DIR` whose content hashes to this
    /// value is reused without hitting the network.
    expected_sha256: &'static str,
}

const MACOS_BINARY_DOWNLOADS: &[(&str, &[BinaryDownload])] = &[
    (
        "aarch64",
        &[
            // https://github.com/wan9chi/oils-for-unix-build/releases/tag/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7
            BinaryDownload {
                name: "oils_for_unix",
                env_var: "FSPY_MACOS_ARTIFACT_OILS_FOR_UNIX",
                url: "https://github.com/wan9chi/oils-for-unix-build/releases/download/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7-darwin-arm64.tar.gz",
                path_in_targz: "oils-for-unix",
                expected_sha256: "ac12f48c03f18edd39f509b9a12e162ba38702a4c6461fd3f1650b2d67406467",
            },
            // https://github.com/uutils/coreutils/releases/tag/0.4.0
            BinaryDownload {
                name: "coreutils",
                env_var: "FSPY_MACOS_ARTIFACT_COREUTILS",
                url: "https://github.com/uutils/coreutils/releases/download/0.4.0/coreutils-0.4.0-aarch64-apple-darwin.tar.gz",
                path_in_targz: "coreutils-0.4.0-aarch64-apple-darwin/coreutils",
                expected_sha256: "8e8f38d9323135a19a73d617336fce85380f3c46fcb83d3ae3e031d1c0372f21",
            },
        ],
    ),
    (
        "x86_64",
        &[
            // https://github.com/wan9chi/oils-for-unix-build/releases/tag/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7
            BinaryDownload {
                name: "oils_for_unix",
                env_var: "FSPY_MACOS_ARTIFACT_OILS_FOR_UNIX",
                url: "https://github.com/wan9chi/oils-for-unix-build/releases/download/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7/oils-for-unix-0.38.0-git-d114978ca467143f171a835cbcbe8ab6ccc009a7-darwin-x86_64.tar.gz",
                path_in_targz: "oils-for-unix",
                expected_sha256: "0193ef17d601b0e3c190e20c8a6144a5f9c62f65794aae4a1d7db7d873dd8149",
            },
            // https://github.com/uutils/coreutils/releases/tag/0.4.0
            BinaryDownload {
                name: "coreutils",
                env_var: "FSPY_MACOS_ARTIFACT_COREUTILS",
                url: "https://github.com/uutils/coreutils/releases/download/0.4.0/coreutils-0.4.0-x86_64-apple-darwin.tar.gz",
                path_in_targz: "coreutils-0.4.0-x86_64-apple-darwin/coreutils",
                expected_sha256: "6be8bee6e8b91fc44a465203b9cc30538af00084b6657dc136d9e55837753eb1",
            },
        ],
    ),
];

fn fetch_macos_binaries(out_dir: &Path) -> anyhow::Result<()> {
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return Ok(());
    }

    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let downloads = MACOS_BINARY_DOWNLOADS
        .iter()
        .find(|(arch, _)| *arch == target_arch)
        .context(format!("Unsupported macOS arch: {target_arch}"))?
        .1;

    for BinaryDownload { name, env_var, url, path_in_targz, expected_sha256 } in downloads {
        let dest = out_dir.join(name);
        let dest_str = dest.to_str().expect("OUT_DIR path must be valid UTF-8");
        // Emit rerun-if-changed before fetching so cargo still sees it even
        // if the download or write below fails.
        println!("cargo:rerun-if-changed={dest_str}");
        // Cache hit: an already-extracted binary whose contents hash to
        // `expected_sha256` is known-good and reused without redownloading.
        let cached = matches!(
            fs::read(&dest),
            Ok(existing) if sha256_hex(&existing) == *expected_sha256,
        );
        if !cached {
            let tarball = download(url).context(format!("Failed to download {url}"))?;
            let data = unpack_tar_gz(Cursor::new(tarball), path_in_targz)
                .context(format!("Failed to extract {path_in_targz} from {url}"))?;
            let actual_sha256 = sha256_hex(&data);
            assert_eq!(
                &actual_sha256, expected_sha256,
                "sha256 of {path_in_targz} in {url} does not match — update expected value in MACOS_BINARY_DOWNLOADS",
            );
            fs::write(&dest, &data).with_context(|| format!("writing {}", dest.display()))?;
        }
        println!("cargo:rustc-env={env_var}={dest_str}");
        println!("cargo:rustc-env={env_var}_HASH={expected_sha256}");
    }
    Ok(())
}

/// Embeds the prebuilt preload of a commit made usable with stable Rust.
///
/// Stable Cargo can't parse artifact dependencies, so the commits that
/// `prebuilt-*` tags point at (made by `.github/workflows/prebuilt.yml`)
/// remove them. Their `prebuilt.txt` lists the preloads built from the same
/// source, as `<key> <sha256> <url>` lines, with each URL an asset of the tag's
/// GitHub Release. This downloads the target's preload into `OUT_DIR`, or reads
/// it from the folder that `VITE_TASK_PREBUILT_DIR` names, checks its SHA-256,
/// and publishes it under the env var Cargo would have set for the artifact
/// dependency, so `artifact!` embeds it unchanged. The SHA-256 is published
/// as its hash too, under that env var with `_HASH` appended, so `artifact!`
/// names the materialized preload without hashing it at runtime. Source checkouts have
/// no `prebuilt.txt` and build the preloads through the artifact dependencies.
fn publish_prebuilt_preload(out_dir: &Path) -> anyhow::Result<()> {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("prebuilt.txt");
    if !manifest.is_file() {
        return Ok(());
    }
    // Two `prebuilt-*` commits can share a Cargo.toml.
    println!("cargo:rerun-if-changed=prebuilt.txt");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let (env_var, file_name) = match target_os.as_str() {
        "linux" => ("CARGO_BIN_FILE_FSPY_PRELOAD_LINUX", "fspy_preload_linux"),
        "macos" => ("CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS", "libfspy_preload_macos.dylib"),
        "windows" => ("CARGO_CDYLIB_FILE_FSPY_PRELOAD_WINDOWS", "fspy_preload_windows.dll"),
        // fspy has no implementation for other platforms.
        _ => return Ok(()),
    };
    let key = format!("{target_arch}-{target_os}");
    let manifest =
        fs::read_to_string(&manifest).with_context(|| format!("reading {}", manifest.display()))?;
    let Some((expected_sha256, url)) =
        manifest.lines().find_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
            [line_key, sha256, url] if line_key == key => Some((sha256, url)),
            _ => None,
        })
    else {
        bail!("this fspy commit has no prebuilt preload for {key}");
    };

    let preload = out_dir.join(file_name);
    let preload_str = preload.to_str().expect("OUT_DIR path must be valid UTF-8");
    println!("cargo:rerun-if-changed={preload_str}");
    println!("cargo:rerun-if-env-changed=VITE_TASK_PREBUILT_DIR");
    let cached = matches!(
        fs::read(&preload),
        Ok(existing) if sha256_hex(&existing) == expected_sha256,
    );
    if !cached {
        // The folder has the files of the tag's GitHub Release, under their
        // asset names.
        let data = if let Some(dir) = env::var_os("VITE_TASK_PREBUILT_DIR") {
            // Build scripts run in the package's folder, not the caller's.
            let dir = PathBuf::from(dir);
            if !dir.is_absolute() {
                bail!("VITE_TASK_PREBUILT_DIR must be an absolute path, not '{}'", dir.display());
            }
            let asset_name = url.rsplit('/').next().unwrap();
            let path = dir.join(asset_name);
            fs::read(&path).with_context(|| format!("reading {}", path.display()))?
        } else {
            download(url).with_context(|| format!("Failed to download {url}"))?
        };
        let actual_sha256 = sha256_hex(&data);
        if actual_sha256 != expected_sha256 {
            bail!(
                "the prebuilt preload for {key} has SHA-256 {actual_sha256}, but prebuilt.txt lists {expected_sha256}"
            );
        }
        fs::write(&preload, &data).with_context(|| format!("writing {}", preload.display()))?;
    }
    println!("cargo:rustc-env={env_var}={preload_str}");
    println!("cargo:rustc-env={env_var}_HASH={expected_sha256}");
    Ok(())
}

fn main() -> anyhow::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    // Switching to or from a `prebuilt-*` commit, which removes the
    // artifact deps from Cargo.toml and adds `prebuilt.txt`, must rerun this
    // script: its output for the other commit embeds the wrong preload, or none.
    println!("cargo:rerun-if-changed=Cargo.toml");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    publish_prebuilt_preload(&out_dir)?;
    fetch_macos_binaries(&out_dir).context("Failed to fetch macOS binaries")?;
    Ok(())
}
