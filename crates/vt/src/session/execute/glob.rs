//! Glob-based file discovery used by cache input fingerprinting and output
//! archiving.
//!
//! Both rely on the same walker — positive globs collect candidate files,
//! negative globs filter them out. The input path adds per-file content
//! hashing on top; the output path only needs the paths.

use std::{collections::BTreeMap, fs, io, ops::ControlFlow};

use vt_glob::{
    path::{PathGlob, PathGlobSet},
    walk::PathGlobWalk,
};
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;

use super::fingerprint_reader::{FingerprintReader, ReadError};

/// Walk positive globs (rooted at `root`), filtering with negative globs, and
/// call `for_each_file` with the path from `root`, the absolute path and the
/// type of each file or symlink, each once.
///
/// Walk errors for non-existent directories are skipped gracefully. Returning
/// `Err` from `for_each_file` aborts the walk with that error; returning
/// `Ok(ControlFlow::Break(()))` stops the walk cleanly.
fn walk_glob_files(
    root: &AbsolutePath,
    positive_globs: &std::collections::BTreeSet<Str>,
    negative_globs: &std::collections::BTreeSet<Str>,
    mut for_each_file: impl FnMut(
        RelativePathBuf,
        &AbsolutePath,
        std::fs::FileType,
    ) -> anyhow::Result<ControlFlow<()>>,
) -> anyhow::Result<()> {
    let walk = PathGlobWalk::new(
        root,
        positive_globs.iter().map(Str::as_str),
        negative_globs.iter().map(Str::as_str),
    )?;
    for entry in walk {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let path = entry.relative.as_str();
        let relative =
            RelativePathBuf::new(path).map_err(|err| anyhow::anyhow!("{path}: {err}"))?;
        if for_each_file(relative, &entry.path, entry.file_type)?.is_break() {
            return Ok(());
        }
    }
    Ok(())
}

/// Compute globbed inputs by walking positive glob patterns and filtering with negative patterns.
///
/// Globs are rooted at `root` (typically the workspace root, resolved at task
/// graph stage). Returns a sorted map of paths relative to `root` to their
/// content hashes. Only files are included (directories are skipped).
pub fn compute_globbed_inputs(
    reader: &FingerprintReader,
    root: &AbsolutePath,
    positive_globs: &std::collections::BTreeSet<Str>,
    negative_globs: &std::collections::BTreeSet<Str>,
) -> anyhow::Result<BTreeMap<RelativePathBuf, u64>> {
    let mut result = BTreeMap::new();
    walk_glob_files(root, positive_globs, negative_globs, |relative, absolute, file_type| {
        if !file_type.is_file() {
            return Ok(ControlFlow::Continue(()));
        }
        match reader.hash_file(&absolute.into()) {
            Ok(hash) => {
                result.insert(relative, hash);
            }
            Err(ReadError::Open(err)) if err.kind() == io::ErrorKind::NotFound => {
                // File was deleted between walk and hash, skip it
            }
            Err(err) => return Err(err.into()),
        }
        Ok(ControlFlow::Continue(()))
    })?;
    Ok(result)
}

/// Collect file and symlink paths matching positive globs, filtered by negative globs.
///
/// Like [`compute_globbed_inputs`] but only collects paths (no hashing).
/// Used for determining which output files to archive.
pub fn collect_glob_paths(
    root: &AbsolutePath,
    positive_globs: &std::collections::BTreeSet<Str>,
    negative_globs: &std::collections::BTreeSet<Str>,
) -> anyhow::Result<Vec<RelativePathBuf>> {
    let mut result = Vec::new();
    walk_glob_files(root, positive_globs, negative_globs, |relative, _, _| {
        result.push(relative);
        Ok(ControlFlow::Continue(()))
    })?;
    // The walk follows a link that a pattern spells out in full, such as
    // `dist/current`. The output is the link itself, not what it leads to.
    let negatives = PathGlobSet::new(negative_globs)?;
    let mut links = Vec::new();
    for pattern in positive_globs {
        for path in PathGlob::new(pattern)?.literal_paths() {
            if !negatives.is_match(path.as_str())
                && fs::symlink_metadata(root.join(&path)).is_ok_and(|meta| meta.is_symlink())
            {
                links.push(
                    RelativePathBuf::new(&path).map_err(|err| anyhow::anyhow!("{path}: {err}"))?,
                );
            }
        }
    }
    result.retain(|path| !links.iter().any(|link| path.strip_prefix(link).is_some()));
    result.append(&mut links);
    result.sort();
    result.dedup();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use vt_path::AbsolutePathBuf;

    use super::*;

    fn create_test_workspace() -> (TempDir, AbsolutePathBuf) {
        let temp_dir = TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(temp_dir.path().to_path_buf()).unwrap();

        // Create package directory structure
        let package_dir = workspace_root.join("packages/my-pkg");
        fs::create_dir_all(&package_dir).unwrap();

        // Create source files
        fs::create_dir_all(package_dir.join("src")).unwrap();
        fs::write(package_dir.join("src/index.ts"), "export const a = 1;").unwrap();
        fs::write(package_dir.join("src/utils.ts"), "export const b = 2;").unwrap();
        fs::write(package_dir.join("src/utils.test.ts"), "test('a', () => {});").unwrap();

        // Create nested directory
        fs::create_dir_all(package_dir.join("src/lib")).unwrap();
        fs::write(package_dir.join("src/lib/helper.ts"), "export const c = 3;").unwrap();
        fs::write(package_dir.join("src/lib/helper.test.ts"), "test('c', () => {});").unwrap();

        // Create other files
        fs::write(package_dir.join("package.json"), "{}").unwrap();
        fs::write(package_dir.join("README.md"), "# Readme").unwrap();

        (temp_dir, workspace_root)
    }

    #[test]
    fn test_single_positive_glob() {
        let (_temp, workspace) = create_test_workspace();
        // Globs are now workspace-root-relative
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/my-pkg/src/**/*.ts".into()).collect();
        let negative = std::collections::BTreeSet::new();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // Should match all .ts files in src/
        assert_eq!(result.len(), 5);
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap())
        );
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.ts").unwrap())
        );
        assert!(
            result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.test.ts").unwrap())
        );
        assert!(
            result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/lib/helper.ts").unwrap())
        );
        assert!(result.contains_key(
            &RelativePathBuf::new("packages/my-pkg/src/lib/helper.test.ts").unwrap()
        ));
    }

    #[test]
    fn test_positive_with_negative_exclusion() {
        let (_temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/my-pkg/src/**/*.ts".into()).collect();
        let negative: std::collections::BTreeSet<Str> =
            std::iter::once("**/*.test.ts".into()).collect();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // Should match only non-test .ts files
        assert_eq!(result.len(), 3);
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap())
        );
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.ts").unwrap())
        );
        assert!(
            result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/lib/helper.ts").unwrap())
        );
        // Test files should be excluded
        assert!(
            !result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.test.ts").unwrap())
        );
        assert!(!result.contains_key(
            &RelativePathBuf::new("packages/my-pkg/src/lib/helper.test.ts").unwrap()
        ));
    }

    #[test]
    fn test_multiple_positive_globs() {
        let (_temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> =
            ["packages/my-pkg/src/**/*.ts".into(), "packages/my-pkg/package.json".into()]
                .into_iter()
                .collect();
        let negative: std::collections::BTreeSet<Str> =
            std::iter::once("**/*.test.ts".into()).collect();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // Should include .ts files (excluding tests) plus package.json
        assert_eq!(result.len(), 4);
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap())
        );
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.ts").unwrap())
        );
        assert!(
            result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/lib/helper.ts").unwrap())
        );
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/package.json").unwrap())
        );
    }

    #[test]
    fn test_multiple_negative_globs() {
        let (_temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> =
            ["packages/my-pkg/src/**/*.ts".into(), "packages/my-pkg/*.md".into()]
                .into_iter()
                .collect();
        let negative: std::collections::BTreeSet<Str> =
            ["**/*.test.ts".into(), "**/*.md".into()].into_iter().collect();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // Should exclude both test files and markdown files
        assert_eq!(result.len(), 3);
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap())
        );
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/my-pkg/src/utils.ts").unwrap())
        );
        assert!(
            result
                .contains_key(&RelativePathBuf::new("packages/my-pkg/src/lib/helper.ts").unwrap())
        );
        assert!(!result.contains_key(&RelativePathBuf::new("packages/my-pkg/README.md").unwrap()));
    }

    #[test]
    fn test_negative_only_returns_empty() {
        let (_temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> = std::collections::BTreeSet::new();
        let negative: std::collections::BTreeSet<Str> =
            std::iter::once("**/*.test.ts".into()).collect();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // No positive globs means empty result (negative globs alone don't select anything)
        assert!(result.is_empty());
    }

    #[test]
    fn test_file_hashes_change_with_content() {
        let (temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/my-pkg/src/index.ts".into()).collect();
        let negative = std::collections::BTreeSet::new();

        // Get initial hash
        let result1 =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();
        let hash1 =
            result1.get(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap()).unwrap();

        // Modify file content
        let file_path = temp.path().join("packages/my-pkg/src/index.ts");
        fs::write(&file_path, "export const a = 999;").unwrap();

        // Get new hash
        let result2 =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();
        let hash2 =
            result2.get(&RelativePathBuf::new("packages/my-pkg/src/index.ts").unwrap()).unwrap();

        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_skips_directories() {
        let (_temp, workspace) = create_test_workspace();
        // This glob could match the `src/lib` directory if not filtered
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/my-pkg/src/*".into()).collect();
        let negative = std::collections::BTreeSet::new();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();

        // Should only have files, not directories
        for path in result.keys() {
            assert!(!path.as_str().ends_with("/lib"));
            assert!(!path.as_str().ends_with("\\lib"));
        }
    }

    #[test]
    fn test_no_matching_files_returns_empty() {
        let (_temp, workspace) = create_test_workspace();
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/my-pkg/nonexistent/**/*.xyz".into()).collect();
        let negative = std::collections::BTreeSet::new();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();
        assert!(result.is_empty());
    }

    /// Creates a workspace with sibling packages for testing cross-package globs
    fn create_workspace_with_sibling() -> (TempDir, AbsolutePathBuf) {
        let temp_dir = TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(temp_dir.path().to_path_buf()).unwrap();

        // Create sub-pkg
        let sub_pkg = workspace_root.join("packages/sub-pkg");
        fs::create_dir_all(sub_pkg.join("src")).unwrap();
        fs::write(sub_pkg.join("src/main.ts"), "export const sub = 1;").unwrap();

        // Create sibling shared package
        let shared = workspace_root.join("packages/shared");
        fs::create_dir_all(shared.join("src")).unwrap();
        fs::create_dir_all(shared.join("dist")).unwrap();
        fs::write(shared.join("src/utils.ts"), "export const shared = 1;").unwrap();
        fs::write(shared.join("dist/output.js"), "// output").unwrap();

        (temp_dir, workspace_root)
    }

    #[test]
    fn test_sibling_negative_glob_excludes_from_sibling() {
        let (_temp, workspace) = create_workspace_with_sibling();
        let positive: std::collections::BTreeSet<Str> =
            std::iter::once("packages/shared/**".into()).collect();
        let negative: std::collections::BTreeSet<Str> =
            std::iter::once("packages/shared/dist/**".into()).collect();

        let result =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();
        assert!(
            result.contains_key(&RelativePathBuf::new("packages/shared/src/utils.ts").unwrap()),
            "should include non-excluded sibling file"
        );
        assert!(
            !result.contains_key(&RelativePathBuf::new("packages/shared/dist/output.js").unwrap()),
            "should exclude dist via packages/shared/dist/**"
        );
    }

    fn symlink(target: &str, link: &AbsolutePath, directory: bool) {
        #[cfg(unix)]
        {
            let _ = directory;
            std::os::unix::fs::symlink(target, link.as_path()).unwrap();
        }
        #[cfg(windows)]
        if directory {
            std::os::windows::fs::symlink_dir(target, link.as_path()).unwrap();
        } else {
            std::os::windows::fs::symlink_file(target, link.as_path()).unwrap();
        }
    }

    #[test]
    fn output_paths_include_symlinks_without_traversing_them() {
        let temp_dir = TempDir::new().unwrap();
        let workspace = AbsolutePathBuf::new(temp_dir.path().to_path_buf()).unwrap();
        fs::create_dir_all(workspace.join("dist")).unwrap();
        fs::create_dir_all(workspace.join("outside")).unwrap();
        fs::write(workspace.join("outside/index.js"), "export default 42;").unwrap();
        fs::write(workspace.join("dist/regular.js"), "export default 7;").unwrap();
        for (name, target, directory) in [
            ("file.js", "../outside/index.js", false),
            ("dependency", "../outside", true),
            ("dangling", "missing", false),
            ("excluded", "../outside", true),
        ] {
            symlink(target, &workspace.join("dist").join(name), directory);
        }
        let positive: std::collections::BTreeSet<Str> = std::iter::once("dist/**".into()).collect();
        let negative: std::collections::BTreeSet<Str> =
            std::iter::once("dist/excluded".into()).collect();

        let outputs = collect_glob_paths(&workspace, &positive, &negative).unwrap();
        assert_eq!(
            outputs.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
            ["dist/dangling", "dist/dependency", "dist/file.js", "dist/regular.js"]
        );
        // Inputs are unchanged: a link is not a globbed input.
        let inputs =
            compute_globbed_inputs(&FingerprintReader::default(), &workspace, &positive, &negative)
                .unwrap();
        assert_eq!(
            inputs.keys().map(|path| path.as_str()).collect::<Vec<_>>(),
            ["dist/regular.js"]
        );
    }

    #[test]
    fn output_paths_include_links_a_pattern_spells_out() {
        let temp_dir = TempDir::new().unwrap();
        let workspace = AbsolutePathBuf::new(temp_dir.path().to_path_buf()).unwrap();
        fs::create_dir_all(workspace.join("dist/v1")).unwrap();
        fs::write(workspace.join("dist/v1/index.js"), "").unwrap();
        symlink("v1", &workspace.join("dist/folder"), true);
        symlink("missing", &workspace.join("dist/dangling"), false);
        symlink("v1/index.js", &workspace.join("dist/file"), false);
        let globs = |globs: &[&str]| globs.iter().copied().map(Str::from).collect();

        for positive in
            [&["dist/folder", "dist/dangling", "dist/file"][..], &["dist/{folder,dangling,file}"]]
        {
            let outputs =
                collect_glob_paths(&workspace, &globs(positive), &globs(&["dist/none"])).unwrap();
            assert_eq!(
                outputs.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
                ["dist/dangling", "dist/file", "dist/folder"]
            );
            let outputs =
                collect_glob_paths(&workspace, &globs(positive), &globs(&["dist/*"])).unwrap();
            assert!(outputs.is_empty(), "{outputs:?}");
        }

        // Nothing below the link is an output of its own: a restore can make
        // the link before the folder it leads to.
        let outputs =
            collect_glob_paths(&workspace, &globs(&["dist/**", "dist/folder"]), &globs(&[]))
                .unwrap();
        assert_eq!(
            outputs.iter().map(|path| path.as_str()).collect::<Vec<_>>(),
            ["dist/dangling", "dist/file", "dist/folder", "dist/v1/index.js"]
        );
    }

    #[test]
    fn trailing_globstar_names_a_folder_not_a_file() {
        let temp_dir = TempDir::new().unwrap();
        let workspace = AbsolutePathBuf::new(temp_dir.path().to_path_buf()).unwrap();
        fs::write(workspace.join("dist"), "not a folder").unwrap();
        let dist = std::collections::BTreeSet::from([Str::from("dist/**")]);
        let all = std::collections::BTreeSet::from([Str::from("*")]);
        let none = std::collections::BTreeSet::new();

        // `dist/**` names the folder `dist` and what is in it, not a file named `dist`.
        assert_eq!(
            collect_glob_paths(&workspace, &dist, &none).unwrap(),
            [] as [RelativePathBuf; 0]
        );
        assert_eq!(
            collect_glob_paths(&workspace, &all, &dist).unwrap(),
            [RelativePathBuf::new("dist").unwrap()]
        );
    }
}
