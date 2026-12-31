use super::freestyle_stroke::{Sample, Styled};
use crate::blend_bridge::freestyle_graph as shader;
use ba_scene_graph::{Id, Mesh, Scene};
use glam::{DVec2, Vec2};

const EPS: f64 = 1e-5;

#[derive(Clone, Copy)]
struct Vertex {
    xy: DVec2,
    rgba: [f32;4],
    u: f32,
    tip: [f32;2],
}

struct Strip { vertices: Vec<Vertex>, slot: u32 }

#[derive(Default)]
pub(super) struct StrokeMeshes {
    groups: [Vec<Strip>; 2],
}

impl StrokeMeshes {
    pub(super) fn push(&mut self, mut stroke: Styled, material: u32, textured: bool, spacing: f32, height: u32) {
        if stroke.points.len() < 2 { return; }
        add_caps(&mut stroke);
        let points = &stroke.points;
        let positions: Vec<_> = points.iter().map(|p| DVec2::new(f64::from(p.xy.x), f64::from(height)-f64::from(p.xy.y))).collect();
        let last = positions.len()-1;
        let trace_path = std::env::var_os("BA_FREESTYLE_TRACE_GEOMETRY");
        let normalized = |v: DVec2| if v.length() > EPS { v.normalize() } else { v };
        let mut pairs = Vec::with_capacity(points.len());
        for (i,&p) in positions.iter().enumerate() {
            let before = p-positions[i.saturating_sub(1)];
            let after = positions[(i+1).min(last)]-p;
            let a = normalized(before);
            let b = normalized(after);
            let x = a.perp();
            let y = b.perp();
            // StrokeRep stores the positive strip normal first, including
            // at endpoints. Both UV layers and triangle winding depend on it.
            let offsets = [f64::from(points[i].right), -f64::from(points[i].left)];
            let pair = offsets.map(|offset| {
                if i == 0 { return p+y*offset; }
                if i == last { return p+x*offset; }
                let z = normalized(x+y);
                let t = a.perp_dot(b);
                let corner = if t.abs() > EPS { x*offset + a*((y-x).perp_dot(b)*offset/t) } else { y*offset };
                if before.length() < EPS || after.length() < EPS || corner.length() > offset.abs()*2.
                    || !corner.is_finite() || z.dot(b).abs() < 0.05
                { p+z*offset } else { p+corner }
            });
            pairs.push(pair);
        }
        for side in 0..2 {
            let mut start = None;
            for i in 0..last {
                let backwards = (pairs[i+1][side]-pairs[i][side]).dot(normalized(positions[i+1]-positions[i])) < -EPS;
                if backwards { start.get_or_insert(i); }
                else if let Some(start) = start.take() { collapse(&mut pairs[start..=i],side); }
            }
            if let Some(start) = start { collapse(&mut pairs[start..last],side); }
        }
        let thickness = |slice: &[Sample]| slice.iter().map(|p| p.left+p.right).sum::<f32>() / slice.len() as f32;
        let width = (spacing * thickness(if points.len()>2 { &points[1..last] } else { points })).max(f32::EPSILON);
        let total = stroke.length/width;
        let tiles = total.round();
        let factor = if total > 0. { (tiles+0.5)/total } else { 1. };
        let start_tip = points[0].arc == 0.;
        let end_tip = points[last].arc == stroke.length;
        let mut vertices = Vec::with_capacity(points.len()*2 + if textured { 8 } else { 0 });
        let mut previous: Option<([DVec2;2],Sample)> = None;
        let mut emit = |pair: [DVec2; 2], sample: Sample, region: u8, phase: f32| {
            let tip = match region {
                0 => [[phase,-0.5],[phase,-1.]],
                1 => [[phase-0.25,0.],[phase-0.25,-0.5]],
                _ => [[0.5+phase-tiles,-0.5],[0.5+phase-tiles,-1.]],
            };
            vertices.extend([0,1].map(|side| Vertex { xy:pair[side], rgba:sample.rgba, u:sample.arc/width,tip:tip[side] }));
        };
        for (pair,sample) in pairs.into_iter().zip(points.iter().copied()) {
            let phase = sample.arc / width * factor;
            let region = |x| if start_tip && x <= 0.25 { 0 } else if end_tip && x > tiles+0.25 { 2 } else { 1 };
            if textured && let Some((prev_pair,prev)) = previous {
                let prior = prev.arc/width*factor;
                for (transition,from,to) in [(0.25,0,1),(tiles+0.25,1,2)] {
                    if (from == 0 && !start_tip) || (to == 2 && !end_tip) { continue; }
                    if prior <= transition && transition < phase {
                        let t = (transition-prior)/(phase-prior);
                        let at = prev.lerp(sample,t);
                        let xy = [0,1].map(|k| prev_pair[k].lerp(pair[k],f64::from(t)));
                        emit(xy,at,from,transition);
                        emit(xy,at,to,transition);
                    }
                }
            }
            emit(pair,sample,region(phase),phase);
            previous = Some((pair,sample));
        }
        if let Some(path) = trace_path {
            use std::io::Write as _;
            let rows: Vec<_> = points.iter().zip(&positions).map(|(p,xy)| [
                xy.x,xy.y,f64::from(p.left),f64::from(p.right),f64::from(p.rgba[0]),
                f64::from(p.rgba[1]),f64::from(p.rgba[2]),f64::from(p.rgba[3]),f64::from(p.arc),
            ]).collect();
            let strip: Vec<_> = vertices.iter().map(|v| [v.xy.x,v.xy.y,f64::from(v.u),
                f64::from(v.tip[0]),f64::from(v.tip[1])]).collect();
            if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(log,"{}",serde_json::json!({"points":rows,"strip":strip}));
            }
        }
        self.groups[usize::from(textured)].push(Strip { vertices,slot:material });
    }

    pub(super) fn pack(self, scene: &mut Scene, size: [u32;2], slots: Vec<Id>) -> anyhow::Result<bool> {
        let visible = |tri: &[Vertex]| {
            ![0,1].into_iter().any(|axis| tri.iter().all(|v| v.xy[axis]<0.) ||
                tri.iter().all(|v| v.xy[axis]>f64::from(size[axis])))
        };
        let mut count = 0usize;
        for strip in self.groups.iter().flatten() {
            let mut last = false;
            for tri in strip.vertices.windows(3) {
                let next = visible(tri);
                count += if next { if last { 1 } else { 3 } } else { 0 };
                last = next;
            }
        }
        if count == 0 { return Ok(false); }
        let dz = (0.9 / count as f32).min(1e-5);
        let mut depth = 0.1+dz;
        for (group,strips) in self.groups.into_iter().enumerate() {
            if strips.is_empty() { continue; }
            let id = [0x70 + group as u8;16];
            let (mut positions,mut indices,mut material) = (Vec::new(),Vec::new(),Vec::new());
            let (mut colors,mut opacity,mut along,mut tips,mut active) = (Vec::new(),Vec::new(),Vec::new(),Vec::new(),Vec::new());
            for strip in strips {
                let mut previous = false;
                for (i,tri) in strip.vertices.windows(3).enumerate() {
                    if !visible(tri) { previous = false; continue; }
                    for vertex in &tri[if previous { 2 } else { 0 }..] {
                        positions.push([vertex.xy.x as f32,vertex.xy.y as f32,-depth]);
                        depth += dz;
                    }
                    previous = true;
                    let end = u32::try_from(positions.len())?;
                    let order = if i % 2 != 0 { [2,0,1] } else { [2,1,0] };
                    indices.push(order.map(|offset| end-3+offset as u32));
                    material.push(strip.slot);
                    for j in order {
                        let vertex = tri[j];
                        let quantize = |v: f32| (v.clamp(0.,1.)*255.).round()/255.;
                        let alpha = quantize(vertex.rgba[3]);
                        let rgb = |c| srgb(quantize(ba_blend::mesh::linear_to_srgb(c)));
                        colors.push([rgb(vertex.rgba[0]),rgb(vertex.rgba[1]),rgb(vertex.rgba[2]),alpha]);
                        let a = srgb(alpha);
                        opacity.push([a,a,a,1.]);
                        if group != 0 {
                            along.push([vertex.u,if j.wrapping_add(i)%2==0 { 0. } else { -1. },0.,1.]);
                            tips.push([vertex.tip[0],vertex.tip[1],0.,1.]);
                            active.push(vertex.tip);
                        }
                    }
                }
            }
            if indices.is_empty() { continue; }
            let faces = indices.len();
            let mesh = Mesh { positions:positions.into(), indices:indices.into(), tri_material:material.into(),
                tri_flags:vec![0; faces].into(), uv:active.into(), slots:slots.clone(), ..Mesh::default() };
            let channels = [(shader::COLOR,true,colors.as_slice()),(shader::ALPHA,true,opacity.as_slice()),
                (shader::UV[0],true,along.as_slice()),(shader::UV[1],true,tips.as_slice())];
            shader::vertex_data(scene,id,&mesh,&channels[..if group == 0 { 2 } else { 4 }]);
            let mut entity = ba_scene_graph::Entity::new(id);
            entity.geometry = id;
            entity.name = scene.resources.string(if group == 0 { "Freestyle Strokes" } else { "Freestyle Textured Strokes" })?;
            scene.entities.insert(id,entity);
            scene.meshes.insert(id,mesh);
        }
        Ok(true)
    }
}

pub(super) fn render(engine: &super::NativeEngine, mut target: Scene, [width,height]: [u32;2],
    samples: u32, cycles: bool, device: &str, sidecar: &crate::blend_bridge::BlendSidecar,
    source: ba_blend::Value<'_>,
) -> super::Result<Vec<[f32;4]>> {
    let camera = [0x7f;16];
    let mut entity = ba_scene_graph::Entity::new(camera);
    entity.transform[3] = width as f32 * 0.5;
    entity.transform[7] = height as f32 * 0.5;
    entity.transform[11] = 1.;
    target.entities.insert(camera,entity);
    target.cameras.insert(camera,ba_scene_graph::Camera {
        entity:camera,projection:2,fit:0,lens_mm:50.,sensor_x_mm:36.,sensor_y_mm:24.,
        shift_x:0.,shift_y:0.,ortho_scale:width.max(height) as f32,near:0.1,far:100.,
        focus_m:0.,fstop:0.,aperture_ratio:1.,blade_rotation:0.,blades:0,options:ba_scene_graph::NULL,
    });
    target.frame = source.int("r.cfra") as i32;
    target.render.width = width;
    target.render.height = height;
    target.render.samples = samples;
    target.render.camera = camera;
    let snapshot = target.build().map_err(anyhow::Error::from)?;
    let cancel = engine.cancel_token();
    let cancelled = cancel.counter();
    if cycles {
        use crate::cycles_live::{LiveConfig,LiveRenderer};
        use std::{path::PathBuf,sync::Arc,time::{Duration,Instant}};
        let store = crate::store::SceneStore::new(snapshot);
        let snapshot = store.head();
        let config = LiveConfig::new(PathBuf::new(),width,height,vec![samples])
            .with_device(device);
        let live = LiveRenderer::start_idle(&store,config)?;
        let request = live.submit_render(Arc::clone(&snapshot),width,height,vec![samples],false)?;
        let deadline = Instant::now()+Duration::from_secs(300);
        loop {
            if cancel.counter() != cancelled { return Err(super::ShimError::invalid("The render was cancelled")); }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() { return Err(super::ShimError::invalid("Freestyle render timed out")); }
            match live.recv_request_timeout(request,left.min(Duration::from_millis(50))) {
                Ok(frame) if frame.samples_done >= samples => return Ok(frame.linear),
                Ok(_) => {}
                Err(error) if error.to_string() == "timed out waiting for live frame" => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    use crate::eevee;
    let camera = super::snapshot_camera(&snapshot,width,height)?;
    let mut materials = vec![[0;16]];
    let mut groups = vec![0];
    let mut normals = Vec::new();
    let mut face_sources = Vec::new();
    let mesh = super::super::preview_mesh_inner(&snapshot,None,Some(&mut materials),Some(&mut groups),
        None,Some(&mut normals),Some(&mut face_sources))?;
    let film = eevee::render(&mesh,&snapshot,&materials,&[],camera,eevee::Options {
        size:[width as usize,height as usize],samples,gpu:false,workbench:None,groups:&groups,
        transparent:true,hash_stroke_alpha:source.string("r.engine") == "BLENDER_EEVEE",
        background:glam::Vec3::ZERO,studio_environment:None,scene_lights:false,shadow_rays:1,
        vertex_colors:&[],normals:&normals,face_sources:&face_sources,
        object_media:&eevee::ObjectMedia::new(&snapshot,false)?,capture:&std::sync::OnceLock::new(),raster_cache:None,
        clipping:&[],textures:&eevee::workbench::TextureBindings::default(),trace:None,
        passes:&[],motion:None,shutter:None,mist:[0.;3],denoise_weight_roughness:false,
        ao:eevee::AoOptions::read(source,None),
        volume_range:[camera.near,camera.far],volume_samples:1,
        volume_distribution:0.8,volume_tile_size:8,volume_self_shadow:false,light_threshold:0.01,
        workbench_aa:false,filter_radius:source.float("r.gauss"),exposure:0.,aperture:None,
    }, sidecar, || cancel.counter()!=cancelled)?;
    Ok(film.pixels)
}

fn srgb(v: f32) -> f32 {
    if v <= 0.04045 { v/12.92 } else { ((v+0.055)/1.055).powf(2.4) }
}

fn collapse(points: &mut [[DVec2;2]], side: usize) {
    let p = points.iter().map(|p| p[side]).sum::<DVec2>() / points.len() as f64;
    for point in points { point[side] = p; }
}

fn add_caps(stroke: &mut Styled) {
    if !matches!(stroke.caps,2 | 3) { return; }
    let first = stroke.points[0];
    let last = stroke.points[stroke.points.len()-1];
    let a = (first.xy-stroke.points[1].xy).normalize_or_zero();
    let b = (last.xy-stroke.points[stroke.points.len()-2].xy).normalize_or_zero();
    let round = stroke.caps == 2;
    let cap = |p: Sample, dir: Vec2| {
        let width = p.left+p.right;
        let n = if round { (width as usize).max(5) } else { 1 };
        (1..=n).map(move |i| {
            let t = i as f32/n as f32;
            let taper = if round { (1.-((i+1) as f32/n as f32).min(1.).powi(2)).sqrt() } else { 1. };
            Sample { xy:p.xy+dir*width*if round { t } else { 0.5 }, left:p.left*taper,right:p.right*taper,..p }
        })
    };
    let previous = std::mem::take(&mut stroke.points);
    stroke.points.extend(cap(first,a).rev());
    stroke.points.extend(previous);
    stroke.points.extend(cap(last,b));
    let mut previous = stroke.points[0].xy;
    let mut arc = 0.;
    for point in &mut stroke.points {
        arc += point.xy.distance(previous);
        previous = point.xy;
        point.arc = arc;
    }
    stroke.length = arc;
}
