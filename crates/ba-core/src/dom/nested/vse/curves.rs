use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, Value, copy_data};
use crate::dom::shader_nodes::write_curve_points;

const PREFIX: &str = "curve_mapping.";
pub(super) fn init_curves(e: &mut Edit<'_>, key: Key, hue: bool) -> Result<()> {
    init_mapping(
        e,
        key,
        [0., 1., 0., 1.],
        if hue { 1 } else { 3 },
        if hue { 4 } else { 0 },
        hue,
    )?;
    if hue {
        let points = std::array::from_fn::<_, 8, _>(|i| (i as f32 / 8., 0.5, 0));
        write_curve_points(e, key, PREFIX, &[points; 3], None)
    } else {
        write_curve_points(e, key, PREFIX, &[[(0., 0., 0), (1., 1., 0)]; 4], None)
    }
}

fn init_mapping(
    e: &mut Edit<'_>,
    key: Key,
    bounds: [f32; 4],
    active: i64,
    preset: i64,
    wrap: bool,
) -> Result<()> {
    for (rect, val) in ["curr", "clipr"].into_iter().zip([bounds; 2]) {
        for (field, x) in ["xmin", "xmax", "ymin", "ymax"].into_iter().zip(val) {
            e.floats(key, &format!("{PREFIX}{rect}.{field}"), &[x])?;
        }
    }
    e.floats(key, "curve_mapping.white", &[1.; 3])?;
    e.floats(key, "curve_mapping.bwmul", &[1.; 3])?;
    e.int(key, "curve_mapping.cur", active)?;
    e.int(key, "curve_mapping.flag", 17 | (i64::from(wrap) << 5))?;
    e.int(key, "curve_mapping.preset", preset)
}

pub(super) fn add_eq(e: &mut Edit<'_>, modifier: Key, lo: f32, hi: f32) -> Result<Key> {
    let key = e.add(modifier.owner, "EQCurveMappingData", 1)?;
    init_mapping(e, key, [lo, hi, -35., 35.], 0, 9, false)?;
    write_curve_points(e, key, PREFIX, &[[(lo, 0., 4), (hi, 0., 4)]], Some(4))?;
    e.push(modifier, "graphics", key)?;
    Ok(key)
}

impl NativeEngine {
    pub fn vse_eq_add(&mut self, h: Handle, lo: f32, hi: f32) -> Result<Handle> {
        self.writable(h)?;
        let md = self.value(h)?;
        if md.ty() != "SoundEqualizerModifierData" {
            return Err(ShimError::value("expected SoundEqualizerModifier"));
        }
        if !(lo >= 0. && lo < hi && hi <= 20_000.) || md.list("graphics").take(256).count() >= 256 {
            return Err(ShimError::range(
                "invalid equalizer bandwidth or too many bands",
            ));
        }
        let band = self.edit(|e| add_eq(e, h.key, lo, hi))?;
        self.handle(band)
    }

    pub fn vse_eq_clear(&mut self, h: Handle) -> Result<()> {
        self.writable(h)?;
        let doc = self.doc.clone();
        let md = h.key.value(doc.blend())?;
        if md.ty() != "SoundEqualizerModifierData" {
            return Err(ShimError::value("expected SoundEqualizerModifier"));
        }
        if md.ptr("graphics.first") == 0 {
            return Ok(());
        }
        self.edit(|e| {
            drop_aux(e, h.owner(), md)?;
            e.ptr(h.key, "graphics.first", 0)?;
            e.ptr(h.key, "graphics.last", 0)
        })
    }
}

fn maps(v: Value<'_>) -> impl Iterator<Item = Value<'_>> {
    v.field("curve_mapping.cm")
        .into_iter()
        .flat_map(|m| (0..4).filter_map(move |i| m.at(i)))
}
fn drop_points(e: &mut Edit<'_>, owner: u64, v: Value<'_>) -> Result<()> {
    for addr in maps(v).map(|c| c.ptr("curve")).filter(|&p| p != 0) {
        e.delete(Key::data(owner, addr))?;
    }
    Ok(())
}
pub(super) fn drop_aux(e: &mut Edit<'_>, owner: u64, md: Value<'_>) -> Result<()> {
    drop_points(e, owner, md)?;
    for band in md.list("graphics") {
        drop_points(e, owner, band)?;
        e.delete(Key::data(owner, band.old()))?;
    }
    Ok(())
}

fn copy_points(e: &mut Edit<'_>, key: Key, v: Value<'_>) -> Result<()> {
    let Some(map) = v.field("curve_mapping") else {
        return Ok(());
    };
    let dna = e.file.dna();
    let sdna = dna
        .find("CurveMap")
        .ok_or_else(|| ShimError::missing("CurveMap SDNA"))?;
    let stride = dna.structure(sdna).unwrap().size;
    let field = |name| {
        dna.field(sdna, name)
            .ok_or_else(|| ShimError::missing(name))
            .map(|f| f.offset)
    };
    let [curve, table, premul] = [field("curve")?, field("table")?, field("premultable")?];
    let width = e.file.header().pointer_size;
    let little = e.file.header().endian == ba_blend::Endian::Little;
    for (i, c) in maps(v).enumerate() {
        let Some(points) = c.follow("curve") else {
            continue;
        };
        let p = copy_data(e, key.owner, points, false)?;
        let addr = if little {
            p.old.to_le_bytes()
        } else {
            p.old.to_be_bytes()
        };
        let buf = &mut e.field(key, "curve_mapping.cm")?[i * stride..][..stride];
        buf[curve..curve + width].copy_from_slice(if little {
            &addr[..width]
        } else {
            &addr[8 - width..]
        });
        buf[table..table + width].fill(0);
        buf[premul..premul + width].fill(0);
    }
    e.int(key, "curve_mapping.flag", map.int("flag") & !2)
}
pub(super) fn copy_aux(e: &mut Edit<'_>, key: Key, md: Value<'_>) -> Result<()> {
    copy_points(e, key, md)?;
    if md.ty() == "SoundEqualizerModifierData" {
        e.ptr(key, "graphics.first", 0)?;
        e.ptr(key, "graphics.last", 0)?;
        for b in md.list("graphics") {
            let band = copy_data(e, key.owner, b, true)?;
            copy_points(e, band, b)?;
            e.push(key, "graphics", band)?;
        }
    }
    Ok(())
}
