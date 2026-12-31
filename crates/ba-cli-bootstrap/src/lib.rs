//! Statically linked into Blood `ba` only; `ba-daemon` links the engine directly.

use libloading::Library;
use std::{io::{self, Write}, path::Path, sync::LazyLock};

const VERSION: &str = concat!(
    "ba ", env!("BA_BUILD_VERSION"), " (", env!("BA_BUILD_COMMIT"), " ", env!("BA_BUILD_DATE"), ")\n",
);
// The CLI still needs to interpret these arguments locally.
const NOT_HANDLED: i32 = -2;

struct IrohSymbol {
    _address: *const (),
}

// SAFETY: the table holds immutable function addresses; it never dereferences them.
unsafe impl Sync for IrohSymbol {}

macro_rules! retain_iroh_abi {
    ($($symbol:ident),+ $(,)?) => {
        // Keep archive relocations for the C ABI that Blood references directly.
        #[used]
        static IROH_ABI: &[IrohSymbol] = &[
            $(IrohSymbol { _address: ba_iroh::$symbol as *const () }),+
        ];
    };
}

retain_iroh_abi!(
    ba_iroh_bind,
    ba_iroh_peer_id,
    ba_iroh_addr,
    ba_iroh_connect,
    ba_iroh_accept,
    ba_iroh_conn_info,
    ba_iroh_open_stream,
    ba_iroh_accept_stream,
    ba_iroh_read,
    ba_iroh_write,
    ba_iroh_close,
    ba_iroh_shutdown,
    ba_iroh_last_error,
);

#[unsafe(no_mangle)]
pub extern "C" fn ba_cli_bootstrap() -> i32 {
    // Blood already ignores SIGPIPE. Rust's stdout also treats a broken pipe as success.
    let mut args = std::env::args_os().skip(1);
    let (Some(first), second) = (args.next(), args.next()) else { return NOT_HANDLED };
    if second.is_none() && (first == "--version" || first == "-V" || first == "version") {
        let _ = io::stdout().lock().write_all(VERSION.as_bytes());
        return 0;
    }
    #[cfg(unix)]
    {
        let argv = std::iter::once(first).chain(second).chain(args)
            .map(|s| s.into_string()).collect::<Result<Vec<_>, _>>();
        if let Ok(argv) = argv {
            return ba_protocol::resident::run_client(&argv, env!("BA_BUILD_COMMIT"), true)
                .unwrap_or(NOT_HANDLED);
        }
    }
    NOT_HANDLED
}

macro_rules! engine_abi {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $result:ty)?;)*) => {
        struct Engine {
            _library: Library,
            $($name: unsafe extern "C" fn($($ty),*) $(-> $result)?,)*
        }

        impl Engine {
            fn new(path: &Path) -> Result<Self, String> {
                // SAFETY: absolute path in the installation; the engine has the same
                // C ABI as these declarations. Keep the handle for the process lifetime.
                unsafe {
                    let library = Library::new(path).map_err(|err| err.to_string())?;
                    let engine = Self {
                        $($name: *library.get(concat!(stringify!($name), "\0").as_bytes())
                            .map_err(|err| err.to_string())?,)*
                        _library: library,
                    };
                    // ba_bridge.RT_VERSION takes an empty payload and fills the TLS output.
                    if (engine.ba_eng_runtime)(1, std::ptr::null(), 0) != 0 {
                        return Err("cannot read engine build identity".into());
                    }
                    let mut version = [0; VERSION.len()];
                    if (engine.ba_eng_out_len)() != version.len() as u64
                        || (engine.ba_eng_out_copy)(version.as_mut_ptr(), version.len()) != version.len() as u64
                        || version != VERSION.as_bytes()
                    {
                        return Err(format!("engine build does not match {}", VERSION.trim_end()));
                    }
                    Ok(engine)
                }
            }
        }

        $(#[unsafe(no_mangle)]
        unsafe extern "C" fn $name($($arg: $ty),*) $(-> $result)? {
            // SAFETY: identical arguments and preconditions to the engine entrypoint.
            unsafe { (engine().$name)($($arg),*) }
        })*
    };
}

engine_abi! {
    fn ba_eng_out_len() -> u64;
    fn ba_eng_out_copy(dst: *mut u8, len: usize) -> u64;
    fn ba_eng_err_len() -> u64;
    fn ba_eng_err_copy(dst: *mut u8, len: usize) -> u64;
    fn ba_eng_new(opts: *const u8, len: usize) -> u64;
    fn ba_eng_free(eng: u64);
    fn ba_eng_exec_cmd(eng: u64, req: *const u8, len: usize, cancel: u64) -> i32;
    fn ba_eng_exec_job(eng: u64, job: *const u8, len: usize, cancel: u64, progress: u64, ctx: u64) -> i32;
    fn ba_eng_exec_bku1(eng: u64, op: u8, id: u32, body: *const u8, len: usize, cancel: u64) -> i32;
    fn ba_eng_exec_bku2(eng: u64, kind: u32, body: *const u8, len: usize) -> i32;
    fn ba_eng_observe(eng: u64, read: *const u8, len: usize, revision: u64, cancel: u64) -> i32;
    fn ba_eng_run_blood(eng: u64, plugin: *const u8, len: usize) -> i32;
    fn ba_eng_tick(eng: u64) -> i32;
    fn ba_eng_checkpoint(eng: u64, op: u32, args: *const u8, len: usize) -> i32;
    fn ba_eng_install_hooks(job: u64, render: u64, ctx: u64);
    fn ba_eng_cancel_render(stop_all: u32);
    fn ba_eng_proto(op: u32, payload: *const u8, len: usize) -> i32;
    fn ba_eng_runtime(op: u32, payload: *const u8, len: usize) -> i32;
    fn ba_eng_render_worker() -> i32;
    fn ba_cli_dispatch(op: u32, globals: *const u8, globals_len: usize, args: *const u8, args_len: usize) -> i32;
}

fn engine() -> &'static Engine {
    static ENGINE: LazyLock<Engine> = LazyLock::new(|| load_engine().unwrap_or_else(|err| {
        let _ = writeln!(io::stderr().lock(), "ba: {err}");
        std::process::exit(1);
    }));
    &ENGINE
}

#[cfg(unix)]
use ba_protocol::resident::{HOST_LIBRARY, host_library_candidates};

#[cfg(windows)]
const HOST_LIBRARY: &str = "ba_ffi.dll";

#[cfg(windows)]
fn host_library_candidates(exe: &Path) -> impl Iterator<Item = std::path::PathBuf> + '_ {
    exe.parent().into_iter().flat_map(|dir| {
        ["../lib", "lib", ""].into_iter().map(move |subdir| dir.join(subdir).join(HOST_LIBRARY))
    })
}

fn load_engine() -> Result<Engine, String> {
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize())
        .map_err(|err| format!("cannot locate {HOST_LIBRARY}: {err}"))?;
    let mut tried = Vec::new();
    for path in host_library_candidates(&exe) {
        match path.metadata() {
            Ok(meta) if meta.is_file() => return Engine::new(&path)
                .map_err(|err| format!("cannot load {}: {err}", path.display())),
            Ok(_) => (),
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => (),
            Err(err) => return Err(format!("cannot inspect {}: {err}", path.display())),
        }
        tried.push(path);
    }
    let mut message = format!("cannot find {HOST_LIBRARY}; searched:");
    for path in tried {
        use std::fmt::Write as _;
        let _ = write!(message, "\n  {}", path.display());
    }
    Err(message)
}
