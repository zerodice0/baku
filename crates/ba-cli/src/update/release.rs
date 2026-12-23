//! The channel document locates the release. Only the pinned Ed25519 key
//! authenticates the exact archive name and SHA-256 used for installation.
//! Releases are this fork's GitHub releases (tools/publish-release.sh), signed
//! with its own key, so a build published upstream is never installed.
use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey, pkcs8::DecodePublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{Read, Write},
};

pub(super) type Fetch<'a> = dyn Fn(&str) -> Result<Box<dyn Read>> + 'a;
const KEY: &str = include_str!("../../../../.github/release/fork-signing.pub");
pub(super) const ORIGIN: &str = "https://github.com";
const RELEASES: &str = "/zerodice0/baku/releases";
const MAX_METADATA: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct Manifest {
    schema: u32,
    app: String,
    artifact: String,
    channel: String,
    release: Release,
}
#[derive(Deserialize)]
struct Release {
    version: String,
    targets: HashMap<String, Target>,
}
#[derive(Deserialize)]
struct Target {
    url: String,
    sha256: String,
    size: u64,
}

impl Target {
    fn validate(&self, version: &str, filename: &str, limit: u64) -> Result<()> {
        ensure!(
            (1..=limit).contains(&self.size)
                && self.sha256.len() == 64
                && self.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid target metadata for {filename}"
        );
        ensure!(
            self.url == format!("{RELEASES}/download/v{version}/{filename}"),
            "Unexpected release path for {filename}"
        );
        Ok(())
    }

    fn copy(&self, fetch: &Fetch<'_>, mut output: impl Write) -> Result<()> {
        let mut input = fetch(&self.url)?.take(self.size + 1);
        let mut hash = Sha256::new();
        let mut buffer = [0; 64 * 1024];
        let mut size = 0;
        loop {
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            hash.update(&buffer[..n]);
            output.write_all(&buffer[..n])?;
        }
        ensure!(
            size == self.size && format!("{:x}", hash.finalize()) == self.sha256,
            "SHA-256 or size mismatch for {}",
            self.url
        );
        Ok(())
    }
}

pub(super) struct Verified {
    pub version: String,
    pub platform: &'static str,
    archive: Target,
}

impl Verified {
    pub fn download(&self, fetch: &Fetch<'_>, output: impl Write) -> Result<()> {
        self.archive.copy(fetch, output)
    }
}

fn platform() -> Result<(&'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok(("linux-x64", "tar.zst")),
        ("macos", "aarch64") => Ok(("darwin-arm64", "tar.xz")),
        ("windows", "x86_64") => Ok(("windows-x64", "zip")),
        (os, arch) => bail!("No Baku build for {os}/{arch}"),
    }
}

fn manifest_path(channel: &str) -> String {
    match channel {
        "stable" => format!("{RELEASES}/latest/download/stable.json"),
        _ => format!("{RELEASES}/download/{channel}/{channel}.json"),
    }
}

pub(super) fn resolve(channel: &str, fetch: &Fetch<'_>) -> Result<Verified> {
    let (platform, ext) = platform()?;
    let mut bytes = Vec::new();
    fetch(&manifest_path(channel))?
        .take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_METADATA,
        "Oversized release manifest"
    );
    let manifest: Manifest = serde_json::from_slice(&bytes).context("Invalid release manifest")?;
    ensure!(
        manifest.schema == 1
            && manifest.app == "baku"
            && manifest.artifact == "cli"
            && manifest.channel == channel,
        "Unexpected Baku channel manifest"
    );
    let Release {
        version,
        mut targets,
    } = manifest.release;
    ensure!(
        version.len() <= 100
            && version.starts_with(|c: char| c.is_ascii_digit())
            && version
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            && !version.contains("..")
            && !version.ends_with('.'),
        "Invalid release version"
    );
    let metadata = |id: &str, name: &str| -> Result<Vec<u8>> {
        let entry = targets.get(id).with_context(|| format!("Missing {name}"))?;
        entry.validate(&version, name, MAX_METADATA)?;
        let mut data = Vec::new();
        entry.copy(fetch, &mut data)?;
        Ok(data)
    };
    let sums = metadata("sha256sums", "SHA256SUMS")?;
    let signature = metadata("sha256sums-sig", "SHA256SUMS.sig")?;
    let key = VerifyingKey::from_public_key_pem(KEY).context("Invalid embedded release key")?;
    let sig = Signature::from_slice(&signature).context("Invalid SHA256SUMS signature length")?;
    key.verify_strict(&sums, &sig)
        .context("Invalid SHA256SUMS signature")?;
    let name = format!("baku-{version}-{platform}.{ext}");
    let archive = targets
        .remove(platform)
        .with_context(|| format!("No {platform} build"))?;
    archive.validate(&version, &name, 4 << 30)?;
    let mut entries = std::str::from_utf8(&sums)?
        .lines()
        .filter_map(|line| line.split_once("  "))
        .filter(|(_, file)| *file == name);
    ensure!(
        entries
            .next()
            .is_some_and(|(digest, _)| digest == archive.sha256)
            && entries.next().is_none(),
        "Missing, conflicting or duplicate signed checksum for {name}"
    );
    Ok(Verified {
        version,
        platform,
        archive,
    })
}
