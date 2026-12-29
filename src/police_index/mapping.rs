//! Read-only views of validated packed postings. Retire the view regularly
//! so random probes do not pin the entire index in the process working set.
use std::{fs::File, os::windows::io::AsRawHandle};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READONLY, UnmapViewOfFile,
    },
};

// Only map fixed local drives. Network shares and removable volumes may
// disappear between page faults, so retain fallible reads there.
pub(super) fn fixed_disk(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = [letter as u16, 58, 92, 0];
    // SAFETY: root is a NUL-terminated UTF-16 drive root.
    unsafe { GetDriveTypeW(root.as_ptr()) == 3 } // DRIVE_FIXED
}

pub(super) struct View {
    handle: HANDLE,
    address: MEMORY_MAPPED_VIEW_ADDRESS,
    length: usize,
    remaining: usize,
}

// SAFETY: an owned read-only mapping has no thread affinity. No references
// escape copy(), and remapping and destruction require exclusive access.
unsafe impl Send for View {}

impl View {
    pub(super) fn open(file: &File) -> Option<Self> {
        let length = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if length == 0 || length > isize::MAX as usize {
            return None;
        }
        unsafe {
            let handle = CreateFileMappingW(
                HANDLE(file.as_raw_handle()),
                None,
                PAGE_READONLY,
                0,
                0,
                None,
            )
            .ok()?;
            Some(Self {
                handle,
                address: Default::default(),
                length,
                remaining: 0,
            })
        }
    }

    pub(super) fn copy(&mut self, offset: u64, dst: &mut [u32]) -> bool {
        if dst.is_empty() {
            return true;
        }
        let Ok(start) = usize::try_from(offset) else {
            return false;
        };
        let bytes = std::mem::size_of_val(dst);
        if start > self.length || bytes > self.length - start {
            return false;
        }
        // Charge both pages for a possible unaligned straddle.
        let pages = ((start & 4095) + bytes).div_ceil(4096);
        if self.remaining < pages {
            self.release();
            self.address = unsafe { MapViewOfFile(self.handle, FILE_MAP_READ, 0, 0, self.length) };
            if self.address.Value.is_null() {
                return false;
            }
            self.remaining = 512;
        }
        self.remaining = self.remaining.saturating_sub(pages);
        // SAFETY: the index handle denies writers. Bounds above cover the
        // complete transfer, and byte copies support unaligned NPY payloads.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.address.Value.cast::<u8>().add(start),
                dst.as_mut_ptr().cast(),
                bytes,
            );
        }
        true
    }

    pub(super) fn release(&mut self) {
        self.remaining = 0;
        if !self.address.Value.is_null() {
            unsafe {
                let _ = UnmapViewOfFile(std::mem::take(&mut self.address));
            }
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.release();
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}
