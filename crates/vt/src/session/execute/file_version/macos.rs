//! Versions from generation counts, which APFS and HFS+ keep for each file.

use std::{
    ffi::{c_int, c_void},
    fs::{File, Metadata},
    io,
    mem::MaybeUninit,
    os::fd::AsRawFd as _,
};

use nix::{
    NixPath as _,
    libc::{
        ATTR_BIT_MAP_COUNT, ATTR_CMN_CHGTIME, ATTR_CMN_DEVID, ATTR_CMN_FILEID, ATTR_CMN_GEN_COUNT,
        ATTR_CMN_OBJTYPE, ATTR_CMN_RETURNED_ATTRS, FSOPT_ATTR_CMN_EXTENDED, attribute_set_t,
        attrlist, dev_t, fgetattrlist, getattrlist, timespec,
    },
};
use vt_path::AbsolutePath;
use wincode::{SchemaRead, SchemaWrite};

use super::unix;

#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub(super) enum Version {
    Generation {
        device: dev_t,
        /// Tells a file from one moved over it, whose count may be the same.
        file_id: u64,
        /// The number of times the content was modified.
        generation: u32,
        /// When the content or the metadata last changed, in seconds and
        /// nanoseconds. `write` updates the count before the content, but this
        /// after it, so a write that a read overlaps shows here.
        changed: (i64, i64),
    },
    /// Other file systems, such as `ExFAT`, don't keep counts, so they have the
    /// gaps that [`unix::Version`] lists.
    Times(unix::Version),
}

impl Version {
    pub(super) fn is_older_than(&self, later: &Self) -> bool {
        match (self, later) {
            (
                Self::Generation { device, changed, .. },
                Self::Generation { device: later_device, changed: later_changed, .. },
            ) => device == later_device && changed < later_changed,
            (Self::Times(version), Self::Times(later)) => version.is_older_than(later),
            _ => false,
        }
    }
}

pub(super) fn of_file(file: &File) -> Option<Version> {
    let attributes = Attributes::get(|request, reply, size| {
        // SAFETY: the descriptor is open, and `get` passes valid buffers.
        unsafe { fgetattrlist(file.as_raw_fd(), request, reply, size, FSOPT_ATTR_CMN_EXTENDED) }
    });
    attributes.map_or_else(|| unix::of_file(file).map(Version::Times), Attributes::version)
}

pub(super) fn of_path(path: &AbsolutePath) -> Option<Version> {
    let attributes = path
        .as_path()
        .with_nix_path(|path| {
            Attributes::get(|request, reply, size| {
                // SAFETY: the path ends with a NUL, and `get` passes valid
                // buffers.
                unsafe { getattrlist(path.as_ptr(), request, reply, size, FSOPT_ATTR_CMN_EXTENDED) }
            })
        })
        .ok()?;
    attributes.map_or_else(|| unix::of_path(path).map(Version::Times), Attributes::version)
}

pub(super) fn with_metadata(path: &AbsolutePath) -> io::Result<(Metadata, Option<Version>)> {
    // The version first: it must not be of a later change than the metadata.
    let version = of_path(path);
    let metadata = std::fs::symlink_metadata(path.as_path())?;
    let version = version.filter(|_| metadata.is_file());
    Ok((metadata, version))
}

/// Only on file systems that keep generation counts, which are local.
pub(super) fn can_be_kept(path: &AbsolutePath) -> bool {
    matches!(of_path(path), Some(Version::Generation { .. }))
}

/// A file has no version while it's in a memory map, and a write that is still
/// running changes the version again when it ends.
pub(super) const fn may_have_writer(_file: &File) -> bool {
    false
}

/// What `getattrlist` replies to a request for [`Attributes::REQUESTED`]: the
/// attributes in the order of their bits, each aligned to 4 bytes.
#[repr(C, packed(4))]
#[derive(Clone, Copy)]
struct Attributes {
    length: u32,
    returned: attribute_set_t,
    device: dev_t,
    object_type: u32,
    changed: timespec,
    generation: u32,
    file_id: u64,
}

impl Attributes {
    const REQUESTED: u32 = ATTR_CMN_RETURNED_ATTRS
        | ATTR_CMN_DEVID
        | ATTR_CMN_OBJTYPE
        | ATTR_CMN_CHGTIME
        | ATTR_CMN_GEN_COUNT
        | ATTR_CMN_FILEID;

    /// `call` is `getattrlist` or `fgetattrlist`, given the request, the buffer
    /// for the reply, and its size. Returns `None` if it fails or the file
    /// system doesn't have all the attributes.
    fn get(call: impl FnOnce(*mut c_void, *mut c_void, usize) -> c_int) -> Option<Self> {
        let mut request = attrlist {
            bitmapcount: ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: Self::REQUESTED,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        let mut reply = MaybeUninit::<Self>::zeroed();
        if call((&raw mut request).cast(), reply.as_mut_ptr().cast(), size_of::<Self>()) != 0 {
            return None;
        }
        // SAFETY: every field is made of integers, which `zeroed` and the call
        // have initialized.
        let reply = unsafe { reply.assume_init() };
        // An attribute that the file system doesn't have is left out, and the
        // ones after it move up.
        (reply.returned.commonattr == Self::REQUESTED).then_some(reply)
    }

    fn version(self) -> Option<Version> {
        /// `VREG` and `VDIR` in `sys/vnode.h`.
        const FILE_OR_FOLDER: [u32; 2] = [1, 2];

        // The metadata of a device or a pipe says nothing about what it reads
        // as. The count is 0 while a program maps the file as shared: it can
        // write to it at any time without macOS noticing.
        if !FILE_OR_FOLDER.contains(&{ self.object_type }) || self.generation == 0 {
            return None;
        }
        Some(Version::Generation {
            device: self.device,
            file_id: self.file_id,
            generation: self.generation,
            changed: (self.changed.tv_sec, self.changed.tv_nsec),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, ptr, sync::Arc};

    use nix::libc::{MAP_FAILED, MAP_SHARED, PROT_READ, PROT_WRITE, mmap, munmap};

    use super::*;
    use crate::session::execute::fingerprint_reader::FingerprintReader;

    #[test]
    fn file_written_through_a_memory_map_is_read_again() {
        let dir = tempfile::TempDir::new().unwrap();
        let path: Arc<AbsolutePath> = AbsolutePath::new(dir.path()).unwrap().join("a.txt").into();
        fs::write(&*path, "one").unwrap();
        let file = File::options().read(true).write(true).open(&*path).unwrap();
        let unmapped = of_file(&file);
        assert!(matches!(unmapped, Some(Version::Generation { .. })));

        // SAFETY: maps the 3 bytes of the open file at an address the system
        // picks.
        let map = unsafe {
            mmap(ptr::null_mut(), 3, PROT_READ | PROT_WRITE, MAP_SHARED, file.as_raw_fd(), 0)
        };
        assert_ne!(map, MAP_FAILED);
        let reader = FingerprintReader::default();
        let first = reader.hash_file(&path).unwrap();
        // SAFETY: the map is writable and nothing else in this process uses it.
        unsafe { map.cast::<u8>().write_volatile(b'x') };
        assert_ne!(reader.hash_file(&path).unwrap(), first);

        // The write still shows once the count is back.
        // SAFETY: this is the map from above, which isn't used after this.
        assert_eq!(unsafe { munmap(map, 3) }, 0);
        let written = of_file(&file);
        assert!(matches!(written, Some(Version::Generation { .. })));
        assert_ne!(written, unmapped);
    }
}
