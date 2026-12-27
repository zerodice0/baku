#[cfg(not(target_os="linux"))]
use super::ShimError;
use super::{Rna, io};
use std::path::Path;

#[cfg(target_os="linux")]
pub(super) fn move_to_trash(path: &Path) -> Rna<()> {
    let kde = std::env::var("ORIGINAL_XDG_CURRENT_DESKTOP").or_else(|_|std::env::var("XDG_CURRENT_DESKTOP"))
        .is_ok_and(|s|s.split(':').any(|d|d.eq_ignore_ascii_case("KDE")))
        || std::env::var("XDG_SESSION_DESKTOP").is_ok_and(|s|s.eq_ignore_ascii_case("KDE"));
    if kde {
        for command in ["kioclient6","kioclient5","kioclient"] {
            match std::process::Command::new(command).arg("move").arg(path).arg("trash:/").output() {
                Ok(result) => return status(result),
                Err(error) if error.kind()==std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io(error)),
            }
        }
    }
    status(std::process::Command::new("gio").args(["trash","--"]).arg(path).output().map_err(io)?)
}

#[cfg(target_os="linux")]
fn status(result: std::process::Output) -> Rna<()> {
    if result.status.success() { return Ok(()); }
    let detail = String::from_utf8_lossy(&result.stderr);
    Err(io(format!("{}: {}",result.status,detail.trim())))
}

#[cfg(target_os="macos")]
pub(super) fn move_to_trash(path: &Path) -> Rna<()> {
    use std::{ffi::{CString, c_char, c_void}, os::unix::ffi::OsStrExt, ptr::null_mut};
    type Object = *mut c_void;
    type Selector = *const c_void;
    #[link(name="Foundation",kind="framework")]
    unsafe extern "C" {}
    #[link(name="objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Object;
        fn sel_registerName(name: *const c_char) -> Selector;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> *mut c_void;
        fn objc_autoreleasePoolPop(pool: *mut c_void);
    }
    let path = CString::new(path.as_os_str().as_bytes()).map_err(io)?;
    // SAFETY: Each function signature matches the Objective-C selector used at that call.
    // Foundation's autoreleased URL and manager are kept on this thread until the pool is popped.
    let success = unsafe {
        let pool = objc_autoreleasePoolPush();
        let manager: unsafe extern "C" fn(Object,Selector)->Object = std::mem::transmute(objc_msgSend as *const ());
        let url: unsafe extern "C" fn(Object,Selector,*const c_char,u8,Object)->Object = std::mem::transmute(objc_msgSend as *const ());
        let trash: unsafe extern "C" fn(Object,Selector,Object,*mut Object,*mut Object)->u8 = std::mem::transmute(objc_msgSend as *const ());
        let manager = manager(objc_getClass(c"NSFileManager".as_ptr()),sel_registerName(c"defaultManager".as_ptr()));
        let url = url(objc_getClass(c"NSURL".as_ptr()),sel_registerName(c"fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:".as_ptr()),path.as_ptr(),0,null_mut());
        let success = !manager.is_null() && !url.is_null() && trash(manager,sel_registerName(c"trashItemAtURL:resultingItemURL:error:".as_ptr()),url,null_mut(),null_mut()) != 0;
        objc_autoreleasePoolPop(pool);
        success
    };
    if success { Ok(()) } else { Err(ShimError::value("Finder could not move the item to Trash")) }
}

#[cfg(windows)]
pub(super) fn move_to_trash(path: &Path) -> Rna<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{Win32::{System::Com::{CLSCTX_INPROC_SERVER,COINIT_APARTMENTTHREADED,COINIT_DISABLE_OLE1DDE,CoCreateInstance,CoInitializeEx,CoUninitialize},UI::Shell::{FOF_ALLOWUNDO,FOF_NOERRORUI,FOF_SILENT,FOFX_EARLYFAILURE,FOFX_RECYCLEONDELETE,FileOperation,IFileOperation,IShellItem,SHCreateItemFromParsingName}},core::PCWSTR};
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize() }; } }
    let mut path = path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    const VERBATIM: [u16;4] = [92,92,63,92];
    const UNC: [u16;4] = [85,78,67,92];
    if path.starts_with(&VERBATIM) {
        let start = if path[4..].starts_with(&UNC) { path[6] = 92; 6 } else { 4 };
        path.drain(..start);
    }
    // SAFETY: COM is initialized and released on the same thread, after the Shell objects.
    unsafe {
        CoInitializeEx(None,COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok().map_err(io)?;
        let _apartment = Apartment;
        let operation: IFileOperation = CoCreateInstance(&FileOperation,None,CLSCTX_INPROC_SERVER).map_err(io)?;
        operation.SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_SILENT | FOF_NOERRORUI | FOFX_EARLYFAILURE).map_err(io)?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()),None).map_err(io)?;
        operation.DeleteItem(&item,None).map_err(io)?;
        operation.PerformOperations().map_err(io)?;
        if operation.GetAnyOperationsAborted().map_err(io)?.as_bool() {
            return Err(ShimError::value("Windows could not move the item to the Recycle Bin"));
        }
    }
    Ok(())
}

#[cfg(not(any(target_os="linux",target_os="macos",windows)))]
pub(super) fn move_to_trash(_: &Path) -> Rna<()> {
    Err(ShimError::unsupported("desktop trash is unavailable on this operating system"))
}
