use ba_blend::codec::BlockPayload;
use ba_protocol::transport::{self, Stream};
use ba_ui_rpc::binary::Camera;
use ba_ui_rpc::bku2::{self, BlobPayload, BlobSliceReq, BsgMeshRef, ChunkAssembler, Control, Frame, GetBlobs, H, Hello, InboundFrame, PriorityScheduler, SceneStateBody, StateFrame, Topic};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Write};
use std::net::Shutdown;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::Duration;

#[derive(Clone)]
pub(super) struct Bytes(BlockPayload);

impl Bytes {
    fn owned(bytes: Vec<u8>) -> Self { Self(bytes.into()) }
    pub fn len(&self) -> usize { self.0.len() }
    pub fn read_at(&self, offset: usize, bytes: &mut [u8]) -> Option<()> {
        self.0.read_at(offset, bytes)
    }
    pub fn visit_dirty_pages(&self, base: &Self, visit: impl FnMut(std::ops::Range<usize>) -> bool) -> Option<bool> {
        self.0.visit_dirty_pages(&base.0, visit)
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] { &self.0 }
}

fn position(bytes: &[u8; 12]) -> io::Result<Vec3> {
    let p = Vec3::from_array(bytes.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes));
    if p.is_finite() { Ok(p) } else { Err(invalid("Non-finite viewport position")) }
}

const BOUNDS_GROUP: usize = 12 * 512;

struct BoundsTree {
    bounds: [Vec3; 2],
    children: Option<[Arc<Self>; 2]>,
}

impl BoundsTree {
    fn leaf(column: &Bytes, group: usize) -> io::Result<Arc<Self>> {
        let mut scratch = [0; BOUNDS_GROUP];
        let offset = group * BOUNDS_GROUP;
        let bytes = &mut scratch[..(column.len() - offset).min(BOUNDS_GROUP)];
        column.read_at(offset, bytes).expect("validated position group");
        let mut bounds = [Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)];
        for row in bytes.as_chunks::<12>().0 {
            let p = position(row)?;
            bounds = [bounds[0].min(p), bounds[1].max(p)];
        }
        Ok(Arc::new(Self { bounds, children: None }))
    }

    fn parent(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        Arc::new(Self { bounds: [left.bounds[0].min(right.bounds[0]), left.bounds[1].max(right.bounds[1])],
            children: Some([left, right]) })
    }

    fn build(column: &Bytes, start: usize, end: usize) -> io::Result<Arc<Self>> {
        if end - start <= 1 { return Self::leaf(column, start); }
        let mid = (start + end) / 2;
        Ok(Self::parent(Self::build(column, start, mid)?, Self::build(column, mid, end)?))
    }

    fn patch(tree: &Arc<Self>, column: &Bytes, start: usize, end: usize, dirty: &[usize]) -> io::Result<Arc<Self>> {
        if dirty.is_empty() { return Ok(tree.clone()); }
        let Some([left, right]) = &tree.children else { return Self::leaf(column, start); };
        let mid = (start + end) / 2;
        let split = dirty.partition_point(|&i| i < mid);
        Ok(Self::parent(Self::patch(left, column, start, mid, &dirty[..split])?,
            Self::patch(right, column, mid, end, &dirty[split..])?))
    }

    fn update(tree: &Arc<Self>, base: &Bytes, current: &Bytes) -> io::Result<Option<Arc<Self>>> {
        let mut dirty = Vec::new();
        let complete = current.visit_dirty_pages(base, |range| {
            dirty.extend(range.start / BOUNDS_GROUP..range.end.div_ceil(BOUNDS_GROUP));
            true
        });
        if complete != Some(true) { return Ok(None); }
        dirty.sort_unstable();
        dirty.dedup();
        Self::patch(tree, current, 0, current.len().div_ceil(BOUNDS_GROUP), &dirty).map(Some)
    }
}

#[cfg(test)]
#[test]
fn sparse_bounds_keep_untouched_extreme_and_shrink_changed_groups() {
    let mut bytes = vec![0; 3 * BOUNDS_GROUP];
    bytes[0..4].copy_from_slice(&(-3f32).to_le_bytes());
    bytes[BOUNDS_GROUP..BOUNDS_GROUP+4].copy_from_slice(&8f32.to_le_bytes());
    bytes[2*BOUNDS_GROUP..2*BOUNDS_GROUP+4].copy_from_slice(&7f32.to_le_bytes());
    let base = Bytes::owned(bytes);
    let tree = BoundsTree::build(&base, 0, 3).unwrap();
    let mut edited = base.clone();
    edited.0.write_at(BOUNDS_GROUP, &6f32.to_le_bytes()).unwrap();
    let bounds = BoundsTree::update(&tree, &base, &edited).unwrap().unwrap().bounds;
    assert_eq!(bounds, [Vec3::new(-3., 0., 0.), Vec3::new(7., 0., 0.)]);
}

pub(super) struct Mesh {
    pub columns: [Bytes; 4],
    pub hashes: [H; 4],
    pub vertices: u32,
    pub indices: u32,
    pub corner_normals: bool,
    pub bounds: [Vec3; 2],
    bounds_tree: Arc<BoundsTree>,
}

pub(super) struct Object {
    pub id: u64,
    pub name: String,
    pub world: Mat4,
    pub mesh: H,
    pub color: [f32; 4],
    pub mode: u32,
    pub flags: u8,
}

#[derive(Default)]
pub(super) struct Scene {
    pub revision: u64,
    geometry:Arc<Geometry>,
    pub camera: Option<Camera>,
    pub cursor: Vec3,
    pub select_mode: u8,
    pub ready: bool,
    pub mode_transfer: Option<(bku2::viewport::ModeTransfer,std::time::Instant)>,
    pub areas: Vec<bku2::viewport::Area>,
    pub rulers: Vec<bku2::viewport::Ruler>,
}

#[derive(Default)]
pub(super) struct Geometry {
    pub meshes:HashMap<H,Arc<Mesh>>,
    pub objects:Vec<Object>,
    pub details:Vec<Detail>,
}

impl Scene {
    pub(super) fn same_geometry(&self,other:&Self)->bool{
        Arc::ptr_eq(&self.geometry,&other.geometry)
    }

    /// Object selection does not change the solid color or depth of an ordinary
    /// mesh. Any geometry, draw mode or non-mesh selection change needs a new pass.
    pub(super) fn same_solid_image(&self, other:&Self) -> bool {
        use bku2::viewport::{ACTIVE,SELECTED};
        if self.mode_transfer.is_some() || other.mode_transfer.is_some() || self.select_mode!=other.select_mode {return false;}
        if self.same_geometry(other) {return true;}
        let ignored=ACTIVE|SELECTED;
        self.objects.len()==other.objects.len()
            && self.objects.iter().zip(&other.objects).all(|(a,b)|
                a.id==b.id && a.mesh==b.mesh && a.world==b.world && a.color==b.color
                    && a.mode==b.mode && (a.flags^b.flags)&!ignored==0)
            && self.details.len()==other.details.len()
            && self.details.iter().zip(&other.details).all(|(a,b)|{
                let [a,b]=[&a.object,&b.object];
                a.id==b.id && a.kind==b.kind && a.world==b.world && a.mode==b.mode
                    && a.color==b.color && a.columns==b.columns
                    && ((a.flags^b.flags)&!ACTIVE==0
                        || a.kind==1 && a.mode==0 && a.columns[0].bytes==0 && (a.flags^b.flags)&!ignored==0)
            })
    }
}

impl std::ops::Deref for Scene {
    type Target=Geometry;
    fn deref(&self)->&Geometry{&self.geometry}
}

pub(super) struct Detail {
    pub object: bku2::viewport::Object,
    pub columns: [Bytes; 9],
    edit_index: Option<Arc<OnceLock<Option<super::edit_preview::Index>>>>,
}

impl Detail {
    /// Patch tools alone need polygon incidence. Showing an edit cage or
    /// starting a position transform must not wait for it.
    pub fn edit_index(&self) -> Option<&super::edit_preview::Index> {
        self.edit_index.as_ref()?.get_or_init(||super::edit_preview::Index::new(self)).as_ref()
    }
}

#[derive(Default)]
struct State {
    socket: Option<Stream>,
    snapshot: Option<Arc<Scene>>,
    error: Option<Arc<str>>,
}

#[derive(Clone)]
pub(super) struct Feed(Arc<Mutex<State>>);

impl Drop for State {
    fn drop(&mut self) {
        if let Some(socket) = &self.socket {
            transport::interrupt(socket, Shutdown::Both);
        }
    }
}

impl Feed {
    pub fn connect(path:PathBuf,token:Option<String>,window:Option<u64>,wake:Weak<egui::Context>)->Self {
        let inner = Arc::new(Mutex::new(State::default()));
        let weak = Arc::downgrade(&inner);
        std::thread::spawn(move || {
            if let Err(err)=stream(&path,token,window,&weak,&wake) {
                if let Some(inner) = weak.upgrade() {
                    inner.lock().unwrap().error = Some(Arc::from(err.to_string()));
                    if let Some(ctx)=wake.upgrade(){ctx.request_repaint_of(egui::ViewportId::ROOT);}
                }
            }
        });
        Self(inner)
    }

    pub fn latest(&self) -> (Option<Arc<Scene>>, Option<Arc<str>>) {
        let state = self.0.lock().unwrap();
        (state.snapshot.clone(), state.error.clone())
    }
}

fn invalid(message: &'static str) -> io::Error { io::Error::new(io::ErrorKind::InvalidData, message) }

struct Wire {
    socket: Stream,
    out: PriorityScheduler,
    input: ChunkAssembler,
}

impl Wire {
    fn send(&mut self, frame: Frame) -> io::Result<()> {
        self.out.enqueue(&frame)?;
        while let Some(chunk) = self.out.pop_next_chunk()? {
            chunk.write_to(&mut self.socket)?;
        }
        Ok(())
    }

    fn receive(&mut self) -> io::Result<InboundFrame> {
        loop {
            #[cfg(unix)]
            let (header, payload, fd) = bku2::recv_chunk_unix(&self.socket)?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            #[cfg(not(unix))]
            let (header, payload) = bku2::read_chunk_plain(&mut self.socket)?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            let frame = self.input.push_chunk(header, &payload, #[cfg(unix)] fd)?;
            if let Some(frame) = frame { return Ok(frame); }
        }
    }
}

fn columns(record: &BsgMeshRef) -> [(H, usize); 4] {
    [(record.pos_hash, record.pos_len as usize), (record.norm_hash, record.norm_len as usize),
     (record.idx_hash, record.idx_len as usize), (record.edge_hash, record.edge_len as usize)]
}

fn handshake(mut socket: Stream, token: Option<String>) -> io::Result<(Wire, u32)> {
    let caps = bku2::CAP_BSG1_SLABS | bku2::CAP_VIEWPORT | bku2::CAP_VIEWPORT_CORNER_NORMALS | bku2::CAP_VIEWPORT_COLUMN_PATCHES;
    #[cfg(unix)]
    let caps = {
        // On systems without kernel seals, the immutable region contract also
        // relies on a trusted local publisher with no remaining writable alias.
        ba_protocol::resident::check_peer(&socket)?;
        caps | bku2::CAP_REGION_FD
    };
    socket.set_write_timeout(Some(Duration::from_secs(30)))?;
    socket.write_all(&bku2::MAGIC)?;
    let mut wire = Wire { socket, out: PriorityScheduler::new(), input: ChunkAssembler::new() };
    let mut hello = Hello::new(caps, token.map_or_else(Vec::new, String::into_bytes));
    hello.inline_limit = 32 * 1024;
    wire.send(Frame::Hello(hello))?;
    let Frame::Hello(hello) = wire.receive()?.frame else { return Err(invalid("Expected viewport handshake")); };
    hello.validate_version_and_schema()?;
    Ok((wire, hello.caps & caps))
}

pub(super) struct Endpoint {
    pub path: PathBuf,
    pub token: Option<String>,
}

pub(super) fn render(endpoint: Arc<Endpoint>, request: bku2::viewport::Render,wake:egui::Context) -> mpsc::Receiver<Result<(u64, ba_ui_rpc::qoi::QoiImage), String>> {
    let (out, result) = mpsc::channel();
    std::thread::spawn(move || {
        let rendered = (|| {
            let socket = transport::connect(&endpoint.path).map_err(|e|e.to_string())?;
            let (mut wire, caps) = handshake(socket, endpoint.token.clone()).map_err(|e|e.to_string())?;
            if caps & bku2::CAP_VIEWPORT == 0 { return Err("Session does not support viewport rendering".to_owned()); }
            let action = bku2::ActionCall::ViewportRender(request).into_action(1, 0, Topic::CyclesLive, 0, None).map_err(|e|e.to_string())?;
            wire.send(Frame::Action(action)).map_err(|e|e.to_string())?;
            loop {
                if let Frame::Reply(reply) = wire.receive().map_err(|e|e.to_string())?.frame {
                    if let Some((_, error)) = reply.error { return Err(error); }
                    let bytes = reply.value.ok_or("No viewport render returned")?;
                    let image = ba_ui_rpc::qoi::decode_rgba8(&bytes).map_err(|e|e.to_string())?;
                    return Ok((reply.rev, image));
                }
            }
        })();
        let _ = out.send(rendered);
        wake.request_repaint_of(egui::ViewportId::ROOT);
    });
    result
}

fn stream(path:&Path,token:Option<String>,window:Option<u64>,state:&Weak<Mutex<State>>,wake:&Weak<egui::Context>)->io::Result<()> {
    let socket = transport::connect(path)?;
    let Some(inner) = state.upgrade() else { return Ok(()); };
    inner.lock().unwrap().socket = Some(socket.try_clone()?);
    drop(inner);
    let (mut wire, caps) = handshake(socket, token)?;
    if caps & bku2::CAP_BSG1_SLABS == 0 { return Err(invalid("Session does not provide BSG1 slabs")); }
    let extended = caps & bku2::CAP_VIEWPORT != 0;
    if !extended&&window.is_some(){return Err(invalid("Session does not provide window viewport state"));}
    let subject=if extended{bku2::viewport::window_subject(window)}else{String::new()};
    wire.send(Frame::Control(Control::Subscribe { topic: Topic::Scene, subject, max_hz: 0, base_rev: 0 }))?;

    let mut cached = HashMap::<H, Bytes>::new();
    let mut previous = HashMap::<H, Arc<Mesh>>::new();
    let mut details = HashMap::<u64, bku2::viewport::Object>::new();
    let mut render_objects = HashMap::<String,(Mat4,H,[f32;4])>::new();
    let mut queued = VecDeque::<StateFrame>::new();
    let empty = Bytes::owned(Vec::new());
    let mut sequence: u64 = 0;
    let mut edit_indices=HashMap::<([H;3],u32),(u64,Arc<OnceLock<Option<super::edit_preview::Index>>>)>::new();
    let mut edit_epoch=0u64;
    let mut geometry=Arc::new(Geometry::default());
    loop {
        let frame = match queued.pop_front() {
            Some(frame) => frame,
            None => match wire.receive()?.frame {
                Frame::State(frame) if frame.topic == Topic::Scene => frame,
                _ => continue,
            },
        };
        let mut changed=!extended;
        let (scene, cursor, select_mode, full, mode_transfer,areas,rulers,column_patches) = if extended {
            let payload = bku2::viewport::State::decode(&frame.body)?;
            changed=payload.full||!payload.objects.is_empty()||!payload.removed.is_empty();
            if payload.full { details.clear(); }
            for id in payload.removed { details.remove(&id); }
            for object in payload.objects { details.insert(object.id, object); }
            (payload.scene, Vec3::from_array(payload.cursor), payload.select_mode, payload.full,
                payload.mode_transfer.map(|transfer|(transfer,std::time::Instant::now())),payload.areas,payload.rulers,payload.column_patches)
        } else {
            (SceneStateBody::decode(&frame.body)?, Vec3::ZERO, 1, true,None,Vec::new(),Vec::new(),Vec::new())
        };
        if full {render_objects.clear();}
        let delta=scene.delta;
        changed|=!delta.objects.is_empty()||!delta.removed.is_empty()||!scene.mesh_records.is_empty();
        if !changed{
            let Some(inner)=state.upgrade() else{return Ok(());};
            inner.lock().unwrap().snapshot=Some(Arc::new(Scene{revision:frame.rev,geometry:geometry.clone(),
                camera:delta.camera,cursor,select_mode,ready:true,mode_transfer,areas,rulers}));
            if let Some(ctx)=wake.upgrade(){ctx.request_repaint_of(egui::ViewportId::ROOT);}
            continue;
        }
        for id in delta.removed {
            render_objects.remove(delta.strings.get(id as usize).ok_or_else(||invalid("Unknown removed viewport object"))?);
        }
        for object in delta.objects {
            let name=delta.strings.get(object.name as usize).ok_or_else(||invalid("Unknown viewport object"))?;
            match (object.visible,object.hash,object.matrix) {
                (true,Some(mesh),Some(world))=>{render_objects.insert(name.clone(),(Mat4::from_cols_array(&world),mesh,object.color.unwrap_or([0.55,0.55,0.55,1.0])));},
                _=>{render_objects.remove(name);},
            }
        }
        let live_meshes: HashSet<_> = render_objects.values().map(|v|v.1).collect();
        let known_bounds: HashMap<_, _> = previous.values().map(|m| (m.hashes[0], m.bounds_tree.clone())).collect();
        let known_indices: HashSet<_> = previous.values().map(|m| (m.hashes[2], m.vertices)).collect();
        previous.retain(|h,_|live_meshes.contains(h));
        let mut needed: HashMap<H, usize> = scene.mesh_records.iter().flat_map(columns).filter(|(_, len)| *len != 0).collect();
        needed.extend(details.values().flat_map(|object| object.columns)
            .filter(|c| c.bytes != 0).map(|c| (c.hash, c.bytes as usize)));
        needed.extend(previous.values().flat_map(|m|m.hashes.into_iter().zip(m.columns.each_ref().map(|b|b.len()))));
        let small_inline_bytes = frame.inline.iter().map(|blob| blob.data.len()).sum::<usize>();
        for blob in frame.inline {
            if needed.get(&blob.hash) == Some(&blob.data.len()) {
                cached.entry(blob.hash).or_insert_with(|| Bytes::owned(blob.data));
            }
        }
        let started = super::perf_enabled().then(std::time::Instant::now);
        let mut patched_bounds = HashMap::new();
        let mut patch_bytes = 0;
        if caps & bku2::CAP_VIEWPORT_COLUMN_PATCHES != 0 {
            use bku2::viewport::COLUMN_PATCH_PAGE;
            for patch in column_patches {
                patch_bytes += patch.pages.iter().map(|(_, bytes)| bytes.len()).sum::<usize>();
                let Some(&len) = needed.get(&patch.target) else { continue };
                let Some(base) = cached.get(&patch.base).filter(|base| base.len() == len) else { continue };
                if cached.contains_key(&patch.target)
                    || patch.pages.iter().any(|(offset, bytes)| bytes.len() != len.saturating_sub(*offset as usize).min(COLUMN_PATCH_PAGE))
                {
                    continue;
                }
                let mut column = base.clone();
                for (offset, bytes) in patch.pages {
                    column.0.replace_page(offset as usize, bytes).ok_or_else(|| invalid("Viewport patch page overruns column"))?;
                }
                if let Some(tree) = known_bounds.get(&patch.base).filter(|_| len.is_multiple_of(12))
                    && let Some(bounds) = BoundsTree::update(tree, base, &column)?
                {
                    patched_bounds.insert(patch.target, bounds);
                }
                cached.insert(patch.target, column);
            }
        }
        // A Unix fd maps the whole immutable column, even when only its first
        // slice was requested. Keep socket fallback bounded in case allocation
        // of the shared region fails in the publisher or the peer is older.
        const SLICE:usize=4*1024*1024;
        let region_fds=caps&bku2::CAP_REGION_FD!=0;
        let range=|hash,len:usize,start:usize| (start..len).step_by(SLICE).map(move |offset|
            BlobSliceReq{hash,offset:offset as u64,len:(len-offset).min(SLICE) as u64});
        let mut slices:VecDeque<_>=needed.iter().filter(|(h,_)|!cached.contains_key(*h))
            .flat_map(|(&hash,&len)|range(hash,len,0).take(if region_fds{1}else{usize::MAX})).collect();
        let(mut inline_bytes,mut mapped_bytes)=(small_inline_bytes + patch_bytes,0usize);
        let mut partial=HashMap::<H,Vec<u8>>::new();
        while !slices.is_empty() {
            let items:Vec<_>=slices.drain(..slices.len().min(4)).collect();
            let mut outstanding:HashMap<_,_>=items.iter().map(|i|((i.hash,i.offset),i.len as usize)).collect();
            sequence+=1;
            wire.send(Frame::GetBlobs(GetBlobs{req_id:sequence,prio:bku2::PRIO_BULK,items}))?;
            while !outstanding.is_empty() {
                let inbound=wire.receive()?;
                match inbound.frame {
                    Frame::State(s) if s.topic==Topic::Scene=>queued.push_back(s),
                    Frame::BlobData(reply) if reply.req_id==sequence=>{
                        let size=outstanding.remove(&(reply.hash,reply.offset)).ok_or_else(||invalid("Unexpected viewport slab slice"))?;
                        let len=needed[&reply.hash];
                        if reply.total_len!=len as u64 || reply.encoding!=bku2::ENCODING_RAW {
                            return Err(invalid("Incorrect viewport slab descriptor"));
                        }
                        match reply.payload {
                            BlobPayload::Inline(data)=>{
                                if data.len()!=size {return Err(invalid("Incorrect viewport slab size"));}
                                inline_bytes+=size;
                                if size==len {
                                    cached.insert(reply.hash,Bytes::owned(data));
                                }else if !cached.contains_key(&reply.hash) {
                                    let offset=reply.offset as usize;
                                    let bytes=partial.entry(reply.hash).or_insert_with(||vec![0;len]);
                                    bytes[offset..offset+size].copy_from_slice(&data);
                                    if region_fds&&offset==0 {
                                        slices.extend(range(reply.hash,len,size));
                                    }
                                }
                            }
                            #[cfg(unix)]
                            BlobPayload::RegionFd{map_len,slice_offset,slice_len} if region_fds=>{
                                if map_len!=len as u64||slice_offset!=reply.offset||slice_len!=size as u64 {
                                    return Err(invalid("Incorrect shared viewport slab descriptor"));
                                }
                                let fd=inbound.scm_fd.ok_or_else(||invalid("Missing shared viewport slab descriptor"))?;
                                if let std::collections::hash_map::Entry::Vacant(entry)=cached.entry(reply.hash) {
                                    // SAFETY: the same-user local daemon publishes only retired write
                                    // mappings; Region also checks anonymous backing and Linux seals.
                                    let region=unsafe{ba_scene_graph::lease::Region::from_file(fd.into())}?;
                                    entry.insert(Bytes(BlockPayload::from_mapped(Arc::new(region.map(len)?))));
                                    partial.remove(&reply.hash);
                                    slices.retain(|item|item.hash!=reply.hash);
                                    mapped_bytes+=len;
                                }
                            }
                            _=>return Err(invalid("Viewport slab was not delivered")),
                        }
                    }
                    _=>{}
                }
            }
        }
        cached.extend(partial.into_iter().map(|(hash,bytes)|(hash,Bytes::owned(bytes))));
        if let Some(started)=started.filter(|_| inline_bytes + mapped_bytes != 0) {
            eprintln!("BA_VIEWPORT_TRANSFER rev={} us={} inline={inline_bytes} mapped={mapped_bytes} patch={patch_bytes}",frame.rev,started.elapsed().as_micros());
        }
        cached.retain(|h, _| needed.contains_key(h));
        for record in scene.mesh_records {
            let corner_normals = record.vertices & bku2::BSG_CORNER_NORMALS != 0;
            let vertices = record.vertices & !bku2::BSG_CORNER_NORMALS;
            if previous.contains_key(&record.mesh_hash) || vertices == 0 || record.triangles == 0 { continue; }
            let descriptors = columns(&record);
            let count = record.triangles.checked_mul(3).ok_or_else(|| invalid("Mesh index count overflow"))?;
            let normals_count = if corner_normals { count } else { vertices };
            if (corner_normals && caps & bku2::CAP_VIEWPORT_CORNER_NORMALS == 0)
                || record.pos_len as u64 != 12 * vertices as u64
                || record.norm_len as u64 != 12 * normals_count as u64
                || record.idx_len as u64 != 4 * count as u64 || record.edge_len != record.triangles {
                return Err(invalid("Inconsistent viewport mesh columns"));
            }
            let [positions, normals, indices, edges] = descriptors.map(|(h, _)| cached[&h].clone());
            let bounds_tree = if let Some(tree) = known_bounds.get(&record.pos_hash).or_else(|| patched_bounds.get(&record.pos_hash)) {
                tree.clone()
            } else {
                BoundsTree::build(&positions, 0, positions.len().div_ceil(BOUNDS_GROUP))?
            };
            let bounds = bounds_tree.bounds;
            if !known_indices.contains(&(record.idx_hash, vertices))
                && indices.chunks_exact(4).any(|b| u32::from_le_bytes(b.try_into().unwrap()) >= vertices)
            {
                return Err(invalid("Viewport face references a missing vertex"));
            }
            previous.insert(record.mesh_hash, Arc::new(Mesh { columns: [positions, normals, indices, edges],
                hashes: descriptors.map(|(h, _)| h), vertices, indices: count, corner_normals, bounds, bounds_tree }));
        }
        let by_name:HashMap<_,_>=details.values().map(|object|(object.name.as_str(),object)).collect();
        let mut objects:Vec<_>=render_objects.iter().filter_map(|(name,&(world,mesh,color))| {
            let detail=by_name.get(name.as_str());
            let (id,mode,flags,color)=detail.map_or((0,0,bku2::viewport::VISIBLE,color),|o|(o.id,o.mode,o.flags,o.color));
            (flags&bku2::viewport::VISIBLE!=0 && previous.contains_key(&mesh)).then(||Object {id,name:name.clone(),world,mesh,color,mode,flags})
        }).collect();
        objects.sort_unstable_by(|a,b|(a.mesh,a.id,&a.name).cmp(&(b.mesh,b.id,&b.name)));
        let Some(inner) = state.upgrade() else { return Ok(()); };
        edit_epoch=edit_epoch.wrapping_add(1);
        let mut details:Vec<_>=details.values().map(|object| {
            let mut detail=Detail {object:object.clone(),edit_index:None,
                columns:object.columns.map(|column|if column.bytes==0 {empty.clone()} else {cached[&column.hash].clone()})};
            if object.flags&bku2::viewport::VISIBLE!=0 && object.kind==1 && object.mode&1!=0 {
                let key=([1,2,3].map(|i|object.columns[i].hash),object.columns[0].bytes);
                detail.edit_index=match edit_indices.entry(key) {
                    std::collections::hash_map::Entry::Occupied(mut entry)=>{
                        let (epoch,index)=entry.get_mut();
                        *epoch=edit_epoch;
                        Some(index.clone())
                    }
                    std::collections::hash_map::Entry::Vacant(entry)=>
                        Some(entry.insert((edit_epoch,Arc::new(OnceLock::new()))).1.clone()),
                };
            }
            detail
        }).collect();
        edit_indices.retain(|_,(epoch,_)|*epoch==edit_epoch);
        details.sort_unstable_by_key(|o|o.object.id);
        geometry=Arc::new(Geometry{meshes:previous.clone(),objects,details});
        inner.lock().unwrap().snapshot=Some(Arc::new(Scene{revision:frame.rev,geometry:geometry.clone(),
            camera:delta.camera,cursor,select_mode,ready:true,mode_transfer,areas,rulers}));
        if let Some(ctx)=wake.upgrade(){ctx.request_repaint_of(egui::ViewportId::ROOT);}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bku2::viewport::{ACTIVE,SELECTED,VISIBLE};

    fn scene(kind:u16,mode:u32,flags:u8,location:Vec3) -> Scene {
        let id=1;
        let world=Mat4::from_translation(location);
        let color=[0.6,0.6,0.6,1.0];
        let object=bku2::viewport::Object {id,data:2,revision:1,kind,mode,name:"Target".into(),
            world:world.to_cols_array(),flags,color,roughness:0.5,metallic:0.,columns:Default::default()};
        let detail=Detail {object,columns:std::array::from_fn(|_|Bytes::owned(Vec::new())),edit_index:None};
        let objects=(kind==1).then(||Object{id,name:"Target".into(),world,mesh:[3;32],color,mode,flags})
            .into_iter().collect();
        Scene {select_mode:1,geometry:Arc::new(Geometry {objects,details:vec![detail],..Geometry::default()}),..Scene::default()}
    }

    #[test]
    fn solid_frame_cache_accepts_only_safe_selection_change() {
        let before=scene(1,0,VISIBLE,Vec3::ZERO);
        let after=scene(1,0,VISIBLE|SELECTED|ACTIVE,Vec3::ZERO);
        assert!(before.same_solid_image(&after));
        assert!(!before.same_solid_image(&scene(1,0,VISIBLE|SELECTED,Vec3::X)));
        assert!(!before.same_solid_image(&scene(1,1,VISIBLE|SELECTED,Vec3::ZERO)));
        assert!(!before.same_solid_image(&scene(1,0,SELECTED,Vec3::ZERO)));
        let before=scene(11,0,VISIBLE,Vec3::ZERO);
        let after=scene(11,0,VISIBLE|SELECTED,Vec3::ZERO);
        assert!(!before.same_solid_image(&after));
    }
}
