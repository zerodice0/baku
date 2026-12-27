use super::*;
use crate::dom::{Kind, types::unique_name};

// The optional source row preserves fields outside the paint curve editor's control.
pub type PaintCurveRow = (Option<usize>, [[f32;3];3], [u8;3], [u8;2]);

impl NativeEngine {
    pub fn paint_curve_new(&mut self, brush: Handle) -> Result<Handle> {
        let library = self.value(brush)?.ptr("id.lib");
        let name = unique_name(self.document(),Kind::PaintCurve,"PaintCurve")?;
        let key = self.edit(|edit| {
            let key = edit.add_id(Kind::PaintCurve,&name)?;
            edit.int(key,"id.us",1)?;
            if library != 0 {
                edit.ptr(key,"id.lib",library)?;
                edit.int(brush.key,"has_unsaved_changes",1)?;
            }
            edit.ptr(brush.key,"paint_curve",key.old)?;
            Ok(key)
        })?;
        self.handle(key)
    }

    pub fn paint_curve_edit(
        &mut self, brush: Handle, create: bool, mark_unsaved: bool,
        run: impl FnOnce(&mut Vec<PaintCurveRow>, &mut usize)->bool,
    ) -> Result<bool> {
        let curve = match self.ptr(brush,"paint_curve")? {
            Some(h) => h,
            None if create => self.paint_curve_new(brush)?,
            None => return Ok(false),
        };
        let b = self.value(brush)?;
        let unsaved = mark_unsaved && b.ptr("id.lib")!=0;
        let pc = self.value(curve)?;
        let count = pc.int("tot_points") as usize;
        let mut index = pc.int("add_index") as usize;
        let old = pc.ptr("points");
        let previous: Vec<_> = pc.array("points").take(count).collect();
        if previous.len()!=count || index>count { return Err(ShimError::invalid("invalid paint curve points")); }
        let mut points=previous.iter().enumerate().map(|(i,p)|{
            let co=p.floats::<9>("bez.vec");
            (Some(i),[co[0..3].try_into().unwrap(),co[3..6].try_into().unwrap(),co[6..9].try_into().unwrap()],
             [p.int("bez.f1") as u8,p.int("bez.f2") as u8,p.int("bez.f3") as u8],
             [p.int("bez.h1") as u8,p.int("bez.h2") as u8])
        }).collect::<Vec<PaintCurveRow>>();
        if !run(&mut points,&mut index) { return Ok(false); }
        let off_bez=field_offset(pc.file().dna(),"PaintCurvePoint","bez")?;
        let field = |name| field_offset(pc.file().dna(),"BezTriple",name).map(|n|n+off_bez);
        let co = field("vec")?;
        let flags = [field("f1")?,field("f2")?,field("f3")?];
        let types = [field("h1")?,field("h2")?];
        let endian = pc.header().endian;
        let mut original = Vec::new();
        for p in previous { original.extend_from_slice(p.bytes()); }
        self.edit(|edit| {
            let new = if points.is_empty(){0}else{
                let key=edit.add(curve.old(),"PaintCurvePoint",points.len())?;
                let bytes=edit.bytes_mut(key)?;
                let stride=bytes.len()/points.len();
                for (dst,(source,xyz,flag,kind)) in bytes.chunks_exact_mut(stride).zip(&points) {
                    if let Some(src)=source {
                        dst.copy_from_slice(&original[*src*stride..(*src+1)*stride]);
                    }
                    for (chunk,&v) in dst[co..co+36].chunks_exact_mut(4).zip(xyz.as_flattened()) {
                        chunk.copy_from_slice(&match endian { Endian::Little=>v.to_le_bytes(),Endian::Big=>v.to_be_bytes() });
                    }
                    for (offset,v) in flags.into_iter().zip(flag) { dst[offset]=*v; }
                    for (offset,v) in types.into_iter().zip(kind) { dst[offset]=*v; }
                }
                key.old
            };
            edit.ptr(curve.key,"points",new)?;
            edit.int(curve.key,"tot_points",points.len() as i64)?;
            edit.int(curve.key,"add_index",index as i64)?;
            if old!=0 { edit.delete(Key::data(curve.old(),old))?; }
            if unsaved { edit.int(brush.key,"has_unsaved_changes",1)?; }
            Ok(true)
        })
    }

    pub fn paint_set_stencil_transform(&mut self, brush: Handle, mask: bool, write: [Option<[f32;2]>;2], angle: Option<f32>) -> Result<()> {
        let paths = if mask { ["mask_stencil_pos", "mask_stencil_dimension", "mask_mtex.rot"] }
                    else { ["stencil_pos", "stencil_dimension", "mtex.rot"] };
        let linked = self.value(brush)?.ptr("id.lib")!=0;
        self.edit(|edit| {
            for (path, value) in paths.into_iter().zip(write) {
                if let Some(value) = value { edit.floats(brush.key,path,&value)?; }
            }
            if let Some(angle)=angle { edit.floats(brush.key,paths[2],&[angle])?; }
            if linked { edit.int(brush.key,"has_unsaved_changes",1)?; }
            Ok(())
        })
    }
}
