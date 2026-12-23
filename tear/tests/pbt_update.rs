//! Offline update model. Authenticate the signed fixture with the shipping
//! key. The transport, checksums and tiny installed files are fixtures.
use ba_cli::update::{Options, install::point};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{cell::Cell, fs, io::Cursor, path::Path};
use tear_pbt::prelude::*;

const SUMS: &str = include_str!("../../crates/ba-cli/src/update/fixture.sums");
const SIG: &str = "3942dcdf16248a6c137fa8be1bf4ccff7f427de03ebd5a26a63b1c7755d12d57e7794f483d9f517dfeace76859c720c2734e2fe4bcd897e6829bbd058a583d04";

fn fixture(channel: &str, sig: &[u8], size: usize) -> Value {
    let entry = |name: &str, hash: &str, size: usize| json!({"size":size,"sha256":hash,"url":format!("/zerodice0/baku/releases/download/v0.0.0-dev-39/{name}")});
    let mut targets = json!({
        "sha256sums":entry("SHA256SUMS",&format!("{:x}",Sha256::digest(SUMS)),SUMS.len()),
        "sha256sums-sig":entry("SHA256SUMS.sig",&format!("{:x}",Sha256::digest(sig)),sig.len())
    });
    for line in SUMS.lines().take(3) {
        let (hash, name) = line.split_once("  ").unwrap();
        let platform = name
            .strip_prefix("baku-0.0.0-dev-39-")
            .unwrap()
            .split('.')
            .next()
            .unwrap();
        targets[platform] = entry(name, hash, size);
    }
    json!({"schema":1,"app":"baku","artifact":"cli","channel":channel,
           "release":{"version":"0.0.0-dev-39","targets":targets}})
}

fn command(root: &Path) -> std::path::PathBuf {
    root.join("bin")
        .join(format!("ba{}", std::env::consts::EXE_SUFFIX))
}

#[tear_pbt::test(profile = "pr")]
fn signed_update() {
    property(
        r#gen::tuple((
            r#gen::bool(),
            r#gen::usize_range(0..=511),
            r#gen::vec(r#gen::u8_range(0..=255), 1..=96),
        )),
        |_, (dev, bit, archive)| {
            let channel = if dev { "dev" } else { "stable" };
            let dir = tempfile::tempdir().unwrap();
            let prefix = dir.path().join("prefix");
            let bin = dir.path().join("links");
            let versions = prefix.join("versions");
            let old = versions.join("0.6.1");
            fs::create_dir_all(old.join("bin")).unwrap();
            fs::write(command(&old), b"original").unwrap();
            let receipt = prefix.join("install.json");
            let saved = br#"{"app":"baku","artifact":"cli","method":"direct","channel":"stable"}"#;
            fs::write(&receipt, saved).unwrap();
            point(
                &prefix,
                "0.6.1",
                tempfile::tempdir_in(dir.path()).unwrap().path(),
            )
            .unwrap();
            let mut args = vec![
                format!("--prefix={}", prefix.display()),
                format!("--install-dir={}", bin.display()),
                format!("--channel={channel}"),
            ];
            let install = Options::parse(&args).unwrap();
            args.push("--check".into());
            let check = Options::parse(&args).unwrap();
            args.push("--force".into());
            prop_assert!(Options::parse(&args).is_err());
            let sig: Vec<u8> = (0..128)
                .step_by(2)
                .map(|i| u8::from_str_radix(&SIG[i..i + 2], 16).unwrap())
                .collect();
            let downloads = Cell::new(0);
            let run = |options: &Options, manifest: &Value, signature: &[u8]| {
                options.execute(&|path| {
                    let bytes = if path.ends_with(&format!("/{channel}.json")) {
                        serde_json::to_vec(manifest)?
                    } else if path.ends_with("/SHA256SUMS") {
                        SUMS.as_bytes().to_vec()
                    } else if path.ends_with("/SHA256SUMS.sig") {
                        signature.to_vec()
                    } else {
                        downloads.set(downloads.get() + 1);
                        archive.clone()
                    };
                    Ok(Box::new(Cursor::new(bytes)))
                })
            };
            let valid = fixture(channel, &sig, archive.len());
            let checked = run(&check, &valid, &sig).unwrap();
            prop_assert_eq!(checked["previous"], "0.6.1");
            prop_assert_eq!(checked["latest"], "0.0.0-dev-39");
            prop_assert_eq!(checked["signature_verified"], true);
            prop_assert_eq!(checked["updated"], false);
            let mut malformed = valid.clone();
            match bit % 4 {
                0 => malformed["schema"] = json!(2),
                1 => malformed["channel"] = json!("other"),
                2 => malformed["release"]["version"] = json!("1..2"),
                _ => malformed["release"]["targets"]["sha256sums"]["size"] = json!(1048577),
            }
            prop_assert!(run(&install, &malformed, &sig).is_err());
            let mut bad = sig.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            // Recompute the unsigned hash as well, so this reaches Ed25519.
            let err = run(&install, &fixture(channel, &bad, archive.len()), &bad).unwrap_err();
            prop_assert!(err.to_string().contains("Invalid SHA256SUMS signature"));
            prop_assert_eq!(downloads.get(), 0);
            let err = run(&install, &valid, &sig).unwrap_err();
            prop_assert!(err.to_string().contains("SHA-256 or size mismatch"));
            prop_assert_eq!(downloads.get(), 1);
            prop_assert_eq!(fs::read(&receipt).unwrap(), saved);
            prop_assert_eq!(versions.read_dir().unwrap().count(), 1);
            prop_assert!(!bin.exists());
            let current = command(&prefix.join("current"));
            prop_assert_eq!(fs::read(&current).unwrap(), b"original");

            // Exercise the real symlink/junction commit and rollback primitives
            // independently of download; no private signing key or large archive.
            let next = versions.join("0.0.0-dev-39");
            fs::create_dir_all(next.join("bin")).unwrap();
            fs::write(command(&next), &archive).unwrap();
            point(
                &prefix,
                "0.0.0-dev-39",
                tempfile::tempdir_in(dir.path()).unwrap().path(),
            )
            .unwrap();
            prop_assert_eq!(fs::read(&current).unwrap(), archive);
            prop_assert_eq!(run(&install, &valid, &sig).unwrap()["updated"], false);
            prop_assert_eq!(downloads.get(), 1);
            point(
                &prefix,
                "0.6.1",
                tempfile::tempdir_in(dir.path()).unwrap().path(),
            )
            .unwrap();
            prop_assert_eq!(fs::read(&current).unwrap(), b"original");
        },
    )
    .runs(8)
    .property_id("P-UPDATE-1")
    .seed(0x0510_0249)
    .check();
}
