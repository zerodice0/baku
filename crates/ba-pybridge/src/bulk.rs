//! Anonymous sideband storage for large BAP1 byte values. Each direction owns
//! one half, reused only after its peer has consumed the frame.
use std::{fs::File, io, sync::Arc};

pub(crate) const MIN: usize = 64 * 1024;

#[derive(Clone)]
pub(crate) struct Bulk {
    _file: Arc<File>,
    pub(crate) size: usize,
}

impl Bulk {
    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub fn new(heap:u64)->io::Result<Self> {
        use std::os::fd::{AsRawFd,FromRawFd};
        let size=(heap/16).min(32*1024*1024) as usize;
        let fd=unsafe{libc::memfd_create(c"bap1-columns".as_ptr(),libc::MFD_CLOEXEC|libc::MFD_ALLOW_SEALING)};
        if fd<0{return Err(io::Error::last_os_error());}
        let file=unsafe{File::from_raw_fd(fd)};
        file.set_len((size*2) as u64)?;
        if unsafe{libc::fcntl(file.as_raw_fd(),libc::F_ADD_SEALS,libc::F_SEAL_GROW|libc::F_SEAL_SHRINK|libc::F_SEAL_SEAL)}<0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self{_file:Arc::new(file),size})
    }

    #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
    pub fn fd(&self)->std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self._file.as_raw_fd()
    }

    pub fn write(&self,offset:usize,data:&[u8])->io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            return self._file.write_all_at(data,offset as u64);
        }
        #[cfg(not(unix))]
        Err(io::Error::new(io::ErrorKind::Unsupported,"no Python shared storage"))
    }

    pub fn read(&self,offset:usize,len:usize)->io::Result<Vec<u8>> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut data=vec![0;len];
            self._file.read_exact_at(&mut data,(self.size+offset) as u64)?;
            return Ok(data);
        }
        #[cfg(not(unix))]
        Err(io::Error::new(io::ErrorKind::Unsupported,"no Python shared storage"))
    }
}
