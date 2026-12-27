//! Saving through a mapped source: shared extents, numbered versions and write-behind.

use ba_blend::{AddedBlockSpec, Blend, BlockDelta, Compression};
use ba_core::dom::{Kind, NativeEngine};
use ba_core::file_source::{Source, SpliceFile, replace_file, settle, write_behind};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A default scene with one unused DATA column of `column` under it, and that block's address.
fn scene_with_column(column: Vec<u8>) -> (Blend<'static>, u64) {
    let mut file =
        Blend::from_raw(ba_blend::writer::Scene::default().encode(Compression::Raw).unwrap())
            .unwrap();
    let owner = file.ids("SC").next().unwrap().old();
    let old = file.blocks().iter().map(|b| b.old).max().unwrap() + 8;
    file.apply_delta_in_place(BlockDelta {
        added: vec![AddedBlockSpec {
            owner: Some(owner),
            code: *b"DATA",
            old,
            count: 1,
            sdna: 0,
            payload: column.into(),
        }],
        ..Default::default()
    })
    .unwrap();
    (file, old)
}

fn column(len: u32) -> Vec<u8> {
    (0..len).map(|i| (i % 253) as u8).collect()
}

fn numbered(path: &Path, version: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(version.to_string());
    PathBuf::from(name)
}

#[test]
fn a_source_keeps_the_bytes_it_was_opened_with_and_splices_them_into_new_files() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("source.blend");
    let bytes = scene_with_column(column(600_000)).0.to_bytes(Compression::Raw).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let Some(source) = Source::open(&path).unwrap() else {
        return; // This filesystem cannot clone.
    };
    let document = Blend::from_mapped(Arc::new(source)).unwrap();
    // Written in place: a plain mapping of `path` would see this.
    std::fs::write(&path, b"overwritten").unwrap();
    assert_eq!(document.as_bytes(), bytes.as_slice());

    let out = folder.path().join("out");
    let mut file = File::create(&out).unwrap();
    let mut writer = SpliceFile::new(&mut file, &document);
    let mapped = document.as_bytes();
    let end = mapped.len();
    // Aligned alike after the head, a slice that is not of the source, then one misaligned
    // against the destination.
    writer.write_all(b"abc").unwrap();
    writer.write_all(&mapped[3..end - 200_000]).unwrap();
    writer.write_all(&bytes[..70_000]).unwrap();
    writer.write_all(&mapped[100_001..]).unwrap();
    let mut expected = b"abc".to_vec();
    expected.extend_from_slice(&bytes[3..end - 200_000]);
    expected.extend_from_slice(&bytes[..70_000]);
    expected.extend_from_slice(&bytes[100_001..]);
    assert_eq!(std::fs::read(&out).unwrap(), expected);
}

#[test]
fn a_saved_edit_of_a_mapped_file_reads_back_with_its_unchanged_data() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("large.blend");
    let data = column(3 << 20);
    let (file, old) = scene_with_column(data.clone());
    std::fs::write(&path, file.to_bytes(Compression::Raw).unwrap()).unwrap();

    let mut engine = NativeEngine::open(&path).unwrap();
    let scene = engine.items(Kind::Scene)[0];
    engine.set_json(scene, "frame_end", serde_json::json!(77)).unwrap();
    let expected = engine.document().to_bytes(Compression::Raw).unwrap();
    // Over the file it was opened from, which the next save and the document outlive.
    for _ in 0..2 {
        engine.file_save(&path, false, false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), expected);
    }
    let reopened = NativeEngine::open(&path).unwrap();
    let file = reopened.document();
    let owner = file.ids("SC").next().unwrap().old();
    assert_eq!(file.local_payload(owner, old).unwrap(), data.as_slice());
    let scene = reopened.items(Kind::Scene)[0];
    assert_eq!(reopened.get_json(scene, "frame_end").unwrap(), serde_json::json!(77));
}

#[test]
fn a_write_behind_is_complete_once_settled_and_reports_its_failure() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("auto.blend");
    let target = path.clone();
    write_behind(move || std::fs::write(target, b"saved").map_err(|e| e.to_string())).unwrap();
    settle().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"saved");
    write_behind(|| Err("full disk".into())).unwrap();
    // The next write reports it and still runs.
    let target = path.clone();
    let previous = write_behind(move || std::fs::write(target, b"next").map_err(|e| e.to_string()));
    assert_eq!(previous, Err("full disk".into()));
    settle().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"next");
}

#[test]
fn replacing_a_file_rotates_blender_versions() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("shot.blend");
    let document = scene_with_column(column(16)).0;
    for text in ["one", "two", "three", "four"] {
        replace_file::<io::Error>(&path, &document, 2, |out| out.write_all(text.as_bytes()))
            .unwrap();
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"four");
    assert_eq!(std::fs::read(numbered(&path, 1)).unwrap(), b"three");
    assert_eq!(std::fs::read(numbered(&path, 2)).unwrap(), b"two");
    assert!(!numbered(&path, 3).exists());
    // A write that fails leaves the file and its versions as they were.
    let failed =
        replace_file::<io::Error>(&path, &document, 2, |_| Err(io::Error::other("full disk")));
    assert!(failed.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"four");
    assert_eq!(std::fs::read(numbered(&path, 1)).unwrap(), b"three");
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 3);
}
