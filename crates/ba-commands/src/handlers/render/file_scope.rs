use super::{CommandError, Path, PathBuf, io_err};
use crate::native_script_ops::fs::Jail;
use std::{cell::{Cell, RefCell}, sync::{Arc, Mutex}};

thread_local! {
    static JAIL: RefCell<Option<Arc<Jail>>> = const { RefCell::new(None) };
    static PREVIEW_INPUTS: Cell<bool> = const { Cell::new(false) };
    static READ_SCOPE: RefCell<Option<ReadScope>> = const { RefCell::new(None) };
    static SAMPLE_ONLY: Cell<bool> = const { Cell::new(false) };
}

struct FileScope(Option<Arc<Jail>>);

impl Drop for FileScope {
    fn drop(&mut self) {
        JAIL.replace(self.0.take());
    }
}

pub(crate) fn confined_inputs() -> bool {
    PREVIEW_INPUTS.get()
}

pub(crate) fn suppress_file_outputs() -> bool {
    SAMPLE_ONLY.get() || confined_inputs()
}

pub(crate) fn with_sample_only<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { SAMPLE_ONLY.set(self.0); }
    }
    let _restore = Restore(SAMPLE_ONLY.replace(true));
    run()
}

pub(crate) fn with_confined_inputs<T>(
    jail: Arc<Jail>,
    run: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    with_read_scope(jail,true,|| {
        let outcome = run();
        if let Some(message) = input_denial() { return Err(anyhow::Error::msg(message)); }
        outcome
    })
}

struct ReadScope {
    resolve: ba_core::blend_bridge::ExternalReadResolver,
    denied: Arc<Mutex<Option<String>>>,
}

pub(super) fn with_read_scope<T>(jail: Arc<Jail>, preview: bool, run: impl FnOnce() -> T) -> T {
    struct Reset(Option<ReadScope>,bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            READ_SCOPE.replace(self.0.take());
            PREVIEW_INPUTS.set(self.1);
        }
    }
    let _files = FileScope(JAIL.replace(Some(Arc::clone(&jail))));
    let denied = Arc::new(Mutex::new(None::<String>));
    let report = Arc::clone(&denied);
    let resolve: ba_core::blend_bridge::ExternalReadResolver = Arc::new(move |path: &Path| {
        let absolute;
        let path = if path.is_absolute() { path } else {
            absolute = std::env::current_dir()?.join(path);
            &absolute
        };
        let name = path.to_str().ok_or_else(|| std::io::Error::new(
            std::io::ErrorKind::InvalidInput, "render input path is not UTF-8"
        ))?;
        jail.resolve("read", name, false).map_err(|message| {
            let mut first = report.lock().unwrap_or_else(|e| e.into_inner());
            first.get_or_insert_with(|| message.clone());
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, message)
        })
    });
    let _reset = Reset(READ_SCOPE.replace(Some(ReadScope { resolve:Arc::clone(&resolve),denied })),PREVIEW_INPUTS.replace(preview));
    ba_core::blend_bridge::with_external_read_resolver(resolve,run)
}

fn input_denial() -> Option<String> {
    READ_SCOPE.with_borrow(|scope| scope.as_ref()?.denied.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

pub(super) fn check_input_denial() -> Result<(),CommandError> {
    input_denial().map_or(Ok(()),|message| Err(io_err(message,"Render inputs must be within the script project's readable paths.")))
}

pub(crate) fn jailed() -> bool {
    JAIL.with(|jail| jail.borrow().is_some())
}

pub(crate) fn approved_input(path: PathBuf) -> Result<PathBuf, String> {
    if let Some(result) = READ_SCOPE.with_borrow(|scope| scope.as_ref().map(|scope| (scope.resolve)(&path))) {
        return result.map_err(|error| error.to_string());
    }
    JAIL.with(|jail| match jail.borrow().as_deref() {
        Some(jail) => jail.resolve("read", &path.to_string_lossy(), false),
        None => Ok(path),
    })
}

pub(crate) fn approved_output(path: PathBuf) -> Result<PathBuf, String> {
    if let Some(message) = input_denial() { return Err(message); }
    JAIL.with(|jail| match jail.borrow().as_deref() {
        Some(jail) => jail.destination("render", &path.to_string_lossy()).map_err(|error| error.message),
        None => Ok(path),
    })
}
