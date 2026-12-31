use super::{BlobCas, BlobKind, BlobRef, H, Handle, Kind, NativeEngine, PRIO_BULK};
use ba_blend::{Value, grease_pencil as gp, mesh::{ColorAttribute,MeshDomain}};
use ba_ui_rpc::bku2::viewport::{self, Column, Object};
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Cache {
    generation:u64,
    revision:u64,
    data:HashMap<(u64,u64),Cached>,
    surfaces:HashMap<SurfaceKey,(u64,super::handlers::playback::BsgSplitMesh)>,
    edges: HashMap<(u64, H, usize), CachedEdges>,
}

#[derive(Clone,Copy,Eq,Hash,PartialEq)]
pub(super) struct SurfaceKey {
    pub positions:H,
    pub indices:H,
    pub normals:H,
    pub tri_flags:H,
    pub authored:Option<(u64,u64)>,
    pub split_normals:bool,
    pub corner_stream: bool,
}

type EdgeMask = (H, Arc<Vec<u8>>);

struct CachedEdges {
    used: u64,
    topology: [ba_blend::codec::BlockPayload; 2],
    mask: EdgeMask,
}

struct Cached {
    used:u64,
    stamp:(u64,u64,u32,i32,bool),
    columns: [Column; 9],
    bytes: [Arc<Vec<u8>>; 9],
}

pub(super) struct Sample {
    pub objects: Vec<Object>,
    pub cursor: [f32; 3],
    pub select_mode: u8,
    pub mode_transfer: Option<viewport::ModeTransfer>,
    pub areas: Vec<viewport::Area>,
    pub rulers: Vec<viewport::Ruler>,
}

#[derive(Default)]
struct Draw {
    points: Vec<[f32; 3]>,
    edges: Vec<[u32; 2]>,
    offsets: Vec<i32>,
    corners: Vec<i32>,
    flags: [Vec<u8>; 3],
    colors: Option<ColorAttribute>,
    sculpt: bool,
    sculpt_masks: Vec<f32>,
}

impl Draw {
    fn polyline(&mut self, points: impl IntoIterator<Item = [f32; 3]>, cyclic: bool) -> Option<()> {
        let start = u32::try_from(self.points.len()).ok()?;
        self.points.extend(points);
        let end = u32::try_from(self.points.len()).ok()?;
        for i in start..end.saturating_sub(1) { self.edges.push([i, i + 1]); }
        if cyclic && end - start > 2 { self.edges.push([end - 1, start]); }
        Some(())
    }

    fn bounds(&mut self, corners: [[f32; 3]; 8]) {
        let start = self.points.len() as u32;
        self.points.extend(corners);
        self.edges.extend([[0,1],[1,2],[2,3],[3,0],[4,5],[5,6],[6,7],[7,4],[0,4],[1,5],[2,6],[3,7]]
            .map(|e|e.map(|i|i+start)));
    }

    fn circle(&mut self, center: Vec3, a: Vec3, b: Vec3, radius: f32) {
        self.polyline((0..48).map(|i| {
            let angle = i as f32 * std::f32::consts::TAU / 48.0;
            (center + (a * angle.cos() + b * angle.sin()) * radius).to_array()
        }),true);
    }

    fn bone(&mut self, matrix:Mat4, length:f32, drawtype:i64, endpoint_flags:[u8;2], body_flag:u8) {
        if body_flag&viewport::ELEMENT_HIDDEN!=0 {return;}
        let start=self.points.len() as u32;
        if drawtype==0 {
            let shape=[[0.,0.,0.],[0.1,0.1,0.1],[0.1,0.1,-0.1],[-0.1,0.1,-0.1],[-0.1,0.1,0.1],[0.,1.,0.]];
            self.points.extend(shape.map(|p|matrix.transform_point3(Vec3::from_array(p)*length).to_array()));
            self.edges.extend([[0,1],[0,2],[0,3],[0,4],[1,5],[2,5],[3,5],[4,5],[1,2],[2,3],[3,4],[4,1]]
                .map(|edge|edge.map(|i|start+i)));
            self.flags[0].extend([endpoint_flags[0],viewport::ELEMENT_HIDDEN,viewport::ELEMENT_HIDDEN,
                viewport::ELEMENT_HIDDEN,viewport::ELEMENT_HIDDEN,endpoint_flags[1]]);
            self.flags[1].extend([body_flag;12]);
        } else {
            self.polyline([matrix.w_axis.truncate().to_array(),matrix.transform_point3(Vec3::Y*length).to_array()],false);
            self.flags[0].extend(endpoint_flags);
            self.flags[1].push(body_flag);
        }
    }

    fn face_mesh(&mut self, mesh: ba_blend::mesh::Mesh) {
        self.points = mesh.positions.into_vec();
        self.edges = mesh.edges.into_iter().map(|e| e.map(|i| i as u32)).collect();
        self.offsets = mesh.face_offsets.into_vec();
        self.corners = mesh.corner_verts.into_vec();
    }

    fn pack(self, face_dots: bool) -> Result<([Column; 9], [Arc<Vec<u8>>; 9]), String> {
        let mut tris = Vec::with_capacity(self.corners.len().saturating_sub(2*self.offsets.len().saturating_sub(1)));
        let mut colors = Vec::new();
        let mut scratch = Vec::new();
        for (face, ends) in self.offsets.windows(2).enumerate() {
            let Some(corners) = self.corners.get(ends[0] as usize..ends[1] as usize) else { continue; };
            if corners.len() < 3 || corners.iter().any(|&i| i as usize >= self.points.len()) { continue; }
            ba_blend::triangulate::triangles(corners.len(), |i| self.points[corners[i] as usize], &mut scratch)
                .map_err(|e| e.to_string())?;
            for triangle in &scratch {
                let [a,b,c]=triangle.map(|i|corners[i] as u32);
                tris.push([a,b,c,face as u32]);
                if self.colors.is_some()||!self.sculpt_masks.is_empty() {
                    colors.extend(triangle.map(|i| {
                        let mut rgba=self.colors.as_ref().and_then(|color| {
                            let index=match color.domain {
                                MeshDomain::Point=>corners[i] as usize,
                                MeshDomain::Corner=>ends[0] as usize+i,
                                _=>face,
                            };
                            color.values.get(index).copied()
                        }).unwrap_or([0.2,0.21,0.24,1.0]);
                        if self.sculpt {rgba[3]=self.sculpt_masks.get(corners[i] as usize).copied().unwrap_or(0.0);}
                        rgba
                    }));
                }
            }
        }
        if face_dots && colors.is_empty() && !self.sculpt && !self.flags[2].is_empty() {
            for (face,ends) in self.offsets.windows(2).enumerate() {
                let (center,count)=self.corners.get(ends[0] as usize..ends[1] as usize).unwrap_or_default().iter()
                    .filter_map(|&vertex|self.points.get(vertex as usize))
                    .fold((Vec3::ZERO,0),|(sum,n),p|(sum+Vec3::from_array(*p),n+1));
                let flag=self.flags[2].get(face).copied().unwrap_or(0);
                colors.push((center/count.max(1) as f32).extend(f32::from(flag|if count==0 {2} else {0})).to_array());
            }
        }
        let [vertices, edges, faces] = self.flags;
        let floats = |values: Vec<[f32; 3]>| pack(values, |p| p.map(f32::to_le_bytes));
        let bytes = [floats(self.points), pack(self.edges, |e| e.map(u32::to_le_bytes)),
            pack(self.offsets, |p| [p.to_le_bytes()]), pack(self.corners, |p| [p.to_le_bytes()]),
            vertices, edges, faces, pack(colors, |c|c.map(f32::to_le_bytes)), pack(tris, |t| t.map(u32::to_le_bytes))].map(Arc::new);
        let mut columns = [Column::default(); 9];
        for (desc, source) in columns.iter_mut().zip(&bytes) {
            if !source.is_empty() {
                *desc = Column { hash: *blake3::hash(source).as_bytes(), bytes: u32::try_from(source.len()).map_err(|e| e.to_string())? };
            }
        }
        Ok((columns, bytes))
    }
}

fn pack<T, const N: usize>(source: Vec<T>, encode: impl Fn(T) -> [[u8; 4]; N]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(source.len() * N * 4);
    for v in source { for word in encode(v) { bytes.extend_from_slice(&word); } }
    bytes
}

impl Cache {
    pub(super) fn begin(&mut self,generation:u64,revision:u64){
        if self.generation!=generation {
            self.generation=generation;
            self.surfaces.clear();
            self.edges.clear();
            self.data.clear();
        }else if self.revision!=revision {
            let previous=self.revision;
            self.surfaces.retain(|_,(used,_)|*used==previous);
            self.edges.retain(|_, cached| cached.used == previous);
            self.data.retain(|_,cached|cached.used==previous);
        }
        self.revision=revision;
    }

    pub(super) fn surface(
        &mut self, key: SurfaceKey, file: &ba_blend::Blend<'_>, vertices: usize, direct: bool,
        build: impl FnOnce(Option<EdgeMask>) -> Result<super::handlers::playback::BsgSplitMesh, String>,
    ) -> Result<super::handlers::playback::BsgSplitMesh, String> {
        let topology = key.authored.filter(|_| direct).and_then(|(old, _)| {
            let mesh = file.get(old)?;
            let count = |modern, legacy| usize::try_from(mesh.field(modern).or_else(|| mesh.field(legacy))?.int("")).ok();
            // When the evaluated and authored counts differ, matching ring
            // edges also depends on position values, not just topology.
            if count("verts_num", "totvert")? != vertices { return None; }
            let offsets = count("faces_num", "totpoly")?.checked_add(1)?;
            let corners = count("corners_num", "totloop")?;
            Some(((old, key.indices, vertices), file.mapped_polygon_columns(old, offsets, corners)?))
        });
        let cached_edges = topology.as_ref().and_then(|(id, cols)| {
            let cached = self.edges.get_mut(id)?;
            if !cols.iter().zip(&cached.topology)
                .all(|(new, old)| new.visit_dirty_pages(old, |_| false) == Some(true))
            {
                return None;
            }
            cached.used = self.revision;
            Some(cached.mask.clone())
        });
        let mesh = match self.surfaces.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                let (used, mesh) = entry.get_mut();
                *used = self.revision;
                mesh.clone()
            }
            std::collections::hash_map::Entry::Vacant(entry) =>
                entry.insert((self.revision, build(cached_edges)?)).1.clone(),
        };
        if let Some((id, topology)) = topology {
            self.edges.insert(id, CachedEdges {
                used: self.revision, topology, mask: (mesh.edge_hash, mesh.edge_bytes.clone()),
            });
        }
        Ok(mesh)
    }

    pub(super) fn capture(&mut self,engine:&NativeEngine,window:Option<Handle>,scoped:bool,scene_handle:Handle,layer_handle:Handle,cas:&BlobCas,
        addresses: impl Iterator<Item = u64>, matrices: &std::collections::BTreeMap<String, Mat4>,
        frame: i32, refs: &mut Vec<BlobRef>, seen: &mut HashSet<H>) -> Result<Sample, String> {
        let file=engine.document();
        let layer=engine.value(layer_handle).map_err(|error|error.to_string())?;
        let active=layer.follow("basact").map(|base|base.ptr("object"));
        let flags:HashMap<_,_>=layer.list("object_bases").map(|base|(base.ptr("object"),base.int("flag"))).collect();
        let scene=engine.value(scene_handle).map_err(|e|e.to_string())?;
        let areas=viewport_areas(engine,window,scoped);
        let rulers=engine.screen_rulers(scene_handle).iter().map(|r|viewport::Ruler {
            points:r.points,angle:r.is_angle,active:r.active,
        }).collect();
        let mode_transfer=engine.object_mode_transfer_view().map(|(object,start,duration,pivot)| {
            use std::hash::{Hash,Hasher,DefaultHasher};
            let mut event=DefaultHasher::new();
            start.hash(&mut event);
            viewport::ModeTransfer {object:object.old(),event:event.finish(),pivot,duration:duration.as_secs_f32(),age:start.elapsed().as_secs_f32()}
        });
        let mut result = Sample { objects: Vec::new(), cursor: scene.floats("cursor.location"),
            select_mode:scene.follow("toolsettings").map_or(1,|tools|(tools.int("selectmode") as u8&7).max(1)),
            mode_transfer,areas,rulers };
        let face_dots = result.select_mode & 4 != 0 && (result.areas.is_empty() || result.areas.iter().any(|area|
            area.xray.is_some() || area.overlay & viewport::overlay::FACE_DOTS != 0));
        for id in addresses {
            let Some(ob) = file.get(id) else { continue; };
            let name = ob.id_name();
            let kind = ob.int("type") as u16;
            let mode = ob.int("mode") as u32;
            let data = ob.ptr("data");
            let world = matrices.get(name).copied().or_else(|| file.object_world(id).map(|m| Mat4::from_cols_array_2d(&m))).unwrap_or(Mat4::IDENTITY);
            let base=flags.get(&id).copied().unwrap_or(0);
            let object_visibility=if ob.field("visibility_flag").is_some(){ob.int("visibility_flag")}else{ob.int("restrictflag")};
            let visible=base&((1<<8)|(1<<4))==1<<4&&object_visibility&1==0;
            let flags=u8::from(visible)*viewport::VISIBLE|u8::from(visible&&base&1!=0)*viewport::SELECTED
                |u8::from(active==Some(id))*viewport::ACTIVE;
            let handle = engine.find(Kind::Object, name).ok();
            let material = handle.and_then(|h| engine.material_slots(h).ok()).and_then(|slots| slots.into_iter().flatten().next())
                .and_then(|mat| engine.value(mat).ok());
            let (color, roughness, metallic) = material.map_or(([0.68, 0.68, 0.68, 1.0], 0.5, 0.0), |mat| {
                ([mat.float("r"), mat.float("g"), mat.float("b"), mat.float("a")], mat.float("roughness"), mat.float("metallic"))
            });
            let revision = file.id_revision(data).unwrap_or(0);
            let object_revision = file.id_revision(id).unwrap_or(0);
            let cage=kind==1 && mode&(1|2|4|8)!=0 && (ob.ptr("modifiers.first")!=0 || ob.follow("data").is_some_and(|me|me.ptr("key")!=0));
            let animated=matches!(kind,25|30)||cage;
            let per_object=animated || data==0 || kind==1 && (ob.int("dt")<=2 || mode&8!=0);
            let key=(data,if per_object {id} else {0});
            let object_stamp=if kind==25 || cage {engine.doc_generation()}
                else if kind==11 {file.id_revision(scene.old()).unwrap_or(0)}
                else if per_object {object_revision}
                else {0};
            let volume_sequence=kind==29 && ob.follow("data").is_some_and(|vol|vol.int("is_sequence")&1!=0);
            let dots = face_dots && kind == 1 && mode & 1 != 0;
            let stamp=(revision,object_stamp,mode,if animated||volume_sequence {frame} else {0},dots);
            if self.data.get(&key).is_none_or(|c| c.stamp!=stamp) {
                let draw = geometry(engine, ob, handle, kind, mode)?;
                let (columns, bytes) = draw.pack(dots)?;
                self.data.insert(key,Cached{used:self.revision,stamp,columns,bytes});
            }
            let cached=self.data.get_mut(&key).unwrap();
            cached.used=self.revision;
            for (c, bytes) in cached.columns.iter().zip(&cached.bytes) {
                if c.bytes == 0 || !seen.insert(c.hash) { continue; }
                cas.insert(c.hash, bytes.clone());
                refs.push(BlobRef { hash: c.hash, kind: BlobKind::ViewportColumn, len: u64::from(c.bytes), prio: PRIO_BULK });
            }
            result.objects.push(Object { id, data, revision, kind, mode, name: name.to_owned(), world: world.to_cols_array(),
                flags, color, roughness, metallic, columns: cached.columns });
        }
        Ok(result)
    }
}

fn viewport_areas(engine:&NativeEngine,window:Option<Handle>,scoped:bool)->Vec<viewport::Area> {
    use viewport::overlay as o;
    let Some(areas)=engine.screen_active(window).and_then(|screen|engine.collection_items(screen,"areas").ok()) else {return Vec::new();};
    areas.into_iter().enumerate().filter_map(|(index,area)| {
        let handle=engine.ptr(area,"spaces.active").ok()??;
        let space=engine.value(handle).ok()?;
        if space.ty()!="View3D" {return None;}
        let region=engine.screen_space_window_region(handle).ok().flatten();
        let mut view=region.and_then(|region|engine.ptr(region,"data").ok().flatten())
            .and_then(|view|engine.value(view).ok()).map(|view|viewport::SavedView {
                rotation:view.floats("viewquat"),offset:view.floats("ofs"),distance:view.float("dist"),
                lens:space.float("lens"),clip:[space.float("clip_start"),space.float("clip_end")],
                perspective:view.int("persp") as u8,
            });
        let mirror=(space.int("flag")&(1<<4)!=0).then(||engine.xr_sample()).filter(|xr|xr.ready);
        if let Some(xr)=mirror {
            let distance=1.;
            let center=xr.viewer.position-xr.viewer.rotation*glam::Vec3::Z*distance;
            let rotation=xr.viewer.rotation.conjugate();
            view=Some(viewport::SavedView {rotation:[rotation.w,rotation.x,rotation.y,rotation.z],offset:(-center).to_array(),
                distance,lens:xr.focal_length,clip:xr.clip,perspective:1});
        }
        let flag=space.int("overlay.flag");
        let mut overlay=space.int("gridflag") as u16&31
            | u16::from(space.int("flag2")&(1<<2)==0)*o::ENABLED
            | u16::from(flag&(1<<1)==0)*o::CURSOR
            | u16::from(flag&(1<<9)==0)*o::EXTRAS
            | u16::from(flag&(1<<10)==0)*o::ORIGINS
            | u16::from(space.int("flag")&(1<<11)!=0)*o::OUTLINE
            | u16::from(space.int("gizmo_flag")&1==0)*o::GIZMOS
            | u16::from(space.int("overlay.edit_flag")&(1<<7)!=0)*o::FACE_DOTS
            | u16::from(flag&(1<<8)==0)*o::BONES
            | u16::from(flag&(1<<5)==0)*o::TEXT
            | u16::from(space.int("flag")&(1<<15)!=0)*o::ORIGINS_ALL;
        if mirror.is_some() {overlay&=!o::GIZMOS;}
        let shading=match space.int("shading.type") {2=>0,4=>2,6=>3,_=>1};
        let xray=if shading==0 {
            (space.int("shading.flag")&(1<<8)!=0).then(||space.float("shading.xray_alpha_wire"))
        } else {
            (space.int("shading.flag")&(1<<1)!=0).then(||space.float("shading.xray_alpha"))
        };
        let modal=region.and_then(|region|engine.screen_modal(region));
        let placement=modal.and_then(|state| match &state.data {
            ba_core::dom::screen_session::ScreenModalData::Placement(p) if p.stage>0=>Some(viewport::Placement {
                stage:p.stage,initial_pixel:state.initial_pixel,origin:p.origin,axes:p.axes,base:p.base,centered:p.centered,fixed:p.fixed,
            }),
            _=>None,
        });
        use ba_core::dom::screen_session::ScreenModalData;
        let (teleporting,review_dof)=match modal.map(|state|&state.data) {
            Some(ScreenModalData::Navigation {teleport,..})=>(teleport.is_some(),None),
            Some(ScreenModalData::CaptureReview {dof,..})=>(false,Some(*dof)),
            _=>(false,None),
        };
        Some(viewport::Area {index:index as u32,token:scoped.then(||area.token()),view,shading,overlay,grid:space.float("grid"),
            subdivisions:space.int("gridsubdiv") as u32,xray,modal:modal.map(|state|state.operator.to_owned()),placement,teleporting,review_dof})
    }).collect()
}

fn edit_flags(selection:i64,hidden:i64)->u8 {
    u8::from(selection&1!=0)*viewport::ELEMENT_SELECTED|u8::from(hidden!=0)*viewport::ELEMENT_HIDDEN
}

fn weight_color(weight:f32)->[f32;4] {
    let t=weight.clamp(0.0,1.0)*4.0;
    let [r,g,b]=match t as u32 {
        0=>[0.0,t,1.0],1=>[0.0,1.0,2.0-t],2=>[t-2.0,1.0,0.0],_=>[1.0,4.0-t,0.0],
    };
    [r,g,b,1.0]
}

fn paint_colors(mesh:&ba_blend::mesh::Mesh, mode:u32, name:&str, group:Option<u32>)->Option<ColorAttribute> {
    if mode&(2|4)!=0 {
        mesh.colors.iter().find(|color|color.name==name).or_else(||name.is_empty().then(||mesh.colors.first()).flatten()).cloned()
    } else if mode&8!=0 {
        let values=(0..mesh.positions.len()).map(|i| {
            let weight=group.and_then(|g|mesh.weights.get(i)?.iter().find(|&&(idx,_)|idx==g).map(|&(_,w)|w)).unwrap_or(0.0);
            weight_color(weight)
        }).collect();
        Some(ColorAttribute {name:String::new(),domain:MeshDomain::Point,values})
    } else {None}
}

fn geometry(engine: &NativeEngine, object: Value<'_>, handle: Option<ba_core::dom::Handle>, kind: u16, mode: u32) -> Result<Draw, String> {
    let mut out = Draw::default();
    if kind == 0 {
        let size = object.float("empty_drawsize").abs();
        let axes = [Vec3::X, Vec3::Y, Vec3::Z];
        match object.int("empty_drawtype") {
            3 => out.circle(Vec3::ZERO,Vec3::X,Vec3::Y,size),
            5 => out.bounds([[-size,-size,-size],[-size,-size,size],[-size,size,size],[-size,size,-size],
                             [size,-size,-size],[size,-size,size],[size,size,size],[size,size,-size]]),
            6 => for i in 0..3 {out.circle(Vec3::ZERO,axes[i],axes[(i+1)%3],size);},
            7 => {
                out.circle(-Vec3::Z*size,Vec3::X,Vec3::Y,size);
                for axis in [Vec3::X,Vec3::Y,Vec3::NEG_X,Vec3::NEG_Y] {
                    out.polyline([(Vec3::Z*size).to_array(),((axis-Vec3::Z)*size).to_array()],false);
                }
            }
            8 => {out.polyline([[-size,-size,0.],[size,-size,0.],[size,size,0.],[-size,size,0.]],true);}
            1 | 4 => {
                let indices: &[usize] = if object.int("empty_drawtype")==4 {&[2]} else {&[0,1,2]};
                for &i in indices {
                    let tip=axes[i]*size;
                    for axis in [axes[(i+1)%3],axes[(i+2)%3]] {
                        let base=tip*0.72;
                        out.polyline([(base+axis*size*0.14).to_array(),tip.to_array(),(base-axis*size*0.14).to_array()],false);
                    }
                    out.polyline([[0.;3],tip.to_array()],false);
                }
            }
            _ => for axis in axes {out.polyline([(-axis*size).to_array(),(axis*size).to_array()],false);},
        }
        return Ok(out);
    }
    let Some(data) = object.follow("data") else { return Ok(out); };
    let file = engine.document();
    match kind {
        1 if mode & (1|2|4|8) != 0 || object.int("dt") <= 2 || data.int("faces_num").max(data.int("totpoly")) == 0 => {
            out.sculpt=mode&2!=0;
            let name=data.string("active_color_attribute");
            let group=if mode&8!=0 {handle.and_then(|h|engine.vertex_group_active_index(h).ok())
                .and_then(|i|u32::try_from(i).ok())} else {None};
            if mode&(2|4|8)!=0 && (object.ptr("modifiers.first")!=0 || data.ptr("key")!=0)
                && let Some(h)=handle
                && let Ok(Some(evaluated))=engine.object_polygon_mesh_in(h,true,&mut Vec::new(),None)
                && !evaluated.authored {
                let mesh=&evaluated.mesh;
                out.colors=paint_colors(mesh,mode,name,group);
                mesh.positions.as_ref().clone_into(&mut out.points);
                mesh.face_offsets.as_ref().clone_into(&mut out.offsets);
                mesh.corner_verts.as_ref().clone_into(&mut out.corners);
                out.edges.extend(mesh.edges.iter().map(|e|e.map(|i|i as u32)));
                return Ok(out);
            }
            // Solid edit drawing derives its normals from the rendered triangles.
            // A modifier may still require the fully evaluated authored normals.
            let isolated_edit=mode&1!=0 && object.ptr("modifiers.first")==0;
            let mut mesh=if isolated_edit {file.mesh_for_edit(data.old())} else {file.mesh(data.old())}
                .map_err(|e|e.to_string())?;
            out.colors=paint_colors(&mesh,mode,name,group);
            if let Some(h)=handle.filter(|_|out.sculpt) {
                use ba_core::dom::MeshAttributeDomain::{Face,Point};
                out.sculpt_masks=engine.mesh_paint_float_column(h,".sculpt_mask",Point).map_err(|e|e.to_string())?.unwrap_or_default();
                for (slot,name,domain) in [(0,".hide_vert",Point),(2,".hide_poly",Face)] {
                    if let Some(values)=engine.mesh_paint_int_column(h,name,domain,true).map_err(|e|e.to_string())? {
                        out.flags[slot]=values.into_iter().map(|hidden|u8::from(hidden!=0)*viewport::ELEMENT_HIDDEN).collect();
                    }
                }
            }
            if let Some(h) = handle.filter(|_| mode & 1 != 0) {
                if let Some(points)=engine.object_edit_cage_positions(h,&mesh).map_err(|e|e.to_string())? {
                    mesh.positions=points.into();
                }
                out.flags=engine.mesh_edit_draw_flags(h).map_err(|e|e.to_string())?;
            }
            out.face_mesh(mesh);
        }
        2..=4 => {
            if mode & 1 == 0 {
                let mesh=if kind==4 {
                    let path=engine.file_path();
                    ba_blend::font::tessellate(file,object.old(),std::path::Path::new(&path).parent(),None)
                } else {ba_blend::curves::tessellate(file,data.old())};
                if let Some(mesh)=mesh {out.face_mesh(mesh);}
            }
            if out.points.is_empty() {
                let (owner,list)=data.follow("editnurb").map_or((data,"nurb"),|v|(v,"nurbs"));
                for spline in owner.list(list) {
                    if spline.int("hide")!=0 {continue;}
                    let u=spline.int("pntsu").max(0) as usize;
                    let v=spline.int("pntsv").max(1) as usize;
                    let cyclic=spline.int("flagu")&1!=0;
                    let start=out.points.len() as u32;
                    if spline.ptr("bezt")!=0 {
                        for k in spline.array("bezt").take(u) {
                            let base=out.points.len() as u32;
                            let coords=k.floats::<9>("vec");
                            out.points.extend(coords.as_chunks::<3>().0.iter().copied());
                            out.edges.extend([[base,base+1],[base+1,base+2]]);
                            if base!=start {out.edges.push([base-2,base+1]);}
                            out.flags[0].extend(["f1","f2","f3"].map(|f|edit_flags(k.int(f),k.int("hide"))));
                        }
                        if cyclic && out.points.len()>start as usize+3 {out.edges.push([out.points.len() as u32-2,start+1]);}
                    } else {
                        for (i,k) in spline.array("bp").take(u.saturating_mul(v)).enumerate() {
                            out.points.push(k.floats::<4>("vec")[..3].try_into().unwrap());
                            out.flags[0].push(edit_flags(k.int("f1"),k.int("hide")));
                            let at=start+i as u32;
                            if i%u!=0 {out.edges.push([at-1,at]);}
                            else if cyclic && u>2 {out.edges.push([at,at+u as u32-1]);}
                            if i>=u {out.edges.push([at-u as u32,at]);}
                            else if spline.int("flagv")&1!=0 && v>2 {out.edges.push([at,at+(u*(v-1)) as u32]);}
                        }
                    }
                }
                out.flags[1]=out.edges.iter().map(|&[a,b]| {
                    let (a,b)=(out.flags[0].get(a as usize).copied().unwrap_or(2),out.flags[0].get(b as usize).copied().unwrap_or(2));
                    (a&b&1)|((a|b)&2)
                }).collect();
            }
        }
        5 => {
            if mode & 1 == 0 {
                if let Some(mesh)=ba_blend::metaballs::tessellate(file,data.old()) {out.face_mesh(mesh);}
            } else {
                for element in data.list("elems") {
                    let center = Vec3::from_array(["x","y","z"].map(|axis|element.float(axis)));
                    let radius = element.float("rad");
                    for (a,b) in [(Vec3::X,Vec3::Y),(Vec3::X,Vec3::Z),(Vec3::Y,Vec3::Z)] {out.circle(center,a,b,radius);}
                }
            }
        }
        10 => {
            let light = data.int("type");
            if light==4 {
                let x=data.float("area_size")*0.5;
                let shape=data.int("area_shape");
                let y=if matches!(shape,1|5) {data.float("area_sizey")*0.5}else{x};
                if matches!(shape,4|5) {
                    out.polyline((0..48).map(|i| {let a=i as f32*std::f32::consts::TAU/48.0;[a.cos()*x,a.sin()*y,0.0]}),true);
                } else {out.polyline([[-x,-y,0.],[x,-y,0.],[x,y,0.],[-x,y,0.]],true);}
            } else if light==2 {
                let r=(data.float("spotsize")*0.5).tan();
                out.circle(Vec3::NEG_Z,Vec3::X,Vec3::Y,r);
                for axis in [Vec3::X,Vec3::Y,Vec3::NEG_X,Vec3::NEG_Y] {
                    out.polyline([[0.;3],(axis*r-Vec3::Z).to_array()],false);
                }
            } else if light==1 {
                out.polyline([[0.;3],[0.,0.,-1.]],false);
            } else {
                let radius=data.float("radius");
                if radius>0.0 {for (a,b) in [(Vec3::X,Vec3::Y),(Vec3::X,Vec3::Z),(Vec3::Y,Vec3::Z)] {out.circle(Vec3::ZERO,a,b,radius);}}
            }
        }
        11 => {
            let size=data.float("drawsize").max(f32::EPSILON);
            let camera=engine.active_scene().and_then(|h|engine.value(h)).ok();
            let aspect=camera.map_or(16.0/9.0,|scene| {
                let w=scene.int("r.xsch").max(1) as f32 * scene.float("r.xasp").max(f32::EPSILON);
                let h=scene.int("r.ysch").max(1) as f32 * scene.float("r.yasp").max(f32::EPSILON);
                w/h
            });
            let width=if data.int("type")==1 {size} else {size*data.float("sensor_x").max(1.0)/data.float("lens").max(1.0)};
            let x=width*0.5; let y=x/aspect;
            let corners=[[-x,-y,-size],[x,-y,-size],[x,y,-size],[-x,y,-size]];
            out.polyline(corners,true);
            for p in corners {out.polyline([[0.;3],p],false);}
            out.polyline([[-x,y,-size],[0.0,y*1.6,-size],[x,y,-size]],false);
        }
        22 => {
            let data=data.follow("editlatt").and_then(|edit|edit.follow("latt")).unwrap_or(data);
            let [u, v, w] = ["pntsu", "pntsv", "pntsw"].map(|field| data.int(field).max(0) as usize);
            let n = u.checked_mul(v).and_then(|n| n.checked_mul(w)).unwrap_or(0);
            for point in data.array("def").take(n) {
                out.points.push(point.floats("vec"));
                out.flags[0].push(edit_flags(point.int("f1"),point.int("hide")));
            }
            if u != 0 && v != 0 && w != 0 {
                for i in 0..out.points.len() {
                    for (present, step) in [(i % u + 1 < u, 1), (i / u % v + 1 < v, u), (i / (u * v) + 1 < w, u * v)] {
                        if present && i + step < out.points.len() { out.edges.push([i as u32, (i + step) as u32]); }
                    }
                }
            }
        }
        25 if mode&1!=0 && data.ptr("edbo")!=0 => {
            for bone in data.follow("edbo").into_iter().flat_map(|v|v.list("")) {
                let flag=bone.int("flag");
                let head=Vec3::from_array(bone.floats("head"));
                let delta=Vec3::from_array(bone.floats("tail"))-head;
                let basis=Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(delta.to_array(),bone.float("roll")));
                let mut matrix=Mat4::from_mat3(basis);
                matrix.w_axis=head.extend(1.0);
                let drawtype=bone.int("drawtype");
                let drawtype=if drawtype<0 {data.int("drawtype")} else {drawtype};
                let hide=flag&(1<<10);
                out.bone(matrix,delta.length(),drawtype,[edit_flags(flag>>1,hide),edit_flags(flag>>2,hide)],edit_flags(flag,hide));
            }
        }
        25 => {
            let evaluated = handle.and_then(|h| engine.evaluated_bone_matrices(h).ok());
            let by_name: HashMap<_, _> = evaluated.iter().flat_map(|p| p.bones.iter()).map(|bone| (bone.name.as_str(), bone.matrix)).collect();
            if let Some(rig) = file.armatures().find(|a| a.old == data.old()) {
                for bone in rig.bones {
                    let matrix=by_name.get(bone.name.as_str()).copied().unwrap_or_else(||Mat4::from_cols_array_2d(&bone.rest));
                    let drawtype=file.get(bone.old).map_or(-1,|bone|bone.int("drawtype"));
                    let drawtype=if drawtype<0 {data.int("drawtype")} else {drawtype};
                    let flag=i64::from(bone.flag);
                    let hide=flag&(1<<6);
                    out.bone(matrix,bone.length,drawtype,[edit_flags(flag>>1,hide),edit_flags(flag>>2,hide)],edit_flags(flag,hide));
                }
            }
        }
        27 => {
            if mode&1==0 && let Some(mesh)=ba_blend::strands::tessellate(file,data.old()) {
                out.face_mesh(mesh);
            } else if let Some(curves)=ba_blend::strands::control_geometry(data,usize::MAX).map_err(|e|e.to_string())? {
                let flag=|name:&str, i:usize| curves.attributes.iter().find(|a|a.name==name)
                    .and_then(|a| {
                        let i=if a.single {0} else {i};
                        match &a.values {
                            ba_blend::mesh::AttributeValues::Bool(values)=>values.get(i).copied(),
                            ba_blend::mesh::AttributeValues::Float(values)=>values.get(i).map(|&v|v>0.0),
                            _=>None,
                        }
                    });
                let selection=curves.attributes.iter().find(|a|a.name==".selection");
                let mut start=0;
                for (strand,&end) in curves.ends.iter().enumerate() {
                    let cyclic=flag("cyclic",strand).unwrap_or(false);
                    out.polyline(curves.positions[start..end].iter().copied(),cyclic);
                    if mode&1!=0 {
                        out.flags[0].extend((start..end).map(|i| {
                            let index=if selection.is_some_and(|a|a.per_spline) {strand} else {i};
                            u8::from(flag(".selection",index).unwrap_or(true))
                        }));
                    }
                    start=end;
                }
            }
        }
        28 => { if let Some((points, _)) = ba_blend::strands::point_cloud_points(file, data.old()) { out.points = points; } }
        29 => {
            if let Some(points)=handle.and_then(|h|engine.object_bound_box(h,true).ok()) && points.iter().any(|p|*p!=points[0]) {
                out.bounds(points);
            }
        }
        30 => {
            if let Some(root) = data.follow("root_group") {
                for layer in gp::nodes(root) {
                    if layer.ty() != gp::LAYER { continue; }
                    let Some(frame) = gp::frame_at(layer, engine.frame()) else { continue; };
                    let Some(drawing) = gp::drawing_at(data, frame.index) else { continue; };
                    let Some(offsets) = gp::offsets(drawing) else { continue; };
                    let Some(position) = gp::attributes(drawing, gp::GEOMETRY).find(|a| a.name == "position") else { continue; };
                    let [a,b,c]=layer.floats("rotation");
                    let matrix=Mat4::from_scale_rotation_translation(Vec3::from_array(layer.floats("scale")),
                        Quat::from_euler(EulerRot::XYZ,a,b,c),Vec3::from_array(layer.floats("translation")));
                    let cyclic=gp::attr(drawing,gp::GEOMETRY,"cyclic");
                    for (stroke,pair) in offsets.windows(2).enumerate() {
                        let closed=cyclic.and_then(|a|a.element(stroke)).and_then(|b|b.first()).is_some_and(|&v|v!=0);
                        out.polyline((pair[0]..pair[1]).filter_map(|i| position.float::<3>(i))
                            .map(|p|matrix.transform_point3(Vec3::from_array(p)).to_array()),closed);
                    }
                }
            }
        }
        _ => {}
    }
    Ok(out)
}
