use openusd::{
    ar::{self, Resolver},
    sdf, usd, usdz,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{self, Cursor},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
};

// The resolver's paths are identifiers, never filesystem paths. The host alone
// resolves links, applies its access policy, and reads resources.
const ROOT: &str = "/baku-usd/";
const MAX_ASSET_BYTES: usize = 1 << 30;
const MAX_LAYERS_AND_ASSETS: usize = 4096;
static NEXT_RESOLVER: AtomicU64 = AtomicU64::new(1);

type ReadResult = Result<Vec<u8>, String>;
type Request = (String, mpsc::Sender<ReadResult>);

struct Assets {
    id: u64,
    root: String,
    directory: Option<PathBuf>,
    package: bool,
    request: mpsc::Sender<Request>,
    bytes: RefCell<HashMap<String, Result<ar::SharedBuffer, String>>>,
    total: RefCell<usize>,
}

fn package(bytes: &ar::SharedBuffer) -> Result<(), String> {
    let mut archive = usdz::Archive::from_bytes(ar::AssetBuffer::Shared(bytes.clone()))
        .map_err(|e| e.to_string())?;
    let names = archive.entry_names().map_err(|e| e.to_string())?;
    if archive.root_entry().map_err(|e| e.to_string())?.is_none()
        || names.len() > MAX_LAYERS_AND_ASSETS
    {
        return Err("invalid USDZ root layer or too many package entries".into());
    }
    for name in names {
        if name.contains(['\\', ':', '[', ']'])
            || name.split('/').any(|part| matches!(part, "" | "." | ".."))
        {
            return Err(format!("invalid USDZ entry '{name}'"));
        }
        let entry = archive.entry(&name).map_err(|e| e.to_string())?;
        let offset = (entry.as_ptr() as usize).checked_sub(bytes.as_ptr() as usize);
        if !offset.is_some_and(|offset| offset % 64 == 0 && offset <= bytes.len()) {
            return Err(format!("USDZ entry '{name}' is not 64-byte aligned"));
        }
        archive.verify(&name).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Assets {
    fn fetch(&self, path: &str) -> Result<ar::SharedBuffer, String> {
        if let Some(value) = self.bytes.borrow().get(path) {
            return value.clone();
        }
        let relative = path
            .strip_prefix(ROOT)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| format!("'{path}' is outside the USD asset directory"))?;
        if self.package && path != self.root {
            return Err(format!("'{relative}' is not in the USDZ package"));
        }
        if self.bytes.borrow().len() >= MAX_LAYERS_AND_ASSETS {
            return Err("USD references too many assets".into());
        }
        let (tx, rx) = mpsc::channel();
        self.request
            .send((relative.to_owned(), tx))
            .map_err(|_| "USD file host disconnected")?;
        let value = rx
            .recv()
            .map_err(|_| "USD file host disconnected")?
            .and_then(|bytes| {
                let mut total = self.total.borrow_mut();
                *total = total
                    .checked_add(bytes.len())
                    .filter(|&sum| sum <= MAX_ASSET_BYTES)
                    .ok_or("USD assets exceed the input size limit")?;
                let bytes = ar::SharedBuffer::new(bytes);
                if bytes.starts_with(b"PK\x03\x04") {
                    package(&bytes)?;
                }
                Ok(bytes)
            });
        self.bytes
            .borrow_mut()
            .insert(path.to_owned(), value.clone());
        value
    }
}

impl Resolver for Assets {
    fn create_identifier(&self, asset_path: &str, anchor: Option<&ar::ResolvedPath>) -> String {
        if asset_path.contains(['\\', ':', '\0']) {
            return String::new();
        }
        let (base, relative) = if let Some(relative) = asset_path.strip_prefix(ROOT) {
            ("", relative)
        } else if asset_path.starts_with('/') {
            let Some(relative) = self
                .directory
                .as_deref()
                .and_then(|root| Path::new(asset_path).strip_prefix(root).ok())
                .and_then(Path::to_str)
            else {
                return String::new();
            };
            ("", relative)
        } else {
            let base = anchor
                .and_then(|path| path.parent())
                .and_then(Path::to_str)
                .and_then(|path| path.strip_prefix(ROOT.trim_end_matches('/')))
                .unwrap_or_default()
                .trim_start_matches('/');
            (base, asset_path)
        };
        let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
        for part in relative.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return String::new();
                    }
                }
                part => parts.push(part),
            }
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("{ROOT}{}", parts.join("/"))
        }
    }

    fn resolve(&self, asset_path: &str) -> Option<ar::ResolvedPath> {
        if let Some((outer, inner)) = ar::split_package_relative_path_outer(asset_path) {
            let outer = self.resolve(&outer)?;
            let outer = outer.to_str()?;
            return usdz::package_contains(self, outer, &inner)
                .then(|| ar::ResolvedPath::new(ar::join_package_relative_path(outer, &inner)));
        }
        let identifier = self.create_identifier(asset_path, None);
        self.fetch(&identifier).ok()?;
        Some(ar::ResolvedPath::new(identifier))
    }

    fn resolve_for_new_asset(&self, _: &str) -> Option<ar::ResolvedPath> {
        None
    }

    fn open_asset(&self, path: &ar::ResolvedPath) -> io::Result<Box<dyn ar::Asset>> {
        let name = path
            .to_str()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let bytes = if let Some((outer, inner)) = ar::split_package_relative_path_outer(name) {
            let entry = usdz::package_entry(self, &outer, &inner)
                .map_err(io::Error::other)?
                .into_shared();
            if entry.starts_with(b"PK\x03\x04") {
                package(&entry).map_err(io::Error::other)?;
            }
            entry
        } else {
            self.fetch(name).map_err(io::Error::other)?
        };
        Ok(Box::new(Cursor::new(ar::AssetBuffer::Shared(bytes))))
    }

    fn modification_timestamp(
        &self,
        _: &str,
        _: &ar::ResolvedPath,
    ) -> Option<std::time::SystemTime> {
        None
    }

    fn identity(&self) -> String {
        format!("{}#{}", self.root, self.id)
    }

    fn cache_id(&self) -> Option<u64> {
        Some(self.id)
    }
}

/// Open a composed USD stage while keeping all external reads on the caller's host.
pub fn with_stage<T: Send>(
    bytes: impl Into<ar::AssetBuffer>,
    origin: &Path,
    load: &impl Fn(&str) -> ReadResult,
    sample: impl FnOnce(&usd::Stage, &sdf::LayerRegistry) -> Result<T, String> + Send,
) -> Result<T, String> {
    let bytes = bytes.into().into_shared();
    if bytes.len() > MAX_ASSET_BYTES {
        return Err("USD input exceeds the size limit".into());
    }
    let is_package = bytes.starts_with(b"PK\x03\x04");
    let ext = if is_package {
        package(&bytes)?;
        "usdz"
    } else if bytes.starts_with(b"PXR-USDC") {
        "usdc"
    } else if bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .is_some_and(|i| bytes[i..].starts_with(b"#usda"))
    {
        "usda"
    } else {
        return Err("unrecognized USD header; expected USDA, PXR-USDC, or USDZ".into());
    };
    let name = origin
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.contains(['/', '\\', ':', '[', ']']))
        .unwrap_or("stage");
    let directory = origin
        .parent()
        .filter(|path| path.is_absolute())
        .map(Path::to_owned);
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    let named_format = extension.to_ascii_lowercase();
    if matches!(named_format.as_str(), "usda" | "usdc" | "usdz") && named_format != ext {
        return Err(format!("the file is {ext}, not .{extension}"));
    }
    let root = if extension.eq_ignore_ascii_case(ext)
        || extension.eq_ignore_ascii_case("usd") && !is_package
    {
        format!("{ROOT}{name}")
    } else {
        format!("{ROOT}{name}.{ext}")
    };
    // USD's resolver is 'static; keep borrowing the command's file host only
    // on the caller thread, and move the short-lived stage to a scoped worker.
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let worker = scope.spawn(move || {
            let _scope = ar::CacheScope::begin();
            let total = bytes.len();
            let registry = sdf::LayerRegistry::new(Box::new(Assets {
                id: NEXT_RESOLVER.fetch_add(1, Ordering::Relaxed),
                root: root.clone(),
                directory,
                package: is_package,
                request: tx,
                bytes: RefCell::new(HashMap::from([(root.clone(), Ok(bytes))])),
                total: RefCell::new(total),
            }));
            let stage = usd::Stage::builder()
                .registry(registry.clone())
                .open(&root)
                .map_err(|e| format!("USD layer: {e}"))?;
            sample(&stage, &registry)
        });
        for (relative, reply) in rx {
            let _ = reply.send(load(&relative));
        }
        worker
            .join()
            .map_err(|_| "USD decoder rejected the input unexpectedly")?
    })
}
