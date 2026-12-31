mod test_utils;

use std::{
    env::current_dir,
    fs::{self, File, OpenOptions},
    path::Path,
    process::Stdio,
};

use fspy::PathAccess;
use test_log::test;
use test_utils::{assert_contains, assert_moved, assert_not_contains};

#[test(tokio::test)]
async fn open_read() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        let _ = File::open("hello");
    })
    .await?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn open_write() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let _ = OpenOptions::new().write(true).open(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, tmp_path.as_path(), PathAccess::Write);

    Ok(())
}

#[test(tokio::test)]
async fn rename() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    // On Windows the source is recorded from its handle, by its long name,
    // while `TEMP` may hold an 8.3 short name.
    let tmp_path = tmp_dir.path().canonicalize()?;
    File::create(tmp_path.join("source"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let tmp_path = std::path::Path::new(&tmp_path_str);
        fs::rename(tmp_path.join("source"), tmp_path.join("destination")).unwrap();
    })
    .await?;
    assert_moved(&accesses, &tmp_path.join("source"), &tmp_path.join("destination"));

    Ok(())
}

/// A whole folder is moved in one call, so nothing under it is recorded.
#[test(tokio::test)]
async fn rename_folder() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().canonicalize()?;
    fs::create_dir(tmp_path.join("source"))?;
    File::create(tmp_path.join("source/file"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let tmp_path = std::path::Path::new(&tmp_path_str);
        fs::rename(tmp_path.join("source"), tmp_path.join("destination")).unwrap();
    })
    .await?;
    assert_moved(&accesses, &tmp_path.join("source"), &tmp_path.join("destination"));
    assert_not_contains(&accesses, &tmp_path.join("source").join("file"));
    assert_not_contains(&accesses, &tmp_path.join("destination").join("file"));

    Ok(())
}

#[test(tokio::test)]
async fn hard_link_destination() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    File::create(tmp_dir.path().join("original"))?;
    let tmp_dir_str = tmp_dir.path().to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_dir_str, |tmp_dir_str: String| {
        let tmp_dir = std::path::Path::new(&tmp_dir_str);
        fs::hard_link(tmp_dir.join("original"), tmp_dir.join("link")).unwrap();
    })
    .await?;
    assert_contains(&accesses, tmp_dir.path().join("link").as_path(), PathAccess::Write);

    Ok(())
}

/// The `renameat2` system call, made directly since glibc added its wrapper
/// in 2.28, with both paths relative to a descriptor for their folder.
#[cfg(target_os = "linux")]
#[test(tokio::test)]
async fn renameat2() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().canonicalize()?;
    File::create(tmp_path.join("source"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        use std::os::fd::AsRawFd as _;
        let dir = File::open(tmp_path_str).unwrap();
        let dir_fd = dir.as_raw_fd();
        // SAFETY: the descriptor is open and the names are valid C strings.
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                dir_fd,
                c"source".as_ptr(),
                dir_fd,
                c"destination".as_ptr(),
                0,
            )
        };
        assert_eq!(result, 0);
    })
    .await?;
    assert_moved(&accesses, &tmp_path.join("source"), &tmp_path.join("destination"));

    Ok(())
}

/// macOS's `renamex_np`, and `renameatx_np` with both paths relative to a
/// descriptor for their folder.
#[cfg(target_os = "macos")]
#[test(tokio::test)]
async fn renamex_np() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    // A descriptor's path is its real path, and `TMPDIR` is under the `/var`
    // link.
    let tmp_path = tmp_dir.path().canonicalize()?;
    File::create(tmp_path.join("source"))?;
    File::create(tmp_path.join("source_at"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        use std::{ffi::CString, os::fd::AsRawFd as _};
        let source = CString::new(format!("{tmp_path_str}/source")).unwrap();
        let destination = CString::new(format!("{tmp_path_str}/destination")).unwrap();
        // SAFETY: the paths are valid C strings.
        assert_eq!(unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), 0) }, 0);
        let dir = File::open(tmp_path_str).unwrap();
        let dir_fd = dir.as_raw_fd();
        // SAFETY: the descriptor is open and the names are valid C strings.
        let result = unsafe {
            libc::renameatx_np(dir_fd, c"source_at".as_ptr(), dir_fd, c"destination_at".as_ptr(), 0)
        };
        assert_eq!(result, 0);
    })
    .await?;
    for (source, destination) in [("source", "destination"), ("source_at", "destination_at")] {
        assert_moved(&accesses, &tmp_path.join(source), &tmp_path.join(destination));
    }

    Ok(())
}

#[test(tokio::test)]
async fn symlink_destination() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    // On Windows the link is recorded from its handle, by its long name, while
    // `TEMP` may hold an 8.3 short name, so name the links by the long name.
    let tmp_path = tmp_dir.path().canonicalize()?;
    fs::create_dir(tmp_path.join("folder"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let tmp_dir = std::path::Path::new(&tmp_path_str);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("file", tmp_dir.join("file_link")).unwrap();
            std::os::unix::fs::symlink("folder", tmp_dir.join("folder_link")).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file("file", tmp_dir.join("file_link")).unwrap();
            std::os::windows::fs::symlink_dir("folder", tmp_dir.join("folder_link")).unwrap();
        }
    })
    .await?;
    assert_contains(&accesses, &tmp_path.join("file_link"), PathAccess::Write);
    let folder_link = tmp_path.join("folder_link");
    #[cfg(unix)]
    assert_contains(&accesses, &folder_link, PathAccess::Write);
    // `CreateSymbolicLinkW` makes a folder link as a folder, recorded as a
    // mkdir, before it sets the reparse point.
    #[cfg(windows)]
    test_utils::assert_includes(&accesses, &folder_link, PathAccess::Write);

    Ok(())
}

#[test(tokio::test)]
async fn mkdir() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    fs::create_dir(tmp_dir.path().join("existing"))?;
    let tmp_dir_str = tmp_dir.path().to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_dir_str, |tmp_dir_str: String| {
        let tmp_dir = std::path::Path::new(&tmp_dir_str);
        fs::create_dir(tmp_dir.join("new")).unwrap();
        // Fails, since the folder is there already; recorded anyway.
        fs::create_dir(tmp_dir.join("existing")).unwrap_err();
    })
    .await?;
    assert_contains(&accesses, tmp_dir.path().join("new").as_path(), PathAccess::Mkdir);
    assert_contains(&accesses, tmp_dir.path().join("existing").as_path(), PathAccess::Mkdir);

    Ok(())
}

#[test(tokio::test)]
async fn metadata() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    File::create(&tmp_path)?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();

    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let _ = fs::metadata(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, tmp_path.as_path(), PathAccess::Read);

    Ok(())
}

// Skipped on statically linked musl, whose `dlopen` fails without opening
// the FIFO, so the writers below would wait for a reader forever.
#[cfg(all(target_os = "linux", not(all(target_env = "musl", target_feature = "crt-static"))))]
#[test(tokio::test)]
async fn syscall_during_dlopen() {
    let tmp_dir = tempfile::tempdir().unwrap();
    let fifo_path = tmp_dir.path().join("fifo").to_str().unwrap().to_owned();
    nix::unistd::mkfifo(fifo_path.as_str(), nix::sys::stat::Mode::S_IRWXU).unwrap();

    track_fn!(fifo_path, |fifo_path: String| {
        // The interposer used to resolve libc's syscall with dlsym, which waits for dlopen,
        // so a second thread calling syscall waited for the first through futex, re-entering
        // the interposer until its stack overflowed.
        fn call_syscall_during_dlopen(fifo_path: &str) {
            // This waits for dlopen to open the FIFO, which it reads until writers close.
            let _writer = OpenOptions::new().write(true).open(fifo_path).unwrap();
            // SAFETY: getpid takes no arguments.
            unsafe { libc::syscall(libc::SYS_getpid) };
        }
        // Opening files and spawning threads can also wait for dlopen, so do both first.
        File::open("/").unwrap();
        let path = fifo_path.clone();
        std::thread::spawn(move || {
            let c = std::ffi::CString::new(path.as_str()).unwrap();
            // SAFETY: dlopen fails on the FIFO's empty contents.
            std::thread::spawn(move || unsafe {
                libc::dlopen(c.as_ptr(), libc::RTLD_NOW);
            });
            call_syscall_during_dlopen(&path);
        });
        call_syscall_during_dlopen(&fifo_path);
    })
    .await
    .unwrap();
}

#[test(tokio::test)]
async fn readdir() -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    let tmpdir_path = std::fs::canonicalize(tmpdir.path())?;
    // Reading a non-existent directory results in different tracked accesses on different platforms:
    // - Windows: READ, because the NT APIs open the directory as handle just like files (NtCreateFile/NtOpenFile),
    //   and if that fails, not read dir call (NtQueryDirectoryFile/NtQueryDirectoryFileEx) is made.
    // - macOS/Linux:
    //   - opendir results in a read_dir access. This call is directly made without trying to open the directory as a fd first.
    //   - open + fopendir results in READ access, because open would fail with ENOENT, and fopendir is not called.
    //
    // This difference is acceptable because both will result in a "not found" fingerprint in vite-task.
    // To keep the test consistent across platforms, we create the directory first.
    std::fs::create_dir(tmpdir.path().join("hello_dir"))?;

    let accesses = track_fn!(tmpdir_path.to_str().unwrap().to_owned(), |tmpdir_path: String| {
        std::env::set_current_dir(tmpdir_path).unwrap();
        // Consume at least one entry so that getdents64 fires on seccomp targets.
        let _ = std::fs::read_dir("hello_dir").unwrap().next();
    })
    .await?;
    assert_contains(&accesses, tmpdir_path.join("hello_dir").as_path(), test_utils::read_dir);

    Ok(())
}

/// Lists the folder at `path`.
fn list(path: &Path) {
    assert!(std::fs::read_dir(path).unwrap().all(|entry| entry.is_ok()));
}

#[test(tokio::test)]
async fn readdir_reports_when_the_folder_last_changed() -> anyhow::Result<()> {
    let tmpdir = tempfile::tempdir()?;
    let tmpdir_path = std::fs::canonicalize(tmpdir.path())?;
    let (kept, changing) = (tmpdir_path.join("kept"), tmpdir_path.join("changing"));
    std::fs::create_dir(&kept)?;
    std::fs::create_dir(&changing)?;

    let accesses = track_fn!(tmpdir_path.to_str().unwrap().to_owned(), |tmpdir_path: String| {
        let (kept, changing) =
            (Path::new(&tmpdir_path).join("kept"), Path::new(&tmpdir_path).join("changing"));
        list(&kept);
        list(&changing);
        // Changes within one tick of the clock can have the same time.
        let start = std::time::Instant::now();
        let mut added = 0;
        while start.elapsed() < std::time::Duration::from_millis(100) {
            std::fs::write(changing.join(added.to_string()), "").unwrap();
            added += 1;
        }
        list(&kept);
        list(&changing);
    })
    .await?;

    let changes_of = |folder: &Path| {
        let folder = test_utils::reported_path(folder);
        accesses
            .iter()
            .filter_map(|access| match access {
                PathAccess::ReadDir { path, changed } if path.to_path() == folder => Some(changed),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let (kept_changes, changing_changes) = (changes_of(&kept), changes_of(&changing));
    assert_eq!(kept_changes.len(), 1);
    assert_eq!(changing_changes.len(), 2);
    assert!(!kept_changes.contains(&None) && !changing_changes.contains(&None));
    // Looking the time up takes no more opens than the two listings.
    #[cfg(windows)]
    {
        let kept = test_utils::reported_path(&kept);
        let opens = accesses
            .iter()
            .filter(|access| matches!(access, PathAccess::Read(path) if path.to_path() == kept))
            .count();
        assert_eq!(opens, 2);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;

        let changed = |folder: &Path| {
            let metadata = std::fs::metadata(folder).unwrap();
            Some(metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec())
        };
        assert_eq!(kept_changes.last(), Some(&changed(&kept)));
        assert_eq!(changing_changes.last(), Some(&changed(&changing)));
    }

    Ok(())
}

#[test(tokio::test)]
async fn read_in_subprocess() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        let mut command = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.arg("/c").arg("type hello");
            command
        } else {
            let mut command = std::process::Command::new("/bin/sh");
            command.arg("-c").arg("cat hello");
            command
        };
        command
            .stdout(Stdio::null())
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
            .wait()
            .unwrap();
    })
    .await?;
    assert_contains(&accesses, current_dir().unwrap().join("hello").as_path(), PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn read_program() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        let _ = std::process::Command::new("./not_exist.exe").spawn();
    })
    .await?;
    assert_contains(
        &accesses,
        current_dir().unwrap().join("not_exist.exe").as_path(),
        PathAccess::Read,
    );

    Ok(())
}
