use super::{BufDec, BufEnc, H, SceneStateBody, check};
use std::io;

pub const SUBJECT: &str = "viewport.v1";

pub fn window_subject(window:Option<u64>)->String{
    window.map_or_else(||SUBJECT.to_owned(),|window|format!("{SUBJECT}:{window}"))
}

pub fn subject_window(subject:&str)->Option<Option<u64>> {
    if subject==SUBJECT {Some(None)}
    else {subject.strip_prefix(SUBJECT)?.strip_prefix(':')?.parse().ok().map(Some)}
}
pub const VISIBLE: u8 = 1;
pub const SELECTED: u8 = 2;
pub const ACTIVE: u8 = 4;
pub const ELEMENT_SELECTED: u8 = 1;
pub const ELEMENT_HIDDEN: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RenderMode {
    Scene = 0,
    Material = 1,
    TexturePaint = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Render {
    pub size: [u32; 2],
    pub camera_to_world: [f32; 16],
    pub clip: [f32; 2],
    pub vertical_fov: f32,
    pub ortho_scale: Option<f32>,
    pub mode: RenderMode,
    pub area: Option<u32>,
    pub window:Option<u64>,
    pub area_token:Option<u64>,
}

impl Render {
    pub(super) fn encode(&self, out: &mut BufEnc) -> io::Result<()> {
        out.u32(self.size[0]);
        out.u32(self.size[1]);
        out.f32_array(&self.camera_to_world)?;
        out.f32_array(&self.clip)?;
        out.f32(self.vertical_fov)?;
        out.option(&self.ortho_scale, |out, scale| out.f32(*scale))?;
        out.u8(self.mode as u8);
        if self.area.is_some()||self.window.is_some(){out.u32(self.area.unwrap_or(u32::MAX));}
        if let Some(window)=self.window{out.u64(window);}
        if let Some(token)=self.area_token.filter(|_|self.window.is_some()){out.u64(token);}
        Ok(())
    }

    pub(super) fn decode(input: &mut BufDec<'_>) -> io::Result<Self> {
        Ok(Self { size: [input.u32()?,input.u32()?], camera_to_world: input.f32_array()?,
            clip: input.f32_array()?, vertical_fov: input.f32()?,
            ortho_scale: input.option(|i| i.f32())?, mode:match input.u8()? {
                0 => RenderMode::Scene,
                1 => RenderMode::Material,
                2 => RenderMode::TexturePaint,
                _ => return Err(io::Error::new(io::ErrorKind::InvalidData,"invalid viewport render mode")),
            },
            area:if input.remaining()==0 {None} else {Some(input.u32()?).filter(|&area|area!=u32::MAX)},
            window:if input.remaining()==0 {None}else{Some(input.u64()?)},
            area_token:if input.remaining()==0 {None}else{Some(input.u64()?)},
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Column {
    pub hash: H,
    pub bytes: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    pub id: u64,
    pub data: u64,
    pub revision: u64,
    pub kind: u16,
    pub mode: u32,
    pub name: String,
    pub world: [f32; 16],
    pub flags: u8,
    pub color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    /// Positions f32x3, edges u32x2, face offsets u32, corner vertex IDs u32,
    /// vertex/edge/face flag bytes, mode-specific auxiliary f32x4 rows
    /// (paint colors or edit-mode face centers and flags), and triangles u32x4
    /// (three vertices followed by the original face index), respectively.
    pub columns: [Column; 9],
}

#[derive(Clone, Copy)]
pub struct ModeTransfer {
    pub object: u64,
    pub event: u64,
    pub pivot: Option<[f32;3]>,
    pub duration: f32,
    pub age: f32,
}

#[derive(Clone,Copy,PartialEq)]
pub struct SavedView {
    pub rotation: [f32;4],
    pub offset: [f32;3],
    pub distance: f32,
    pub lens: f32,
    pub clip: [f32;2],
    pub perspective: u8,
}

pub mod overlay {
    pub const FLOOR:u16=1;
    pub const AXES:[u16;3]=[2,4,8];
    pub const ORTHO_GRID:u16=16;
    pub const ENABLED:u16=32;
    pub const CURSOR:u16=64;
    pub const EXTRAS:u16=128;
    pub const ORIGINS:u16=256;
    pub const OUTLINE:u16=512;
    pub const GIZMOS:u16=1024;
    pub const FACE_DOTS:u16=2048;
    pub const BONES:u16=4096;
    pub const TEXT:u16=8192;
    pub const ORIGINS_ALL:u16=16384;
}

#[derive(Clone)]
pub struct Area {
    pub index: u32,
    pub token:Option<u64>,
    pub view: Option<SavedView>,
    pub shading: u8,
    pub overlay: u16,
    pub grid: f32,
    pub subdivisions: u32,
    pub xray: Option<f32>,
    pub modal: Option<String>,
    pub placement: Option<Placement>,
    pub teleporting: bool,
    pub review_dof: Option<[f32;3]>,
}

#[derive(Clone,Copy)]
pub struct Placement {
    pub stage:u8,
    pub initial_pixel:[f32;2],
    pub origin:[f32;3],
    pub axes:[[f32;3];3],
    pub base:[f32;2],
    pub centered:[bool;2],
    pub fixed:[bool;2],
}

#[derive(Clone,Copy)]
pub struct Ruler {
    pub points: [[f32;3];3],
    pub angle: bool,
    pub active: bool,
}

pub const COLUMN_PATCH_PAGE: usize = 4096;
pub const COLUMN_PATCH_BUDGET: usize = 4 * 1024 * 1024;

pub struct ColumnPatch {
    pub base: H,
    pub target: H,
    pub pages: Vec<(u32, Vec<u8>)>,
}

pub struct State {
    pub scene: SceneStateBody,
    pub objects: Vec<Object>,
    pub removed: Vec<u64>,
    pub full: bool,
    pub cursor: [f32; 3],
    pub select_mode: u8,
    pub mode_transfer: Option<ModeTransfer>,
    pub areas: Vec<Area>,
    pub rulers: Vec<Ruler>,
    pub column_patches: Vec<ColumnPatch>,
}

impl State {
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let mut out = BufEnc::default();
        let patched = !self.column_patches.is_empty();
        out.u32(u32::from_le_bytes(if patched { *b"BVW2" } else { *b"BVW1" }));
        out.raw_bytes(&self.scene.encode()?)?;
        out.bool(self.full);
        out.f32_array(&self.cursor)?;
        out.u8(self.select_mode);
        out.u32(u32::try_from(self.objects.len()).map_err(io::Error::other)?);
        for o in &self.objects {
            out.u64(o.id);
            out.u64(o.data);
            out.u64(o.revision);
            out.u16(o.kind);
            out.u32(o.mode);
            out.str(&o.name)?;
            out.f32_array(&o.world)?;
            out.u8(o.flags);
            out.f32_array(&o.color)?;
            out.f32(o.roughness)?;
            out.f32(o.metallic)?;
            for c in &o.columns { out.hash(&c.hash); out.u32(c.bytes); }
        }
        out.u32(u32::try_from(self.removed.len()).map_err(io::Error::other)?);
        for &id in &self.removed { out.u64(id); }
        out.option(&self.mode_transfer,|out,transfer| {
            out.u64(transfer.object);
            out.u64(transfer.event);
            out.option(&transfer.pivot,|out,pivot|out.f32_array(pivot))?;
            out.f32(transfer.duration)?;
            out.f32(transfer.age)
        })?;
        out.u32(u32::try_from(self.areas.len()).map_err(io::Error::other)?);
        for area in &self.areas {
            out.u32(area.index);
            out.option(&area.view,|out,view| {
                out.f32_array(&view.rotation)?;
                out.f32_array(&view.offset)?;
                out.f32(view.distance)?;
                out.f32(view.lens)?;
                out.f32_array(&view.clip)?;
                out.u8(view.perspective);
                Ok(())
            })?;
            out.u8(area.shading);
            out.u16(area.overlay);
            out.f32(area.grid)?;
            out.u32(area.subdivisions);
            out.option(&area.xray,|out,value|out.f32(*value))?;
            out.option(&area.modal,|out,value|out.str(value))?;
        }
        out.u32(u32::try_from(self.rulers.len()).map_err(io::Error::other)?);
        for ruler in &self.rulers {
            for point in &ruler.points {out.f32_array(point)?;}
            out.bool(ruler.angle);
            out.bool(ruler.active);
        }
        let placements=self.areas.iter().filter_map(|area|area.placement.map(|placement|(area.index,placement)));
        let count=placements.clone().count();
        let navigation=self.areas.iter().filter(|a|a.teleporting||a.review_dof.is_some());
        let nav_count=navigation.clone().count();
        // Each trailing table is written whenever a later one follows it.
        let has_tokens=patched || self.areas.iter().any(|area|area.token.is_some());
        if count!=0||nav_count!=0||has_tokens {
            out.u32(u32::try_from(count).map_err(io::Error::other)?);
            for (area,p) in placements {
                out.u32(area);
                out.u8(p.stage);
                out.f32_array(&p.initial_pixel)?;
                out.f32_array(&p.origin)?;
                for axis in &p.axes {out.f32_array(axis)?;}
                out.f32_array(&p.base)?;
                out.u8(u8::from(p.centered[0])|(u8::from(p.centered[1])<<1)
                    |(u8::from(p.fixed[0])<<2)|(u8::from(p.fixed[1])<<3));
            }
        }
        if nav_count!=0||has_tokens {
            out.u32(u32::try_from(nav_count).map_err(io::Error::other)?);
            for area in navigation {
                out.u32(area.index);
                out.bool(area.teleporting);
                out.option(&area.review_dof,|out,dof|out.f32_array(dof))?;
            }
        }
        if has_tokens {
            for area in &self.areas{out.u64(area.token.unwrap_or(0));}
        }
        if patched {
            out.u32(u32::try_from(self.column_patches.len()).map_err(io::Error::other)?);
            for patch in &self.column_patches {
                out.hash(&patch.base);
                out.hash(&patch.target);
                out.u32(u32::try_from(patch.pages.len()).map_err(io::Error::other)?);
                for (offset, bytes) in &patch.pages {
                    out.u32(*offset);
                    out.raw_bytes(bytes)?;
                }
            }
        }
        Ok(out.bytes)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let mut input = BufDec::new(bytes);
        let tag = input.u32()?.to_le_bytes();
        let patched = tag == *b"BVW2";
        check(patched || tag == *b"BVW1", "invalid viewport revision format")?;
        let length = input.u32()? as usize;
        let scene = SceneStateBody::decode(input.take(length)?)?;
        let full = input.bool()?;
        let cursor = input.f32_array()?;
        let select_mode = input.u8()?;
        let count = input.u32()? as usize;
        check(count <= input.remaining() / 447, "incomplete viewport object table")?;
        let mut objects = Vec::with_capacity(count);
        for _ in 0..count {
            let id = input.u64()?;
            let data = input.u64()?;
            let revision = input.u64()?;
            let kind = input.u16()?;
            let mode = input.u32()?;
            let name = input.str()?;
            let world = input.f32_array()?;
            let flags = input.u8()?;
            let color = input.f32_array()?;
            let roughness = input.f32()?;
            let metallic = input.f32()?;
            let mut columns = [Column::default(); 9];
            for c in &mut columns { *c = Column { hash: input.hash()?, bytes: input.u32()? }; }
            objects.push(Object { id, data, revision, kind, mode, name, world, flags, color, roughness, metallic, columns });
        }
        let count = input.u32()? as usize;
        check(count <= input.remaining() / 8, "incomplete viewport removal table")?;
        let removed = (0..count).map(|_| input.u64()).collect::<io::Result<_>>()?;
        let (mode_transfer,mut areas,rulers)=if input.remaining()==0 {(None,Vec::new(),Vec::new())} else {
            let mode_transfer=input.option(|input|Ok(ModeTransfer {
                object:input.u64()?,event:input.u64()?,pivot:input.option(|input|input.f32_array())?,
                duration:input.f32()?,age:input.f32()?,
            }))?;
            let count=input.u32()? as usize;
            check(count<=input.remaining()/18,"incomplete viewport area table")?;
            let mut areas=Vec::with_capacity(count);
            for _ in 0..count {
                let index=input.u32()?;
                let view=input.option(|input|Ok(SavedView {
                    rotation:input.f32_array()?,offset:input.f32_array()?,distance:input.f32()?,
                    lens:input.f32()?,clip:input.f32_array()?,perspective:input.u8()?,
                }))?;
                areas.push(Area {index,token:None,view,shading:input.u8()?,overlay:input.u16()?,grid:input.f32()?,subdivisions:input.u32()?,
                    xray:input.option(|i|i.f32())?,modal:input.option(|i|i.str())?,placement:None,teleporting:false,review_dof:None});
            }
            let count=input.u32()? as usize;
            check(count<=input.remaining()/38,"incomplete viewport rulers")?;
            let rulers=(0..count).map(|_|Ok(Ruler {
                points:[input.f32_array()?,input.f32_array()?,input.f32_array()?],
                angle:input.bool()?,active:input.bool()?,
            })).collect::<io::Result<Vec<_>>>()?;
            (mode_transfer,areas,rulers)
        };
        if input.remaining()!=0 {
            let count=input.u32()? as usize;
            check(count<=areas.len() && count<=input.remaining()/70,"incomplete viewport placement table")?;
            for _ in 0..count {
                let index=input.u32()?;
                let stage=input.u8()?;
                let initial_pixel=input.f32_array()?;
                let origin=input.f32_array()?;
                let axes=[input.f32_array()?,input.f32_array()?,input.f32_array()?];
                let base=input.f32_array()?;
                let flags=input.u8()?;
                let area=areas.iter_mut().find(|a|a.index==index);
                check(area.as_ref().is_some_and(|a|a.placement.is_none()) && (1..=2).contains(&stage),"invalid viewport placement")?;
                area.unwrap().placement=Some(Placement {stage,initial_pixel,origin,axes,base,
                    centered:[flags&1!=0,flags&2!=0],fixed:[flags&4!=0,flags&8!=0]});
            }
        }
        if input.remaining()!=0 {
            let count=input.u32()? as usize;
            check(count<=areas.len()&&count<=input.remaining()/6,"incomplete viewport navigation table")?;
            for _ in 0..count {
                let index=input.u32()?;
                let area=areas.iter_mut().find(|a|a.index==index).ok_or_else(||super::invalid("unknown navigation area"))?;
                area.teleporting=input.bool()?;
                area.review_dof=input.option(|i|i.f32_array())?;
            }
        }
        if input.remaining()!=0 {
            check(patched || input.remaining()==areas.len()*8,"invalid viewport area identity table")?;
            for area in &mut areas{area.token=Some(input.u64()?).filter(|&token|token!=0);}
        }
        let mut column_patches = Vec::new();
        if patched {
            let mut budget = COLUMN_PATCH_BUDGET;
            let count = input.u32()? as usize;
            check(count <= budget / (68 + 8) && count <= input.remaining() / (68 + 8),
                "incomplete viewport column patch table")?;
            for _ in 0..count {
                budget = budget.checked_sub(68).ok_or_else(|| super::invalid("viewport column patches exceed budget"))?;
                let base = input.hash()?;
                let target = input.hash()?;
                let count = input.u32()? as usize;
                check(base != target && count > 0 && count <= budget / 8 && count <= input.remaining() / 8,
                    "invalid viewport column patch")?;
                let mut pages = Vec::with_capacity(count);
                let mut end = 0;
                for _ in 0..count {
                    let offset = input.u32()?;
                    let len = input.u32()? as usize;
                    check(offset as usize % COLUMN_PATCH_PAGE == 0 && offset as usize >= end
                        && (1..=COLUMN_PATCH_PAGE).contains(&len), "invalid viewport column patch page")?;
                    end = (offset as usize).checked_add(len)
                        .ok_or_else(|| super::invalid("viewport column patch range overflow"))?;
                    budget = budget.checked_sub(8 + len).ok_or_else(|| super::invalid("viewport column patches exceed budget"))?;
                    pages.push((offset, input.take(len)?.to_vec()));
                }
                column_patches.push(ColumnPatch { base, target, pages });
            }
        }
        input.finish()?;
        Ok(Self { scene, objects, removed, full, cursor, select_mode, mode_transfer,areas,rulers,column_patches })
    }
}
