#![expect(clippy::disallowed_types, reason = "build scripts use std paths and strings")]

use std::{
    env,
    fmt::Write as _,
    fs,
    path::PathBuf,
    process::{Command, Stdio},
};

use sha2::{Digest, Sha256};

// Why `cfg(fspy)` instead of matching on `target_os` directly at each use site:
// "fspy is available" is a single semantic predicate, but the underlying reason
// (the `fspy` crate builds on windows/macos/linux) is a three-OS list that
// would otherwise have to be repeated — as `any(target_os = "windows", "macos",
// "linux")` — everywhere `fspy::*` is touched. Naming it `fspy` keeps the
// source self-documenting: code reads `#[cfg(fspy)]` instead of a disjunction
// over OSes. The OS allowlist lives in two spots that must stay in sync: this
// file (for the rustc cfg) and the target-scoped dep block in Cargo.toml
// (which Cargo resolves before build.rs runs, so it can't reuse this cfg).
fn main() {
    println!("cargo::rustc-check-cfg=cfg(fspy)");
    println!("cargo::rerun-if-changed=build.rs");

    // The JSON Schemas that `vp run --json` and `vp run --dry-run --json` output point to,
    // embedded with `artifact!`.
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo::rustc-env=VT_TASK_GRAPH_SCHEMA={manifest_dir}/schemas/task-graph.json");
    println!("cargo::rustc-env=VT_RUN_PLAN_SCHEMA={manifest_dir}/schemas/run-plan.json");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    if matches!(target_os.as_str(), "windows" | "macos" | "linux") {
        println!("cargo::rustc-cfg=fspy");
    }

    publish_prebuilt_napi_client(&target_os);
}

/// Embeds the prebuilt `vt_client_napi` of a commit made usable with stable Rust.
///
/// Stable Cargo can't parse artifact dependencies, so the commits that
/// `prebuilt-*` tags point at (made by `.github/workflows/prebuilt.yml`)
/// remove them. Their `prebuilt.txt` lists the addons built from the same
/// source, as `<target> <sha256> <url>` lines, with each URL an asset of the
/// tag's GitHub Release; the addon links against the target's C library, so
/// it's picked by the whole target, not just its arch and OS. This downloads
/// the target's addon into `OUT_DIR`, or reads it from the folder that
/// `VITE_TASK_PREBUILT_DIR` names, checks its SHA-256, and publishes it under
/// the env var Cargo would have set for the artifact dependency, so
/// `artifact!` embeds it unchanged. The SHA-256 is published as its hash too,
/// under that env var with `_HASH` appended, so `artifact!` names the
/// materialized addon without hashing it at runtime. Source checkouts have a
/// `prebuilt.txt` that lists nothing, and build the addon through the artifact
/// dependency.
fn publish_prebuilt_napi_client(target_os: &str) {
    // The file always exists, so watching it doesn't rerun this script on every
    // build, as watching a missing file would. Switching to or from a
    // `prebuilt-*` commit, or between two of them, changes it.
    println!("cargo::rerun-if-changed=prebuilt.txt");
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("prebuilt.txt");
    let manifest = fs::read_to_string(&manifest)
        .unwrap_or_else(|err| panic!("reading {}: {err}", manifest.display()));
    let entries = manifest_entries(&manifest);
    if entries.is_empty() {
        return;
    }
    let target = env::var("TARGET").unwrap();
    let file_name = match target_os {
        "macos" => "libvt_client_napi.dylib",
        "windows" => "vt_client_napi.dll",
        _ => "libvt_client_napi.so",
    };
    let &[_, expected_sha256, url] = entries
        .iter()
        .find(|entry| entry[0] == target)
        .unwrap_or_else(|| panic!("this vt commit has no prebuilt vt_client_napi for {target}"));

    let napi_client = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(file_name);
    let napi_client_str = napi_client.to_str().expect("OUT_DIR path must be valid UTF-8");
    println!("cargo::rerun-if-changed={napi_client_str}");
    println!("cargo::rerun-if-env-changed=VITE_TASK_PREBUILT_DIR");
    let cached = matches!(
        fs::read(&napi_client),
        Ok(existing) if sha256_hex(&existing) == expected_sha256,
    );
    if !cached {
        // The folder has the files of the tag's GitHub Release, under their
        // asset names.
        let data = env::var_os("VITE_TASK_PREBUILT_DIR").map_or_else(
            || download(url),
            |dir| {
                // Build scripts run in the package's folder, not the caller's.
                let dir = PathBuf::from(dir);
                assert!(
                    dir.is_absolute(),
                    "VITE_TASK_PREBUILT_DIR must be an absolute path, not '{}'",
                    dir.display()
                );
                let path = dir.join(url.rsplit('/').next().unwrap());
                fs::read(&path).unwrap_or_else(|err| panic!("reading {}: {err}", path.display()))
            },
        );
        let actual_sha256 = sha256_hex(&data);
        assert!(
            actual_sha256 == expected_sha256,
            "the prebuilt vt_client_napi for {target} has SHA-256 {actual_sha256}, but prebuilt.txt lists {expected_sha256}"
        );
        fs::write(&napi_client, &data).unwrap();
    }
    println!("cargo::rustc-env=CARGO_CDYLIB_FILE_VT_CLIENT_NAPI={napi_client_str}");
    println!("cargo::rustc-env=CARGO_CDYLIB_FILE_VT_CLIENT_NAPI_HASH={expected_sha256}");
}

/// The `<target> <sha256> <url>` lines of `prebuilt.txt`, without its comments.
fn manifest_entries(manifest: &str) -> Vec<[&str; 3]> {
    manifest
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields.try_into().unwrap_or_else(|_| panic!("malformed prebuilt.txt line: {line}"))
        })
        .collect()
}

fn download(url: &str) -> Vec<u8> {
    let output = Command::new("curl")
        .args([
            "-f", // fail on HTTP errors
            "-L", // follow redirects
            url,
        ])
        .stderr(Stdio::inherit())
        .output()
        .expect("running curl");
    assert!(output.status.success(), "curl exited with {} trying to download {url}", output.status);
    output.stdout
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}
