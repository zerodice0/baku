//! Win32 loads USER32 as a dependency of the Blender DLL before Rust main.
//! A service's session-0 window station is not available to a lowbox. Give
//! the renderer a private, noninteractive station instead of changing access
//! to the service's station or any interactive desktop.
use super::{Sid, auth, check, f, last, sec, thr, wide_str};
use anyhow::{Result, ensure};
use std::{ffi::c_void, mem::size_of, ptr, sync::Mutex};
use windows_sys::Win32::System::StationsAndDesktops as ui;

const CWF_CREATE_ONLY: u32 = 1;
const DESKTOP: &str = "Render";
// USER32 needs the station's attributes and atom table, and object I/O
// on its own desktop. Neither the clipboard nor screen, desktop switching,
// hook installation or access-control changes are part of these grants.
const STATION_ACCESS: u32 = 0x0002_0022; // READ_CONTROL | WINSTA_READATTRIBUTES | WINSTA_ACCESSGLOBALATOMS
const DESKTOP_ACCESS: u32 = ui::DESKTOP_READOBJECTS | ui::DESKTOP_WRITEOBJECTS;

fn station_name(app: &Sid) -> String {
    format!("BakuFarm-{}", app.text())
}

// SetProcessWindowStation is process-wide. Only the dedicated broker
// performs this operation, before any sandbox process is created.
static CREATE: Mutex<()> = Mutex::new(());

pub(super) struct Desktop {
    station: ui::HWINSTA,
    desktop: ui::HDESK,
    pub(super) path: Vec<u16>,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: disjoint handles owned by this guard; neither was
        // inherited by the renderer. User objects require their own close.
        unsafe {
            if !self.desktop.is_null() {
                ui::CloseDesktop(self.desktop);
            }
            if !self.station.is_null() {
                ui::CloseWindowStation(self.station);
            }
        }
    }
}

impl Desktop {
    pub(super) fn create(user: &Sid, app: &Sid) -> Result<Self> {
        let name = station_name(app);
        let mut guard = Self {
            station: ptr::null_mut(),
            desktop: ptr::null_mut(),
            path: wide_str(&format!("{name}\\{DESKTOP}")),
        };
        let station = wide_str(&name);
        let desktop = wide_str(DESKTOP);
        let station_acl = Descriptor::new(user, app, STATION_ACCESS)?;
        let desktop_acl = Descriptor::new(user, app, DESKTOP_ACCESS)?;
        let _lock = CREATE.lock().unwrap();
        // SAFETY: handles to the broker defaults are borrowed and never
        // modified or closed. Both names and the ACL outlive the calls.
        unsafe {
            let previous = ui::GetProcessWindowStation();
            let thread = ui::GetThreadDesktop(thr::GetCurrentThreadId());
            ensure!(
                !previous.is_null() && !thread.is_null(),
                "missing launcher station"
            );
            guard.station = ui::CreateWindowStationW(
                station.as_ptr(),
                CWF_CREATE_ONLY,
                f::GENERIC_ALL,
                &station_acl.attributes(),
            );
            if guard.station.is_null() {
                return Err(last("create private window station"));
            }
            check(
                ui::SetProcessWindowStation(guard.station),
                "select private window station",
            )?;
            guard.desktop = ui::CreateDesktopW(
                desktop.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                f::GENERIC_ALL,
                &desktop_acl.attributes(),
            );
            let err = guard
                .desktop
                .is_null()
                .then(|| last("create private desktop"));
            // Restore both defaults on every path before launching, even
            // if CreateDesktopW failed. Neither object is ever made visible.
            check(
                ui::SetProcessWindowStation(previous),
                "restore broker station",
            )?;
            check(ui::SetThreadDesktop(thread), "restore broker desktop")?;
            if let Some(err) = err {
                return Err(err);
            }
        }
        Ok(guard)
    }
}

struct Descriptor(sec::PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(user: &Sid, app: &Sid, rights: u32) -> Result<Self> {
        let sddl = wide_str(&format!(
            "D:P(A;;GA;;;{})(A;;0x{rights:08x};;;{})",
            user.text(),
            app.text()
        ));
        let mut ptr = ptr::null_mut();
        // SAFETY: the string contains two OS-derived SIDs and is terminated.
        check(
            unsafe {
                auth::ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    auth::SDDL_REVISION_1,
                    &mut ptr,
                    ptr::null_mut(),
                )
            },
            "build private desktop ACL",
        )?;
        Ok(Self(ptr))
    }

    fn attributes(&self) -> sec::SECURITY_ATTRIBUTES {
        sec::SECURITY_ATTRIBUTES {
            nLength: size_of::<sec::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the security descriptor was returned by the SDDL API.
        unsafe {
            f::LocalFree(self.0);
        }
    }
}

fn object_name(object: f::HANDLE) -> Result<String> {
    let mut buf = [0u16; 256];
    let mut required = 0;
    // SAFETY: the current process's station and desktop are live. Capacity
    // for GetUserObjectInformationW is measured in bytes.
    check(
        unsafe {
            ui::GetUserObjectInformationW(
                object,
                ui::UOI_NAME,
                buf.as_mut_ptr().cast::<c_void>(),
                size_of::<[u16; 256]>() as u32,
                &mut required,
            )
        },
        "read private user object name",
    )?;
    let n = buf.iter().position(|&x| x == 0).unwrap_or(buf.len());
    Ok(String::from_utf16(&buf[..n])?)
}

pub(super) fn verify(app: &Sid) -> Result<()> {
    // SAFETY: these borrowed handles refer to the current process/thread.
    let (station, desktop) = unsafe {
        (
            ui::GetProcessWindowStation(),
            ui::GetThreadDesktop(thr::GetCurrentThreadId()),
        )
    };
    ensure!(
        object_name(station)? == station_name(app) && object_name(desktop)? == DESKTOP,
        "unexpected render window station or desktop"
    );
    Ok(())
}
