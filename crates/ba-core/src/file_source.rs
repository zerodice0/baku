//! A private, immutable view of a file on disk, a writer that reuses its extents, and the
//! atomic replace a save goes through.

use ba_blend::Blend;
use std::any::Any;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Smaller files are read: a mapping saves nothing worth a descriptor.
pub(crate) const MAP_MIN: u64 = 1 << 20;

/// A copy-on-write clone of a file, mapped. No later write, truncation or replacement of the
/// original reaches it.
pub struct Source {
    map: memmap2::Mmap,
    /// The clone, which `copy_file_range` shares extents with.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    file: File,
    len: usize,
}

impl Source {
    /// Clone `path` without a name beside it and map the clone. `None` where the filesystem
    /// cannot clone or the folder cannot be written; the caller then reads the file.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        Self::clone_of(&File::open(path)?, path)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn open(_path: &Path) -> io::Result<Option<Self>> {
        Ok(None)
    }

    /// Compressed inputs must be read into the decoder, not cloned and mapped.
    pub(crate) fn clone_raw_blend(file: &mut File, path: &Path) -> io::Result<Option<Self>> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::io::{Read, Seek};
            if file.metadata()?.len() >= MAP_MIN {
                let mut magic = [0; 7];
                let raw = file.read_exact(&mut magic).is_ok() && magic == *b"BLENDER";
                file.rewind()?;
                if raw {
                    return Self::clone_of(file, path);
                }
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = (file, path);
        Ok(None)
    }

    /// [`Self::open`] for a file already open at `path`, so that what was checked on
    /// `original` is what gets mapped.
    #[cfg(target_os = "linux")]
    pub fn clone_of(original: &File, path: &Path) -> io::Result<Option<Self>> {
        use std::os::unix::fs::OpenOptionsExt;
        let folder = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::TMPFILE.bits() as i32)
            .mode(0o600)
            .open(folder)
        else {
            return Ok(None);
        };
        if rustix::fs::ioctl_ficlone(&file, original).is_err() {
            return Ok(None);
        }
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if len == 0 {
            return Ok(None);
        }
        // SAFETY: the clone has no name and this process never writes it again.
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Some(Self { map, file, len }))
    }

    /// [`Self::open`] for a file already open at `path`, so that what was checked on
    /// `original` is what gets mapped. The clone has a hidden name for as long as it takes
    /// to open and unlink it.
    #[cfg(target_os = "macos")]
    pub fn clone_of(original: &File, path: &Path) -> io::Result<Option<Self>> {
        let Some(file) = private_clone(original, path)? else {
            return Ok(None);
        };
        let len = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if len == 0 {
            return Ok(None);
        }
        // SAFETY: the clone has no name and this process only holds it open for reading.
        let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else {
            return Ok(None);
        };
        Ok(Some(Self { map, file, len }))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn clone_of(_original: &File, _path: &Path) -> io::Result<Option<Self>> {
        Ok(None)
    }

    pub(crate) fn into_blend(self) -> ba_blend::Result<Blend<'static>> {
        let source = Arc::new(self);
        #[cfg(target_os = "linux")]
        if source.len >= 64 << 20 {
            return Blend::from_mapped_releasing(source.clone(), |offset, len| {
                // SAFETY: Linux drops page table entries, not file bytes.
                // The unlinked, immutable backing remains readable.
                let _ = unsafe {
                    source.map.unchecked_advise_range(memmap2::UncheckedAdvice::DontNeed, offset, len)
                };
            });
        }
        Blend::from_mapped(source)
    }

    /// Transfer ownership of the immutable mapping to another file decoder.
    /// The view's length can be shorter than the mapping after `truncate`.
    pub fn into_mapping(self) -> (memmap2::Mmap, usize) {
        (self.map, self.len)
    }

    /// Start reading the whole private clone for a caller about to hash it.
    #[cfg(target_os = "macos")]
    pub(crate) fn read_ahead(&self) {
        use std::os::fd::AsRawFd;
        const STEP: usize = 1 << 30;
        for offset in (0..self.len).step_by(STEP) {
            let range = libc::radvisory {
                ra_offset: offset as libc::off_t,
                ra_count: STEP.min(self.len - offset) as libc::c_int,
            };
            // SAFETY: the descriptor and the readable range both outlive the call.
            unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_RDADVISE, &range) };
        }
    }

    /// Hide a trailer that follows the Blender stream.
    pub fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    /// The file offset of `data` when it is a slice of this mapping.
    #[cfg(target_os = "linux")]
    fn offset_of(&self, data: &[u8]) -> Option<u64> {
        let start = (data.as_ptr() as usize).checked_sub(self.map.as_ptr() as usize)?;
        (start.checked_add(data.len())? <= self.map.len()).then_some(start as u64)
    }
}

/// An unlinked copy-on-write clone of `original`, which was opened from `path`.
#[cfg(target_os = "macos")]
fn private_clone(original: &File, path: &Path) -> io::Result<Option<File>> {
    use std::os::darwin::fs::MetadataExt;
    use std::os::unix::ffi::OsStrExt;
    /// `_RMFILE_OK` of `<sys/unistd.h>`: entries of a folder may be removed. An append-only
    /// flag or an ACL denying `delete_child` lets a file be created there and then kept.
    const RMFILE_OK: libc::c_int = 1 << 14;
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let source = original.metadata()?;
    let Ok(folder_name) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return Ok(None);
    };
    // Cloning a folder would copy its tree, and a clone inherits the flags that lock a file.
    if !source.is_file()
        || source.st_flags()
            & (libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND)
            != 0
        // SAFETY: a NUL-terminated path that outlives the call.
        || unsafe { libc::access(folder_name.as_ptr(), RMFILE_OK) } != 0
    {
        return Ok(None);
    }
    // Cloned from the open descriptor, so a symbolic link is followed once, by the open.
    let Ok(clone) = tempfile::Builder::new().prefix(".ba-map-").make_in(folder, |name| {
        rustix::fs::fclonefileat(original, rustix::fs::CWD, name, rustix::fs::CloneFlags::empty())
            .map_err(io::Error::from)
    }) else {
        return Ok(None);
    };
    let name = clone.into_temp_path();
    let opened = File::open(&name);
    // An inherited ACL entry can deny removing the clone itself.
    let removed = std::fs::remove_file(&name)
        .or_else(|_| unlock(&name).and_then(|()| std::fs::remove_file(&name)));
    // A mapping of a clone that kept its name could be written through that name.
    if removed.is_err() {
        return Ok(None);
    }
    // The name is gone: a drop would remove whatever takes it next.
    let _ = name.keep();
    Ok(opened.ok())
}

/// Clear the file flags and the access control list of a clone this process owns.
#[cfg(target_os = "macos")]
fn unlock(path: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    // `<sys/acl.h>`, which the libc crate does not declare.
    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    unsafe extern "C" {
        fn acl_init(count: libc::c_int) -> *mut libc::c_void;
        fn acl_set_file(
            path: *const libc::c_char,
            kind: libc::c_int,
            acl: *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_free(object: *mut libc::c_void) -> libc::c_int;
    }
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: the path is NUL-terminated and outlives the calls; the empty list is freed once,
    // after its only use.
    unsafe {
        libc::chflags(path.as_ptr(), 0);
        let empty = acl_init(0);
        if empty.is_null() {
            return Err(io::Error::last_os_error());
        }
        let cleared = acl_set_file(path.as_ptr(), ACL_TYPE_EXTENDED, empty);
        let error = io::Error::last_os_error();
        acl_free(empty);
        if cleared != 0 {
            return Err(error);
        }
    }
    Ok(())
}

impl std::ops::Deref for Source {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.map[..self.len]
    }
}

/// Release clean mapping entries faulted in by the header and dependency
/// scans. The private file and its kernel cache remain available on demand.
pub fn discard_open_pages(document: &Blend<'_>) {
    #[cfg(not(target_os = "linux"))]
    let _ = document;
    #[cfg(target_os = "linux")]
    if let Some(source) = document.mapping()
        .and_then(|mapped| (mapped.as_ref() as &dyn Any).downcast_ref::<Source>())
        .filter(|source| source.len >= 64 << 20)
    {
        // SAFETY: this read-only MAP_SHARED mapping covers an unlinked,
        // immutable clone. Linux drops its PTEs, not the backing file bytes.
        let _ = unsafe { source.map.unchecked_advise(memmap2::UncheckedAdvice::DontNeed) };
    }
}

/// Smaller slices cost less to write than to splice.
#[cfg(target_os = "linux")]
const SPLICE_MIN: usize = 64 << 10;

/// Writes to a file. Slices of the document's mapped source are copied by the kernel, which
/// shares their extents where it can, so unchanged ranges are never faulted into this process.
pub struct SpliceFile<'a> {
    file: BufWriter<&'a mut File>,
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    source: Option<Arc<Source>>,
}

/// Whether [`SpliceFile`] shares the extents of `document`'s unchanged ranges with its source
/// instead of copying them, so that an uncompressed write of it costs almost nothing.
pub fn shares_extents(document: &Blend<'_>) -> bool {
    cfg!(target_os = "linux") && document.mapping().is_some()
}

impl<'a> SpliceFile<'a> {
    pub fn new(file: &'a mut File, document: &Blend<'_>) -> Self {
        let source = document.mapping().and_then(|mapping| {
            let mapping: Arc<dyn Any + Send + Sync> = mapping.clone();
            mapping.downcast::<Source>().ok()
        });
        // Coalesce scalar writes (including the compressed and linked writers).
        // Raw batches use writev below and keep their payload slices in place.
        #[cfg(target_os = "linux")]
        let capacity = SPLICE_MIN;
        #[cfg(not(target_os = "linux"))]
        let capacity = 128 * 1024;
        Self { file: BufWriter::with_capacity(capacity, file), source }
    }
}

#[cfg(target_os = "linux")]
fn splice(file: &mut File, source: &Source, from: u64, data: &[u8]) -> io::Result<()> {
    use std::io::Seek;
    const BLOCK: u64 = 4096;
    let mut done = 0;
    let mut end = data.len();
    // Reflink-capable filesystems require both ends of a shared extent to be
    // block-aligned. Keep partial edge blocks out of copy_file_range.
    if from % BLOCK == file.stream_position()? % BLOCK {
        done = ((BLOCK - from % BLOCK) % BLOCK) as usize;
        end -= ((from + data.len() as u64) % BLOCK) as usize;
        file.write_all(&data[..done])?;
    }
    let mut offset = from + done as u64;
    while done < end {
        // A null output offset advances the destination's position.
        match rustix::fs::copy_file_range(
            &source.file,
            Some(&mut offset),
            &*file,
            None,
            end - done,
        ) {
            Ok(copied) if copied > 0 => done += copied,
            // Another filesystem or an old kernel: write what is left from the mapping.
            _ => break,
        }
    }
    file.write_all(&data[done..])
}

impl Write for SpliceFile<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        #[cfg(target_os = "linux")]
        if data.len() >= SPLICE_MIN
            && let Some(source) = &self.source
            && let Some(offset) = source.offset_of(data)
        {
            self.file.flush()?;
            splice(self.file.get_mut(), source, offset, data)?;
            return Ok(data.len());
        }
        self.file.write(data)
    }

    fn write_vectored(&mut self, slices: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.file.flush()?;
        #[cfg(target_os = "linux")]
        if let Some(source) = &self.source {
            // Never pass an extent to writev that a scalar write would share.
            let start = slices.iter().take_while(|slice| slice.is_empty()).count();
            for (index, data) in slices[start..].iter().enumerate() {
                if data.len() >= SPLICE_MIN && let Some(offset) = source.offset_of(data) {
                    if index == 0 {
                        splice(self.file.get_mut(), source, offset, data)?;
                        return Ok(data.len());
                    }
                    return self.file.get_mut().write_vectored(&slices[start..start + index]);
                }
            }
        }
        self.file.get_mut().write_vectored(slices)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// The autosave being written behind the edits, and how an earlier one failed.
static WRITER: Mutex<(Option<JoinHandle<Result<(), String>>>, Option<String>)> =
    Mutex::new((None, None));

/// Wait until the write started by [`write_behind`] is on disk; a load calls this before it
/// reads. A failure is kept for [`settle`].
pub fn wait() {
    let mut writer = WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(pending) = writer.0.take()
        && let Err(error) =
            pending.join().unwrap_or_else(|_| Err("the autosave writer stopped".into()))
    {
        writer.1 = Some(error);
    }
}

/// [`wait`] and report a failed write once. A save and exit call this.
pub fn settle() -> Result<(), String> {
    wait();
    let failed = WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).1.take();
    failed.map_or(Ok(()), Err)
}

/// Run one file write on its own thread, after the previous one; the previous one's failure
/// is returned. `write` must own a snapshot of what it writes.
pub fn write_behind(
    write: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let previous = settle();
    let writer = std::thread::Builder::new()
        .name("ba-autosave".into())
        .spawn(write)
        .map_err(|error| error.to_string())?;
    WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).0 = Some(writer);
    previous
}

/// `path` with `version` appended: `shot.blend1`.
fn numbered(path: &Path, version: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(version.to_string());
    PathBuf::from(name)
}

/// Blender's `do_history`: `.blend1` becomes `.blend2` and so on, then the file `.blend1`.
fn rotate_versions(path: &Path, versions: u32) -> io::Result<()> {
    let mut version = versions.min(99);
    if version == 0 {
        return Ok(());
    }
    while version > 1 {
        let older = numbered(path, version - 1);
        if older.is_file() {
            std::fs::rename(older, numbered(path, version))?;
        }
        version -= 1;
    }
    // A folder in the way fails the rename of the new file, and stays where it is.
    if path.is_file() {
        std::fs::rename(path, numbered(path, version))?;
    }
    Ok(())
}

/// Write `path` through a temporary file beside it, keep `versions` numbered backups of what
/// was there, and rename the new file into place. As Blender, nothing is fsynced. `document` is
/// what is being written, so its unchanged ranges can share extents with its source.
pub fn replace_file<E: From<io::Error>>(
    path: &Path,
    document: &Blend<'_>,
    versions: u32,
    write: impl FnOnce(&mut SpliceFile<'_>) -> Result<(), E>,
) -> Result<u64, E> {
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut builder = tempfile::Builder::new();
    // As any saved file: readable to whom the umask allows, not owner-only.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let mut pending = builder.tempfile_in(folder)?;
    let mut out = SpliceFile::new(pending.as_file_mut(), document);
    write(&mut out)?;
    out.flush()?;
    drop(out);
    let len = pending.as_file().metadata()?.len();
    rotate_versions(path, versions)?;
    pending.persist(path).map_err(|e| E::from(e.error))?;
    Ok(len)
}
