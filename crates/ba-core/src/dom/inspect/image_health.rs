use ba_blend::Value;
use std::path::{Path, PathBuf};

pub struct MissingImage<'a> {
    pub name: &'a str,
    pub path: &'a str,
    pub reason: &'static str,
}

fn stored_path(id: Value<'_>) -> &str {
    if id.field("filepath").is_some() {
        id.string("filepath")
    } else {
        id.string("name")
    }
}

fn absolute(raw: &str, folder: Option<&Path>) -> PathBuf {
    match (raw.strip_prefix("//"), folder) {
        (Some(relative), Some(folder)) => folder.join(relative),
        _ => PathBuf::from(raw),
    }
}

fn missing_reason(path: &Path) -> Option<&'static str> {
    match std::fs::metadata(path) {
        Err(_) => Some("file_not_found"),
        Ok(meta) if !meta.is_file() || meta.len() == 0 => Some("not_a_file"),
        Ok(_) => None,
    }
}

fn tile_path(path: &str, tile: i64) -> Option<String> {
    const FIRST: i64 = 1001;
    const LAST: i64 = 2000;
    if !(FIRST..=LAST).contains(&tile) {
        return None;
    }
    if path.contains("<UDIM>") {
        return Some(path.replace("<UDIM>", &tile.to_string()));
    }
    let (u, v) = ((tile - FIRST) % 10 + 1, (tile - FIRST) / 10 + 1);
    path.contains("<UVTILE>")
        .then(|| path.replace("<UVTILE>", &format!("u{u}_v{v}")))
}

pub(super) fn missing<'a>(image: Value<'a>, folder: Option<&Path>) -> Option<MissingImage<'a>> {
    const FILE: i64 = 1;
    const SEQUENCE: i64 = 2;
    const MOVIE: i64 = 3;
    const TILED: i64 = 6;
    let source = image.int("source");
    if image.ty() != "Image"
        || !matches!(source, FILE | SEQUENCE | MOVIE | TILED)
        || image.ptr("packedfile") != 0
        || image.ptr("packedfiles.first") != 0
    {
        return None;
    }
    let path = stored_path(image);
    let reason = if path.is_empty() {
        "no_filepath"
    } else {
        let library = image
            .follow("id.lib")
            .map(|library| absolute(stored_path(library), folder));
        let home = library.as_ref().map_or(folder, |library| library.parent());
        let mut tiles = image
            .list("tiles")
            .filter_map(|tile| tile_path(path, tile.int("tile_number")))
            .peekable();
        if source == TILED && tiles.peek().is_some() {
            tiles.find_map(|tile| missing_reason(&absolute(&tile, home)))?
        } else {
            missing_reason(&absolute(path, home))?
        }
    };
    Some(MissingImage {
        name: image.id_name(),
        path,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_tokens_name_each_tile_file() {
        assert_eq!(
            tile_path("//tex/skin.<UDIM>.png", 1012).as_deref(),
            Some("//tex/skin.1012.png")
        );
        assert_eq!(
            tile_path("skin_<UVTILE>.exr", 1012).as_deref(),
            Some("skin_u2_v2.exr")
        );
        assert_eq!(tile_path("skin.1001.png", 1001), None);
    }

    #[test]
    fn a_relative_path_starts_at_its_owner() {
        let folder = Path::new("/shots/a");
        assert_eq!(
            absolute("//tex/a.png", Some(folder)),
            Path::new("/shots/a/tex/a.png")
        );
        assert_eq!(
            absolute("/abs/a.png", Some(folder)),
            Path::new("/abs/a.png")
        );
        assert_eq!(absolute("//a.png", None), Path::new("//a.png"));
    }

    #[test]
    fn a_tile_number_no_file_can_hold_names_no_tile() {
        for tile in [i64::MIN, i64::MIN + 1000, -1, 0, 1000, 2001, i64::MAX] {
            for path in ["skin_<UVTILE>.exr", "skin.<UDIM>.png", "skin.png"] {
                assert_eq!(tile_path(path, tile), None, "{path} {tile}");
            }
        }
        assert_eq!(
            tile_path("skin_<UVTILE>.exr", 1001).as_deref(),
            Some("skin_u1_v1.exr")
        );
        assert_eq!(
            tile_path("skin_<UVTILE>.exr", 2000).as_deref(),
            Some("skin_u10_v100.exr")
        );
    }
}
