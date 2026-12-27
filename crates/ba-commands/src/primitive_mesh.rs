use ba_core::dom::{Handle, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine, Result, mesh::MeshGeometry};
use glam::{Vec2, Vec3};

pub(crate) fn face_edges(faces: &[Vec<i32>], edges: &mut Vec<[i32; 2]>) {
    let mut seen: rustc_hash::FxHashSet<_> = edges.iter().map(|&[a,b]| [a.min(b),a.max(b)]).collect();
    for face in faces {
        for (&a,&b) in face.iter().cycle().skip(face.len()-1).zip(face) {
            if a != b && seen.insert([a.min(b),a.max(b)]) { edges.push([a,b]); }
        }
    }
}

pub(crate) struct Shape {
    pub(crate) positions: Vec<[f32; 3]>,
    pub(crate) faces: Vec<Vec<i32>>,
    pub(crate) edges: Vec<[i32; 2]>,
    pub(crate) uvs: Vec<[f32; 2]>,
}

/// `keyed`: the edit mesh has shape keys, where Blender's subdivide adds the sphere projection twice.
pub(crate) fn ico_sphere(subdivisions: usize, radius: f32, calc_uvs: bool, keyed: bool) -> Shape {
    // The order and the atlas are from Blender's BMesh icosphere primitive.
    const V: [[f32;3];12] = [
        [0.,0.,-200.],[144.72,-105.144,-89.443],[-55.277,-170.128,-89.443],
        [-178.885,0.,-89.443],[-55.277,170.128,-89.443],[144.72,105.144,-89.443],
        [55.277,-170.128,89.443],[-144.72,-105.144,89.443],[-144.72,105.144,89.443],
        [55.277,170.128,89.443],[178.885,0.,89.443],[0.,0.,200.],
    ];
    const F: [[i32;3];20] = [
        [0,1,2],[1,0,5],[0,2,3],[0,3,4],[0,4,5],[1,5,10],[2,1,6],[3,2,7],[4,3,8],[5,4,9],
        [1,10,6],[2,6,7],[3,7,8],[4,8,9],[5,9,10],[6,10,11],[7,6,11],[8,7,11],[9,8,11],[10,9,11],
    ];
    const UV: [[[f32;2];3];20] = [
        [[0.181819,0.],[0.272728,0.157461],[0.090910,0.157461]],
        [[0.272728,0.157461],[0.363637,0.],[0.454546,0.157461]],
        [[0.909091,0.],[1.,0.157461],[0.818182,0.157461]],
        [[0.727273,0.],[0.818182,0.157461],[0.636364,0.157461]],
        [[0.545455,0.],[0.636364,0.157461],[0.454546,0.157461]],
        [[0.272728,0.157461],[0.454546,0.157461],[0.363637,0.314921]],
        [[0.090910,0.157461],[0.272728,0.157461],[0.181819,0.314921]],
        [[0.818182,0.157461],[1.,0.157461],[0.909091,0.314921]],
        [[0.636364,0.157461],[0.818182,0.157461],[0.727273,0.314921]],
        [[0.454546,0.157461],[0.636364,0.157461],[0.545455,0.314921]],
        [[0.272728,0.157461],[0.363637,0.314921],[0.181819,0.314921]],
        [[0.090910,0.157461],[0.181819,0.314921],[0.,0.314921]],
        [[0.818182,0.157461],[0.909091,0.314921],[0.727273,0.314921]],
        [[0.636364,0.157461],[0.727273,0.314921],[0.545455,0.314921]],
        [[0.454546,0.157461],[0.545455,0.314921],[0.363637,0.314921]],
        [[0.181819,0.314921],[0.363637,0.314921],[0.272728,0.472382]],
        [[0.,0.314921],[0.181819,0.314921],[0.090910,0.472382]],
        [[0.727273,0.314921],[0.909091,0.314921],[0.818182,0.472382]],
        [[0.545455,0.314921],[0.727273,0.314921],[0.636364,0.472382]],
        [[0.363637,0.314921],[0.545455,0.314921],[0.454546,0.472382]],
    ];
    let n=1usize << (subdivisions-1);
    let mut positions=Vec::with_capacity(10*n*n+2);
    positions.extend(V.map(|p| p.map(|x|x*(radius/200.))));
    let mut faces=Vec::with_capacity(20*n*n);
    faces.extend(F.into_iter().map(Vec::from));
    let mut edges=Vec::with_capacity(30*n*n);
    face_edges(&faces,&mut edges);
    if n==1 {
        let uvs=if calc_uvs { UV.into_iter().flatten().collect() } else { Vec::new() };
        return Shape {positions,edges,faces,uvs};
    }
    let mut uvs=Vec::with_capacity(if calc_uvs {60*n*n} else {0});
    if calc_uvs {uvs.resize(60,[0.;2]);}
    let mut chain=rustc_hash::FxHashMap::default();
    let split = |p: &mut Vec<[f32;3]>, a:i32,b:i32,i:usize,len:usize| {
        let v=Vec3::from_array(p[a as usize]).lerp(Vec3::from_array(p[b as usize]),i as f32/len as f32);
        let index=p.len() as i32;
        let s=v.normalize_or_zero()*radius;
        p.push((if keyed {2.*s-v}else{s}).to_array());
        index
    };
    let mut first=Vec::with_capacity(30*(n-1));
    for edge in &mut edges {
        let [a,b]=*edge;
        let start=positions.len() as i32;
        let mut prev=a;
        for i in 1..n {
            let j=split(&mut positions,a,b,i,n);
            first.push([prev,j]);
            prev=j;
        }
        *edge=[prev,b];
        chain.insert([a.min(b),a.max(b)],(a,start));
    }
    edges.extend(first);
    let boundary=|a:i32,b:i32,i:usize| {
        if i==0 {return a;}
        if i==n {return b;}
        let (from,start)=chain[&[a.min(b),a.max(b)]];
        start+(if from==a {i-1}else{n-i-1}) as i32
    };
    for f in (0..F.len()).rev() {
        let [a,b,c]=F[f];
        let [ua,ub,uc]=UV[f].map(Vec2::from_array);
        let mut rows=Vec::<Vec<(i32,Vec2)>>::with_capacity(n+1);
        rows.push(vec![(c,uc)]);
        for r in 1..n {
            let left=boundary(c,a,r);
            let right=boundary(c,b,r);
            let (u,v)=(uc.lerp(ua,r as f32/n as f32),uc.lerp(ub,r as f32/n as f32));
            let mut row=Vec::with_capacity(r+1);
            row.push((left,u));
            let edge=edges.len();
            edges.push([left,right]);
            let mut prev=left;
            for j in 1..r {
                let p=split(&mut positions,left,right,j,r);
                row.push((p,u.lerp(v,j as f32/r as f32)));
                edges.push([prev,p]);
                prev=p;
            }
            edges[edge]=[prev,right];
            row.push((right,v));
            rows.push(row);
        }
        rows.push((0..=n).map(|j|(boundary(a,b,j),ua.lerp(ub,j as f32/n as f32))).collect());
        let mut triangle=|t:[(i32,Vec2);3], original:bool| {
            let vertices=t.map(|(v,_)|v).to_vec();
            if original {
                faces[f]=vertices;
                if calc_uvs {uvs[3*f..3*f+3].copy_from_slice(&t.map(|(_,uv)|uv.to_array()));}
            } else {
                faces.push(vertices);
                if calc_uvs {uvs.extend(t.map(|(_,uv)|uv.to_array()));}
            }
        };
        triangle([rows[n][0],rows[n][1],rows[n-1][0]],true);
        for r in 0..n-1 {
            triangle([rows[r+1][0],rows[r+1][1],rows[r][0]],false);
        }
        for i in 1..n {
            for j in 0..i {
                let (left,right,below)=(rows[i][j],rows[i][j+1],rows[i+1][j+1]);
                edges.extend([[left.0,below.0],[right.0,below.0]]);
                triangle([left,below,right],false);
                triangle([below,rows[i+1][j+2],right],false);
            }
        }
    }
    Shape {positions,edges,faces,uvs}
}

/// The mesh `primitive_ico_sphere_add(radius=1)` leaves.
pub(crate) fn icosphere_mesh(engine: &mut NativeEngine, mesh: Handle) -> ba_core::dom::Result<()> {
    let shape = ico_sphere(2, 1., true, false);
    write_shape(engine, mesh, shape, true, true, Some(0))
}

pub(crate) fn write_shape(
    engine: &mut NativeEngine,
    mesh: Handle,
    shape: Shape,
    calc_uvs: bool,
    bmesh_primitive: bool,
    active_face: Option<usize>,
) -> Result<()> {
    let mut face_offsets = Vec::with_capacity(shape.faces.len() + 1);
    let mut corner_verts = Vec::new();
    if !shape.faces.is_empty() {
        face_offsets.push(0);
        for face in &shape.faces {
            corner_verts.extend_from_slice(face);
            face_offsets.push(corner_verts.len() as i32);
        }
    }
    let geometry = MeshGeometry {
        positions: shape.positions,
        edges: shape.edges,
        sharp_face: vec![true; shape.faces.len()],
        face_offsets,
        corner_verts,
        uvs: if calc_uvs {
            shape.uvs
        } else {
            Vec::new()
        },
        ..MeshGeometry::default()
    };
    engine.mesh_replace(mesh, &geometry)?;
    if calc_uvs && geometry.uvs.is_empty() {
        engine.mesh_attribute_set(mesh,"UVMap",MeshAttributeDomain::Corner,MeshAttributeType::Float2,MeshAttributeValues::Floats(&[]))?;
    }
    if bmesh_primitive && !geometry.uvs.is_empty() {
        use MeshAttributeDomain::{Corner, Face};
        let zeros = vec![0; geometry.corner_verts.len()];
        for (name, domain, count) in [
            (".uv_select_vert", Corner, zeros.len()),
            (".uv_select_edge", Corner, zeros.len()),
            (".uv_select_face", Face, geometry.face_offsets.len() - 1),
        ] {
            engine.mesh_attribute_set(
                mesh, name, domain, MeshAttributeType::Bool, MeshAttributeValues::Ints(&zeros[..count]),
            )?;
        }
    }
    select_primitive(engine, mesh, active_face)?;
    Ok(())
}

fn select_primitive(e: &mut NativeEngine, mesh: Handle, active_face: Option<usize>) -> Result<()> {
    let mut state = e.mesh_edit_selection(mesh)?;
    state.flags.iter_mut().for_each(|f| f.fill(1));
    state.active_face = active_face;
    e.mesh_write_edit_selection(mesh, &state)
}
