//! Exercise the real remote Blood daemon through its production sandbox.
#![cfg(all(feature = "farm", feature = "script", target_os = "linux"))]

use anyhow::{Context, Result, ensure};
use ba_farm::sandbox::linux::{RemotePaths, remote_command};
use ba_protocol::farm::{
    Device,
    remote_run::{
        EntryMode, RemoteRunChildReq, RemoteRunChildResp, RemoteRunSpec, RemoteRunStage,
        read_child_frame_sync, unpack_input_bundle, write_input_bundle,
    },
};
use std::{fs, io::Write, path::Path, process::Command};

#[test]
fn remote_blood_child_requires_containment() -> Result<()> {
    let (reader, mut input) = std::io::pipe()?;
    input.write_all(&RemoteRunChildReq::Run {
        bundle_path: "/in/job.bundle".into(),
        out_scene_path: "/out/scene".into(),
    }.encode_frame().map_err(anyhow::Error::msg)?)?;
    drop(input);
    let out = Command::new(env!("CARGO_BIN_EXE_ba-daemon"))
        .env_clear()
        .arg("--remote-run-child")
        .stdin(reader)
        .output()?;
    ensure!(!out.status.success(), "unconfined remote child started");
    ensure!(out.stdout.is_empty(), "unconfined child accepted a binary request");
    let stderr = String::from_utf8_lossy(&out.stderr);
    ensure!(stderr.contains("remote child containment failed"), "{stderr}");
    Ok(())
}

#[test]
fn isolated_blood_seals_a_scene_and_rejects_process_reuse() -> Result<()> {
    if !ba_farm::sandbox::available(Device::Cpu) {
        eprintln!("skipped: verified bubblewrap is unavailable");
        return Ok(());
    }
    let Ok(blood) = ba_commands::blood_compile::discover_blood() else {
        eprintln!("skipped: pinned Blood compiler is unavailable");
        return Ok(());
    };
    let Ok(lib) = ba_daemon::cycles_runtime_dir() else {
        eprintln!("skipped: Cycles runtime is unavailable");
        return Ok(());
    };
    let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../bindings/blood").canonicalize()?;
    let exe = Path::new(env!("CARGO_BIN_EXE_ba-daemon"));
    let root = tempfile::tempdir()?;
    let source = root.path().join("main.blood");
    fs::write(&source, r#"use baku;

pub fn run(s: baku.Scene) needs { baku.Baku } fails { baku.BaError } {
    let _ = s.box("RemoteBox", 1.0, 1.0, 1.0)?
}
"#)?;
    for keep_session in [false, true] {
        let stage = tempfile::tempdir_in(root.path())?;
        let project = stage.path().join("project");
        let bundle = stage.path().join("input.brrb");
        let result = stage.path().join("result.blend");
        write_input_bundle(&bundle, &RemoteRunSpec {
            session_id: "farm-e2e".into(),
            keep_session,
            entry_mode: EntryMode::Path,
            entry: "main.blood".into(),
            rel_cwd: String::new(),
            include_qa: false,
            ..Default::default()
        }, &[("main.blood".into(), source.clone())])?;
        unpack_input_bundle(&bundle, &project)?;
        let mut launch = remote_command(exe, &lib.canonicalize()?, Device::Cpu, &[], RemotePaths {
            project: &project,
            bundle: &bundle,
            result: &result,
            blood: &blood.canonicalize()?,
            sdk: &sdk,
        })?;
        let mut child = launch.command.spawn()?;
        drop(launch.info_write);
        let mut input = child.stdin.take().context("missing remote child input")?;
        input.write_all(&RemoteRunChildReq::Run {
            bundle_path: "/in/job.bundle".into(),
            out_scene_path: "/out/scene".into(),
        }.encode_frame().map_err(anyhow::Error::msg)?)?;
        drop(input);
        let output = child.wait_with_output()?;
        ensure!(output.status.success(), "remote child status: {}; stderr: {}", output.status, String::from_utf8_lossy(&output.stderr));
        let mut stream = &output.stdout[..];
        let mut stages = Vec::new();
        let response = loop {
            let body = read_child_frame_sync(&mut stream)?.context("missing remote child result")?;
            match RemoteRunChildResp::decode_body(&body).map_err(anyhow::Error::msg)? {
                RemoteRunChildResp::Progress { stage, .. } => stages.push(stage),
                terminal => break terminal,
            }
        };
        ensure!(stream.is_empty(), "remote child sent extra protocol data");
        match response {
            RemoteRunChildResp::Done { meta, .. } if !keep_session => {
                ensure!(stages.contains(&RemoteRunStage::Compiling.code()));
                ensure!(stages.contains(&RemoteRunStage::Packing.code()));
                let bytes = fs::read(&result)?;
                ensure!(bytes.len() as u64 == meta.raw_scene_len);
                ensure!(ba_farm::sha256(&bytes) == meta.raw_scene_sha256);
                let blend = ba_blend::Blend::from_owned_bytes(bytes, 128 * 1024 * 1024)?;
                ensure!(blend.ids("OB").any(|object| object.id_name() == "RemoteBox"),
                    "the sealed scene does not contain the script's object");
            }
            RemoteRunChildResp::Error(err) if keep_session => {
                ensure!(err.error_code == "REMOTE_WARM_UNSUPPORTED", "unexpected response: {err:?}");
                ensure!(stages.is_empty(), "warm request reached the compiler");
                ensure!(fs::metadata(&result)?.len() == 0);
            }
            response => anyhow::bail!("unexpected remote Blood response: {response:?}; stderr: {}", String::from_utf8_lossy(&output.stderr)),
        }
    }
    Ok(())
}
