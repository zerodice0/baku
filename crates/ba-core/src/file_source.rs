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
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    file: File,
    len: usize,
}

impl Source {
    /// Clone `path` into an unnamed file beside it and map the clone. `None` where the
    /// filesystem cannot clone or the folder cannot be written; the caller then reads the file.
    #[cfg(target_os = "linux")]
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        use std::os::unix::fs::OpenOptionsExt;
        let original = File::open(path)?;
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
        if rustix::fs::ioctl_ficlone(&file, &original).is_err() {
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

    #[cfg(not(target_os = "linux"))]
    pub fn open(_path: &Path) -> io::Result<Option<Self>> {
        Ok(None)
    }

    /// Transfer ownership of the immutable mapping to another file decoder.
    /// The view's length can be shorter than the mapping after `truncate`.
    pub fn into_mapping(self) -> (memmap2::Mmap, usize) {
        (self.map, self.len)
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

impl std::ops::Deref for Source {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.map[..self.len]
    }
}

/// Smaller slices cost less to write than to splice.
#[cfg(target_os = "linux")]
const SPLICE_MIN: usize = 64 << 10;

/// Writes to a file. Slices of the document's mapped source are copied by the kernel, which
/// shares their extents where it can, so unchanged ranges are never faulted into this process.
pub struct SpliceFile<'a> {
    file: &'a mut File,
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    source: Option<Arc<Source>>,
}

impl<'a> SpliceFile<'a> {
    pub fn new(file: &'a mut File, document: &Blend<'_>) -> Self {
        let source = document.mapping().and_then(|mapping| {
            let mapping: Arc<dyn Any + Send + Sync> = mapping.clone();
            mapping.downcast::<Source>().ok()
        });
        Self { file, source }
    }
}

#[cfg(target_os = "linux")]
fn splice(file: &mut File, source: &Source, from: u64, data: &[u8]) -> io::Result<()> {
    use std::io::Seek;
    const BLOCK: u64 = 4096;
    let mut done = 0;
    // Extents are shared only between equally aligned offsets.
    if from % BLOCK == file.stream_position()? % BLOCK {
        done = ((BLOCK - from % BLOCK) % BLOCK) as usize;
        file.write_all(&data[..done])?;
    }
    let mut offset = from + done as u64;
    while done < data.len() {
        // A null output offset advances the destination's position.
        match rustix::fs::copy_file_range(
            &source.file,
            Some(&mut offset),
            &*file,
            None,
            data.len() - done,
        ) {
            Ok(copied) if copied > 0 => done += copied,
            // Another filesystem or an old kernel: write what is left from the mapping.
            _ => return file.write_all(&data[done..]),
        }
    }
    Ok(())
}

impl Write for SpliceFile<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        #[cfg(target_os = "linux")]
        if data.len() >= SPLICE_MIN
            && let Some(source) = &self.source
            && let Some(offset) = source.offset_of(data)
        {
            splice(self.file, source, offset, data)?;
            return Ok(data.len());
        }
        self.file.write(data)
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
    write: impl FnOnce(&mut BufWriter<SpliceFile<'_>>) -> Result<(), E>,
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
    // Structural overlays emit many small headers and medium payloads.
    // Combine them rather than writing each mesh array separately.
    let mut out = BufWriter::with_capacity(128 * 1024, SpliceFile::new(pending.as_file_mut(), document));
    write(&mut out)?;
    out.flush()?;
    drop(out);
    let len = pending.as_file().metadata()?.len();
    rotate_versions(path, versions)?;
    pending.persist(path).map_err(|e| E::from(e.error))?;
    Ok(len)
}
