//! A generated workspace whose tasks depend on as many paths, of the same
//! kinds and shared by as many tasks, as those of a real one.
//!
//! The numbers come from the cache entries of 216 integration test tasks of
//! <https://github.com/voidzero-dev/void>, recorded on macOS in December 2026.
//! See the README for how close the generated workspace is.

use std::{
    fs::{self, File},
    io::Write as _,
};

use serde_json::json;
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_str::Str;

/// Tasks in the workspace, each in a package of its own.
pub const TASKS: usize = 216;

/// The task with automatic inputs in each package.
pub const AUTOMATIC: &str = "automatic";
/// The task with the same files as explicit `input` globs in each package.
pub const MANUAL: &str = "manual";

/// The environment variable that makes a task fail instead of reading its
/// inputs. It is set for the runs that must hit the cache.
pub const EXPECT_HIT: &str = "VT_CACHE_HIT_BENCHMARK_EXPECT_HIT";

/// The program the tasks run, which is this one.
const PROGRAM: &str = env!("CARGO_BIN_NAME");

/// The inputs that a group of tasks shares.
struct Group {
    /// How many neighboring tasks depend on every path of the group. The next
    /// tasks have a group of their own with as many paths.
    tasks: usize,
    /// Files, spread over the group's folders.
    files: usize,
    /// Paths that the tasks look up and don't find.
    missing: usize,
    /// Folders that the tasks look up but don't list.
    folders: usize,
    /// Folders that the tasks list.
    listed_folders: usize,
    /// Sizes in MB of further files. In void these are native binaries, which
    /// are three quarters of the bytes that a run reads.
    large_files: &'static [usize],
}

/// Every task belongs to one group of each kind.
const GROUPS: [Group; 6] = [
    Group { tasks: 2, files: 92, missing: 653, folders: 26, listed_folders: 2, large_files: &[] },
    Group { tasks: 6, files: 174, missing: 191, folders: 67, listed_folders: 4, large_files: &[] },
    Group {
        tasks: 24,
        files: 422,
        missing: 605,
        folders: 132,
        listed_folders: 6,
        large_files: &[],
    },
    Group {
        tasks: 54,
        files: 544,
        missing: 86,
        folders: 128,
        listed_folders: 38,
        large_files: &[],
    },
    Group {
        tasks: 108,
        files: 341,
        missing: 266,
        folders: 140,
        listed_folders: 0,
        large_files: &[150, 50],
    },
    Group {
        tasks: 216,
        files: 422,
        missing: 452,
        folders: 241,
        listed_folders: 58,
        large_files: &[50, 50],
    },
];

/// Sizes in bytes that the files go through, the deciles of void's files under
/// 100 KB.
const FILE_SIZES: [usize; 10] = [117, 377, 690, 1054, 1497, 2136, 3182, 5071, 8714, 24516];
/// The size of every [`MEDIUM_FILE_INTERVAL`]th file instead.
const MEDIUM_FILE_SIZE: usize = 800_000;
const MEDIUM_FILE_INTERVAL: usize = 50;

const MB: usize = 1_000_000;

impl Group {
    /// The group's folder that `task` depends on, relative to the workspace.
    fn folder_of(&self, task: usize) -> Str {
        self.folder(task / self.tasks)
    }

    fn folder(&self, index: usize) -> Str {
        vt_str::format!("inputs/shared-by-{:03}-tasks/group-{index:03}", self.tasks)
    }

    const fn all_folders(&self) -> usize {
        self.folders + self.listed_folders
    }
}

/// Names a folder of a group as deep as a typical input of void is.
fn folder(group: &AbsolutePath, index: usize) -> AbsolutePathBuf {
    group.join(vt_str::format!("packages/application/source/features/feature-{index:03}"))
}

fn file(group: &AbsolutePath, folders: usize, index: usize) -> AbsolutePathBuf {
    folder(group, index % folders).join(vt_str::format!("component-{index:04}.ts"))
}

fn large_file(group: &AbsolutePath, index: usize) -> AbsolutePathBuf {
    folder(group, index).join(vt_str::format!("binary-{index}.node"))
}

/// Names a path that isn't there. As in void, the folder that would hold it is
/// missing too for three of four.
fn missing(group: &AbsolutePath, folders: usize, index: usize) -> AbsolutePathBuf {
    let folder = folder(group, index % folders);
    if index.is_multiple_of(4) {
        folder.join(vt_str::format!("missing-{index:04}.ts"))
    } else {
        folder.join(vt_str::format!("missing-{index:04}/package.json"))
    }
}

/// Writes the workspace to `root`, an existing empty folder.
pub fn write(root: &AbsolutePath) {
    write_file(&root.join("package.json"), br#"{ "name": "workspace", "private": true }"#);
    write_file(&root.join("pnpm-workspace.yaml"), b"packages:\n  - 'packages/*'\n");
    for task in 0..TASKS {
        write_package(root, task);
    }

    // Any content will do, as long as it isn't all zeros, which a file system
    // may not store.
    let content: Box<[u8]> = (0..=u8::MAX).cycle().take(MB).collect();
    for group in &GROUPS {
        for index in 0..TASKS / group.tasks {
            write_inputs(&root.join(group.folder(index)), group, &content);
        }
    }
}

fn write_package(root: &AbsolutePath, task: usize) {
    let folder = root.join("packages").join(package(task));
    fs::create_dir_all(&folder).unwrap();
    write_file(
        &folder.join("package.json"),
        json!({ "name": package(task) }).to_string().as_bytes(),
    );

    let command = vt_str::format!("{PROGRAM} {READ} {task}");
    let globs = GROUPS.each_ref().map(|group| {
        json!({ "pattern": vt_str::format!("{}/**", group.folder_of(task)), "base": "workspace" })
    });
    let config = json!({
        "tasks": {
            AUTOMATIC: { "command": command, "cache": { "untrackedEnv": [EXPECT_HIT] } },
            MANUAL: { "command": command, "cache": { "untrackedEnv": [EXPECT_HIT], "input": globs } },
        },
    });
    write_file(&folder.join("vite-task.json"), config.to_string().as_bytes());
}

fn write_inputs(folder_of_group: &AbsolutePath, group: &Group, content: &[u8]) {
    let folders = group.all_folders();
    for index in 0..folders {
        fs::create_dir_all(folder(folder_of_group, index)).unwrap();
    }
    for index in 0..group.files {
        let size = if index % MEDIUM_FILE_INTERVAL == MEDIUM_FILE_INTERVAL - 1 {
            MEDIUM_FILE_SIZE
        } else {
            FILE_SIZES[index % FILE_SIZES.len()]
        };
        write_file(&file(folder_of_group, folders, index), &content[..size]);
    }
    for (index, &megabytes) in group.large_files.iter().enumerate() {
        let mut file = File::create(large_file(folder_of_group, index)).unwrap();
        for _ in 0..megabytes {
            file.write_all(content).unwrap();
        }
    }
}

fn write_file(path: &AbsolutePath, content: &[u8]) {
    fs::write(path, content).unwrap();
}

/// A file that the first package's tasks depend on.
pub fn file_of_first_task(root: &AbsolutePath) -> AbsolutePathBuf {
    let group = &GROUPS[0];
    file(&root.join(group.folder_of(0)), group.all_folders(), group.files - 1)
}

/// A path that the first package's tasks don't find, in a folder that exists.
pub fn missing_path_of_first_task(root: &AbsolutePath) -> AbsolutePathBuf {
    let group = &GROUPS[0];
    missing(&root.join(group.folder_of(0)), group.all_folders(), 0)
}

/// The package that holds the tasks at index `task`.
pub fn package(task: usize) -> Str {
    vt_str::format!("package-{task:03}")
}

/// The argument that makes this program read a task's inputs.
pub const READ: &str = "read";

/// Accesses every input of `task`, from its package, so that `vp run` records
/// them. Opening a file is enough for it to count as read.
pub fn read(task: usize) {
    let package = vt_path::current_dir().unwrap();
    let root = package.parent().unwrap().parent().unwrap();
    for group in &GROUPS {
        let folder_of_group = root.join(group.folder_of(task));
        let folders = group.all_folders();
        for index in 0..group.files {
            File::open(file(&folder_of_group, folders, index)).unwrap();
        }
        for index in 0..group.large_files.len() {
            File::open(large_file(&folder_of_group, index)).unwrap();
        }
        for index in 0..group.missing {
            fs::metadata(missing(&folder_of_group, folders, index)).unwrap_err();
        }
        for index in 0..group.listed_folders {
            for entry in fs::read_dir(folder(&folder_of_group, index)).unwrap() {
                entry.unwrap();
            }
        }
        for index in group.listed_folders..folders {
            assert!(fs::metadata(folder(&folder_of_group, index)).unwrap().is_dir());
        }
    }
}
