//! Output archive creation and extraction using tar + zstd compression.

use std::{
    fs::{File, Metadata},
    io::{self, Read, Write},
};

use vt_path::{AbsolutePath, RelativePathBuf};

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
/// Returns the files and links it stored, in the order of `output_files`.
///
/// # Errors
///
/// Returns an error if creating the archive file or adding entries fails, or if
/// a file shrinks while it's stored.
pub fn create_output_archive(
    workspace_root: &AbsolutePath,
    output_files: &[RelativePathBuf],
    output_folders: &[RelativePathBuf],
    archive_path: &AbsolutePath,
) -> anyhow::Result<Vec<RelativePathBuf>> {
    let file = File::create(archive_path.as_path())?;
    write_output_archive(workspace_root, output_files, output_folders, file)
}

/// [`create_output_archive`], writing the archive to `writer`.
fn write_output_archive(
    workspace_root: &AbsolutePath,
    output_files: &[RelativePathBuf],
    output_folders: &[RelativePathBuf],
    writer: impl Write,
) -> anyhow::Result<Vec<RelativePathBuf>> {
    let mut builder = tar::Builder::new(zstd::Encoder::new(writer, 0)?);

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

    let mut stored = Vec::with_capacity(output_files.len());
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
            append_file(&mut builder, rel_path, &metadata, File::open(abs_path.as_path())?)?;
        } else if metadata.file_type().is_symlink() {
            let target = std::fs::read_link(abs_path.as_path())?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, rel_path.as_str(), target)?;
        } else {
            continue;
        }
        stored.push(rel_path.clone());
    }

    // Finishing writes the last bytes, which can fail too, as on a full disk.
    builder.into_inner()?.finish()?.flush()?;
    Ok(stored)
}

/// Store the file `path`, whose `metadata` was read before. Another process may
/// still write to it, such as a daemon to its log, but the archive must have
/// exactly the size in the header, or everything after it can't be read. So a
/// file that grew is stored up to its earlier size, and one that shrank is an
/// error.
fn append_file(
    builder: &mut tar::Builder<impl Write>,
    path: &RelativePathBuf,
    metadata: &Metadata,
    file: File,
) -> anyhow::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_metadata(metadata);
    header.set_cksum();
    let mut contents = file.take(metadata.len());
    builder.append_data(&mut header, path.as_str(), &mut contents)?;
    if contents.limit() > 0 {
        anyhow::bail!("'{path}' shrank while it was archived");
    }
    Ok(())
}

/// The size of the file at `path`, such as an archive, or `None` if it can't
/// be read. Only for logging.
pub fn file_size(path: &AbsolutePath) -> Option<u64> {
    std::fs::metadata(path.as_path()).ok().map(|metadata| metadata.len())
}

/// Extract the tar.zst archive that `reader` reads, restoring files, folders
/// and symbolic links relative to workspace root.
///
/// Parent directories are created automatically. Existing files are overwritten.
///
/// # Errors
///
/// Returns an error if reading the archive or extracting entries fails.
pub fn extract_output_archive(
    workspace_root: &AbsolutePath,
    reader: impl Read,
) -> anyhow::Result<()> {
    let decoder = zstd::Decoder::new(reader)?;
    let mut archive = tar::Archive::new(decoder);

    #[cfg(not(windows))]
    archive.unpack(workspace_root.as_path())?;
    #[cfg(windows)]
    unpack_with_directory_links(&mut archive, workspace_root)?;
    Ok(())
}

/// [`tar::Archive::unpack`], except that a restored link whose target is a
/// directory becomes a directory link: `tar` creates every link with
/// `symlink_file` on Windows, and Windows doesn't follow a file link to a
/// directory. Links are fixed up once every entry is unpacked, so their targets
/// exist when they are checked.
#[cfg(windows)]
fn unpack_with_directory_links(
    archive: &mut tar::Archive<impl Read>,
    workspace_root: &AbsolutePath,
) -> anyhow::Result<()> {
    // As `tar::Archive::unpack` does: the canonical root is a verbatim (`\\?\`)
    // path, which lifts Windows' path length limit.
    let root = std::fs::canonicalize(workspace_root.as_path())
        .unwrap_or_else(|_| workspace_root.as_path().to_path_buf());
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let is_link = entry.header().entry_type().is_symlink();
        let link = root.join(entry.path()?);
        if entry.unpack_in(&root)? && is_link {
            links.push(link);
        }
    }
    for link in links {
        let target = std::fs::read_link(&link)?;
        if link.parent().is_some_and(|parent| parent.join(&target).is_dir()) {
            std::fs::remove_file(&link)?;
            std::os::windows::fs::symlink_dir(&target, &link)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vt_path::AbsolutePathBuf;

    use super::*;

    /// Files that are gone by the time they'd be stored aren't listed, and
    /// folders never are.
    #[test]
    fn creating_returns_the_stored_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        fs::create_dir_all(root.join("dist/empty").as_path()).unwrap();
        fs::write(root.join("dist/a.js").as_path(), "a").unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        let stored = create_output_archive(
            &root,
            &[rel("dist/a.js"), rel("dist/gone.js")],
            &[rel("dist/empty")],
            &root.join("out.tar.zst"),
        )
        .unwrap();
        assert_eq!(stored, [rel("dist/a.js")]);
    }

    /// A file's size is read before its contents. If it grows in between, the
    /// files after it can still be read.
    #[test]
    fn file_that_changes_while_it_is_archived() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let log = RelativePathBuf::new("log.txt").unwrap();
        let log_path = dir.join(&log);
        fs::write(log_path.as_path(), "line 1\n").unwrap();
        let metadata = fs::symlink_metadata(log_path.as_path()).unwrap();
        let open = || File::open(log_path.as_path()).unwrap();

        fs::write(log_path.as_path(), "line 1\nline 2\n").unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        append_file(&mut builder, &log, &metadata, open()).unwrap();
        append_file(&mut builder, &log, &metadata, open()).unwrap();
        let archive = builder.into_inner().unwrap();
        let mut archive = tar::Archive::new(archive.as_slice());
        let contents: Vec<_> = archive
            .entries()
            .unwrap()
            .map(|entry| io::read_to_string(entry.unwrap()).unwrap())
            .collect();
        assert_eq!(contents, ["line 1\n", "line 1\n"]);

        fs::write(log_path.as_path(), "").unwrap();
        let mut builder = tar::Builder::new(Vec::new());
        let error = append_file(&mut builder, &log, &metadata, open()).unwrap_err();
        assert_eq!(error.to_string(), "'log.txt' shrank while it was archived");
    }

    /// The encoder buffers a small archive until it's finished, so on a full
    /// disk, nothing fails before that.
    #[test]
    fn failing_to_write_the_end_of_an_archive_is_an_error() {
        struct FullDisk;
        impl Write for FullDisk {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let root = vt_path::current_dir().unwrap();
        assert!(write_output_archive(&root, &[], &[], FullDisk).is_err());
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
        extract_output_archive(&dir, File::open(&archive_path).unwrap()).unwrap();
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
        assert!(extract_output_archive(&restored, File::open(&archive_path).unwrap()).is_err());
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
        extract_output_archive(&target, File::open(&archive_path).unwrap()).unwrap();
        assert!(target.join("out/empty").as_path().is_dir());
        assert_eq!(std::fs::read_to_string(target.join("out/a.txt").as_path()).unwrap(), "a");
    }
}
