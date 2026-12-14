//! Output archive creation and extraction using tar + zstd compression.

use std::{
    fs::File,
    io::{self, Read},
};

use rustc_hash::FxHashSet;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;

/// Create a tar.zst archive from workspace-relative output paths and output
/// folder paths.
///
/// A regular file is stored with its contents. A symbolic link is stored as a
/// link with its target, never followed, so a link to a directory or a
/// dangling link round-trips as the task left it. A folder is stored without
/// its contents, so that extracting recreates it even when nothing is in it.
/// Paths that no longer exist are silently skipped (the task may delete
/// temporary files during execution).
///
/// Returns the files and symbolic links that the archive holds, in the order
/// of `output_files`: the result names them, so that a lookup knows what a
/// hit restores without reading the archive.
///
/// # Errors
///
/// Returns an error if creating the archive file or adding entries fails.
pub fn create_output_archive(
    workspace_root: &AbsolutePath,
    output_files: &[RelativePathBuf],
    output_folders: &[RelativePathBuf],
    archive_path: &AbsolutePath,
) -> anyhow::Result<Vec<RelativePathBuf>> {
    let file = File::create(archive_path.as_path())?;
    let encoder = zstd::Encoder::new(file, 0)?.auto_finish();
    let mut builder = tar::Builder::new(encoder);
    let mut stored = Vec::with_capacity(output_files.len());

    for rel_path in output_folders {
        let metadata = match std::fs::symlink_metadata(workspace_root.join(rel_path).as_path()) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if metadata.is_dir() {
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_cksum();
            builder.append_data(&mut header, rel_path.as_str(), io::empty())?;
        }
    }

    for rel_path in output_files {
        let abs_path = workspace_root.join(rel_path);
        // Skip files that no longer exist (task may delete temp files between
        // glob walk and archiving). Any other error is propagated.
        let metadata = match std::fs::symlink_metadata(abs_path.as_path()) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if metadata.is_file() {
            let mut file = File::open(abs_path.as_path())?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_cksum();
            builder.append_data(&mut header, rel_path.as_str(), &mut file)?;
            stored.push(rel_path.clone());
        } else if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(abs_path.as_path())?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, rel_path.as_str(), target)?;
            stored.push(rel_path.clone());
        }
    }

    builder.finish()?;
    Ok(stored)
}

/// The size of the file at `path`, such as an archive, or `None` if it can't
/// be read. Only for logging.
pub fn file_size(path: &AbsolutePath) -> Option<u64> {
    std::fs::metadata(path.as_path()).ok().map(|metadata| metadata.len())
}

/// Extract a tar.zst archive, restoring files, folders and symbolic links
/// relative to workspace root.
///
/// Parent directories are created automatically. Existing files are overwritten.
///
/// `files` are the files and symbolic links that the archive's result names
/// (see [`create_output_archive`]). The lookup took the result by them and
/// the restore planned by them, so the archive has to hold the same ones. An
/// entry that the result doesn't name fails the extraction before the entry
/// is written, and a named file that the archive lacks fails it once the
/// others are written.
///
/// # Errors
///
/// Returns an error if opening the archive or extracting entries fails, or
/// if the archive's files aren't the ones in `files`.
pub fn extract_output_archive(
    workspace_root: &AbsolutePath,
    archive_path: &AbsolutePath,
    files: &[RelativePathBuf],
) -> anyhow::Result<()> {
    extract_output_archive_from(workspace_root, File::open(archive_path.as_path())?, files)
}

/// [`extract_output_archive`], from an archive that is open already. An open
/// archive stays readable when its file is removed, so a lookup that opened
/// the archive of its hit restores it whatever happens to the file.
///
/// # Errors
///
/// Returns an error if extracting entries fails, or if the archive's files
/// aren't the ones in `files`.
pub fn extract_output_archive_from(
    workspace_root: &AbsolutePath,
    archive: impl Read,
    files: &[RelativePathBuf],
) -> anyhow::Result<()> {
    let mut archive = tar::Archive::new(zstd::Decoder::new(archive)?);
    // As `tar::Archive::unpack` does: the canonical root is a verbatim (`\\?\`)
    // path on Windows, which lifts its path length limit.
    let root = std::fs::canonicalize(workspace_root.as_path())
        .unwrap_or_else(|_| workspace_root.as_path().to_path_buf());
    let named: FxHashSet<&RelativePathBuf> = files.iter().collect();
    let mut unpacked = FxHashSet::default();
    // Folders wait until the files are in, as in `tar::Archive::unpack`: a
    // folder's permissions may forbid writing into it.
    let mut folders = Vec::new();
    #[cfg(windows)]
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_dir() {
            folders.push(entry);
            continue;
        }
        let path = entry.path()?.into_owned();
        let Some(name) =
            RelativePathBuf::new(path.as_path()).ok().and_then(|path| named.get(&path))
        else {
            return Err(anyhow::Error::msg(not_named(path.display())));
        };
        #[cfg(windows)]
        let is_link = entry.header().entry_type().is_symlink();
        if entry.unpack_in(&root)? {
            unpacked.insert(*name);
            #[cfg(windows)]
            if is_link {
                links.push(root.join(&path));
            }
        }
    }
    folders.sort_by(|a, b| b.path_bytes().cmp(&a.path_bytes()));
    for mut folder in folders {
        folder.unpack_in(&root)?;
    }
    if let Some(missing) = files.iter().find(|path| !unpacked.contains(path)) {
        return Err(anyhow::Error::msg(not_held(missing)));
    }
    // `tar` creates every link with `symlink_file` on Windows, and Windows
    // doesn't follow a file link to a directory, so a restored link whose
    // target is a directory becomes a directory link. Every entry is
    // unpacked by now, so the targets exist when they are checked.
    #[cfg(windows)]
    for link in links {
        let target = std::fs::read_link(&link)?;
        if link.parent().is_some_and(|parent| parent.join(&target).is_dir()) {
            std::fs::remove_file(&link)?;
            std::os::windows::fs::symlink_dir(&target, &link)?;
        }
    }
    Ok(())
}

/// What is wrong with an archive that holds a file at `path`, when its result
/// doesn't name the file.
fn not_named(path: impl std::fmt::Display) -> Str {
    vt_str::format!("the archive holds '{path}', which its result doesn't name")
}

/// What is wrong with an archive that lacks the file at `path`, which its
/// result names.
fn not_held(path: &RelativePathBuf) -> Str {
    vt_str::format!("the archive lacks '{path}', which its result names")
}

/// Read a tar.zst output archive from `reader` to the end without writing
/// any files, as [`read_output_archive`] does, and check that its files and
/// symbolic links are `files`: the ones that the archive's result names, by
/// which a lookup took the result before it had the archive.
///
/// # Errors
///
/// Returns an error if reading fails, the archive doesn't decode, or its
/// files aren't the ones in `files`.
pub fn check_output_archive(reader: impl Read, files: &[RelativePathBuf]) -> io::Result<()> {
    let named: FxHashSet<&RelativePathBuf> = files.iter().collect();
    let mut held = FxHashSet::default();
    let mut other = None;
    read_output_archive(reader, |path| {
        match RelativePathBuf::new(path).ok().and_then(|path| named.get(&path)) {
            Some(name) => {
                held.insert(*name);
            }
            None => {
                other.get_or_insert_with(|| not_named(path));
            }
        }
    })?;
    let mismatch = other.or_else(|| files.iter().find(|path| !held.contains(path)).map(not_held));
    mismatch.map_or(Ok(()), |mismatch| {
        Err(io::Error::new(io::ErrorKind::InvalidData, mismatch.as_str()))
    })
}

/// Read a tar.zst output archive from `reader` to the end without writing any
/// files, which checks that it decodes, calling `on_file` with the path of
/// each file and symbolic link in it. Folders, which are stored so that
/// extracting recreates them, aren't passed.
///
/// # Errors
///
/// Returns an error if reading fails or the archive doesn't decode.
pub fn read_output_archive(reader: impl Read, mut on_file: impl FnMut(&str)) -> io::Result<()> {
    let mut archive = tar::Archive::new(zstd::Decoder::new(reader)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if !entry.header().entry_type().is_dir() {
            on_file(&entry.path()?.to_string_lossy());
        }
        io::copy(&mut entry, &mut io::sink())?;
    }
    // Decode the rest of the stream too, so a truncated zstd frame after the
    // end of the tar data is caught.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    Ok(())
}

/// The files and symbolic links in the output archive at `archive_path`,
/// sorted by path: see [`read_output_archive`]. A result names them (see
/// [`create_output_archive`]), so only tests read an archive for them.
///
/// # Errors
///
/// Returns an error if reading the archive fails or it doesn't decode.
#[cfg(test)]
pub fn list_output_files(archive_path: &AbsolutePath) -> io::Result<Vec<Str>> {
    let mut paths = Vec::new();
    read_output_archive(File::open(archive_path.as_path())?, |path| paths.push(Str::from(path)))?;
    paths.sort_unstable();
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vt_path::AbsolutePathBuf;

    use super::*;

    #[test]
    fn listing_names_files_but_not_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join("dist/empty").as_path()).unwrap();
        fs::write(root.join("dist/b.js").as_path(), "b").unwrap();
        fs::write(root.join("dist/a.js").as_path(), "a").unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        let archive = root.join("out.tar.zst");
        // The task removed `dist/gone.js` before the archive was made, and
        // `dist/empty` is a folder: the archive holds neither as a file.
        let stored = create_output_archive(
            &root,
            &[rel("dist/b.js"), rel("dist/gone.js"), rel("dist/a.js"), rel("dist/empty")],
            &[rel("dist"), rel("dist/empty")],
            &archive,
        )
        .unwrap();
        assert_eq!(stored, [rel("dist/b.js"), rel("dist/a.js")]);

        let files = list_output_files(&archive).unwrap();
        assert_eq!(files, [Str::from("dist/a.js"), Str::from("dist/b.js")]);
    }

    #[test]
    fn check_accepts_only_complete_archives() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let output = RelativePathBuf::new("output.txt").unwrap();
        std::fs::write(dir.join(&output).as_path(), "built\n".repeat(1000)).unwrap();
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &[output], &[], &archive_path).unwrap();
        let archive = std::fs::read(archive_path.as_path()).unwrap();
        read_output_archive(archive.as_slice(), |_| {}).unwrap();

        for corrupt in [&archive[..archive.len() - 1], b"corrupt"] {
            assert!(read_output_archive(corrupt, |_| {}).is_err());
        }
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

    /// An archive that was opened before its file was removed still
    /// extracts: another worktree's run may trim the store between a lookup
    /// and its restore.
    #[test]
    fn extracting_reads_an_open_archive_whose_file_was_removed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(dir.join("dist")).unwrap();
        fs::write(dir.join("dist/a.js"), "a").unwrap();
        let files = [RelativePathBuf::new("dist/a.js").unwrap()];
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &files, &[], &archive_path).unwrap();
        fs::remove_dir_all(dir.join("dist")).unwrap();

        let archive = File::open(archive_path.as_path()).unwrap();
        fs::remove_file(archive_path.as_path()).unwrap();
        extract_output_archive_from(&dir, &archive, &files).unwrap();
        assert_eq!(fs::read_to_string(dir.join("dist/a.js")).unwrap(), "a");
    }

    // Unix only: Windows doesn't resolve a relative link target with `/`
    // separators, such as `pkg/index.js`, which is how `tar` stores targets.
    #[cfg(unix)]
    #[test]
    fn symlinks_round_trip_as_links() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(dir.join("dist/pkg")).unwrap();
        fs::write(dir.join("dist/pkg/index.js"), "export default 42;").unwrap();
        let links = [
            ("file.js", "pkg/index.js", false),
            ("dependency", "pkg", true),
            ("dangling", "missing", false),
        ];
        for (name, target, directory) in links {
            symlink(target, &dir.join("dist").join(name), directory);
        }
        let files = ["dist/pkg/index.js", "dist/file.js", "dist/dependency", "dist/dangling"]
            .map(|path| RelativePathBuf::new(path).unwrap());
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &files, &[], &archive_path).unwrap();

        fs::remove_dir_all(dir.join("dist")).unwrap();
        extract_output_archive(&dir, &archive_path, &files).unwrap();
        for (name, target, _) in links {
            let restored = fs::read_link(dir.join("dist").join(name)).unwrap();
            assert_eq!(
                RelativePathBuf::new(restored).unwrap(),
                RelativePathBuf::new(target).unwrap()
            );
        }
        assert_eq!(fs::read_to_string(dir.join("dist/file.js")).unwrap(), "export default 42;");
        assert_eq!(
            fs::read_to_string(dir.join("dist/dependency/index.js")).unwrap(),
            "export default 42;"
        );
        assert!(!dir.join("dist/dangling").as_path().exists());
    }

    #[test]
    fn restore_rejects_writing_through_a_link_outside_the_workspace() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        let sentinel = outside.path().join("sentinel.txt");
        fs::write(&sentinel, "archived").unwrap();
        symlink(outside.path().to_str().unwrap(), &dir.join("link"), true);
        let files = ["link", "link/sentinel.txt"].map(|path| RelativePathBuf::new(path).unwrap());
        let archive_path = dir.join("output.tar.zst");
        create_output_archive(&dir, &files, &[], &archive_path).unwrap();
        fs::write(&sentinel, "must remain unchanged").unwrap();

        let restored = dir.join("restored");
        fs::create_dir_all(&restored).unwrap();
        assert!(extract_output_archive(&restored, &archive_path, &files).is_err());
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "must remain unchanged");
    }

    #[test]
    fn extracting_recreates_empty_folders() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = AbsolutePathBuf::new(tmp.path().join("source")).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        std::fs::create_dir_all(source.join("out/empty").as_path()).unwrap();
        std::fs::write(source.join("out/a.txt").as_path(), "a").unwrap();
        let archive_path = AbsolutePathBuf::new(tmp.path().join("output.tar.zst")).unwrap();
        create_output_archive(&source, &[rel("out/a.txt")], &[rel("out/empty")], &archive_path)
            .unwrap();

        let target = AbsolutePathBuf::new(tmp.path().join("target")).unwrap();
        std::fs::create_dir_all(target.as_path()).unwrap();
        extract_output_archive(&target, &archive_path, &[rel("out/a.txt")]).unwrap();
        assert!(target.join("out/empty").as_path().is_dir());
        assert_eq!(std::fs::read_to_string(target.join("out/a.txt").as_path()).unwrap(), "a");
    }

    /// A lookup takes a result by the files that the result names, and the
    /// restore plans by them. An archive with another set of files fails the
    /// restore, and a file that the result doesn't name isn't written.
    #[test]
    fn extracting_fails_when_the_archive_is_not_what_its_result_names() {
        let tmp = tempfile::TempDir::new().unwrap();
        let source = AbsolutePathBuf::new(tmp.path().join("source")).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        fs::create_dir_all(source.join("out").as_path()).unwrap();
        fs::write(source.join("out/a.txt").as_path(), "a").unwrap();
        fs::write(source.join("out/b.txt").as_path(), "b").unwrap();
        let archive_path = AbsolutePathBuf::new(tmp.path().join("output.tar.zst")).unwrap();
        let stored = [rel("out/a.txt"), rel("out/b.txt")];
        assert_eq!(create_output_archive(&source, &stored, &[], &archive_path).unwrap(), stored);
        let extract_into = |name: &str, files: &[RelativePathBuf]| {
            let target = AbsolutePathBuf::new(tmp.path().join(name)).unwrap();
            fs::create_dir_all(target.as_path()).unwrap();
            let outcome = extract_output_archive(&target, &archive_path, files)
                .map_err(|err| err.to_string());
            (target, outcome)
        };

        let (target, outcome) = extract_into("fewer", &[rel("out/a.txt")]);
        assert_eq!(
            outcome.unwrap_err(),
            "the archive holds 'out/b.txt', which its result doesn't name"
        );
        assert!(!target.join("out/b.txt").as_path().exists());

        let more = [rel("out/a.txt"), rel("out/b.txt"), rel("out/c.txt")];
        let (_, outcome) = extract_into("more", &more);
        assert_eq!(outcome.unwrap_err(), "the archive lacks 'out/c.txt', which its result names");

        let (target, outcome) = extract_into("same", &stored);
        assert_eq!(outcome, Ok(()));
        assert_eq!(fs::read_to_string(target.join("out/b.txt").as_path()).unwrap(), "b");

        // A download checks the same before the archive enters the store.
        let check = |files: &[RelativePathBuf]| {
            let archive = File::open(archive_path.as_path()).unwrap();
            check_output_archive(archive, files).map_err(|err| err.to_string())
        };
        assert_eq!(
            check(&[rel("out/a.txt")]).unwrap_err(),
            "the archive holds 'out/b.txt', which its result doesn't name"
        );
        assert_eq!(
            check(&more).unwrap_err(),
            "the archive lacks 'out/c.txt', which its result names"
        );
        assert_eq!(check(&stored), Ok(()));
    }
}
