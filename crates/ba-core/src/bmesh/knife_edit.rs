use super::*;

const PIXEL_EPS: f32 = 0.0001;

#[derive(Clone, Copy)]
struct Sample {
    cage: Vec3,
    authored: Vec3,
    triangle: Option<([usize;3],[f32;3])>,
}

#[derive(Clone, Copy)]
enum End { Vertex(usize), Edge(usize,f32), Face(Sample,Vec2) }

fn intersection([a,b]: [Vec2; 2], [c,d]: [Vec2; 2]) -> Option<(f32, f32)> {
    let (u,v) = (b-a,d-c);
    let det = u.perp_dot(v);
    if det == 0.0 { return None; }
    let (t,s) = ((c-a).perp_dot(v)/det,(c-a).perp_dot(u)/det);
    ((0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&s)).then_some((t,s))
}

fn intervals(polygon: &[Vec2], segment: [Vec2; 2], out: &mut Vec<f32>) {
    out.clear();
    out.extend([0.0,1.0]);
    for (&a,&b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
        if let Some((t,_)) = intersection(segment,[a,b]) { out.push(t); }
    }
    out.sort_unstable_by(f32::total_cmp);
    out.dedup_by(|a,b| (*b-*a).abs() * segment[0].distance(segment[1]) < PIXEL_EPS);
}

fn inside(polygon: &[Vec2], p: Vec2) -> bool {
    let mut yes = false;
    for (&a,&b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x-a.x)*(p.y-a.y)/(b.y-a.y)+a.x { yes = !yes; }
    }
    yes
}

fn classify(mesh: &Mesh, corners: &[Corner], polygon: &[Vec2], edges: &FxHashMap<Edge, usize>,
    xy: Vec2, sample: Sample, cage: impl Fn(usize)->Vec3) -> End {
    for (c,&p) in corners.iter().zip(polygon) {
        if xy.distance_squared(p) <= PIXEL_EPS*PIXEL_EPS
            && cage(c.vertex).abs_diff_eq(sample.cage, 8.0*f32::EPSILON*cage(c.vertex).abs().max_element().max(1.0)) {
            return End::Vertex(c.vertex);
        }
    }
    for i in 0..polygon.len() {
        let j = (i+1)%polygon.len();
        let a = polygon[i];
        let d = polygon[j]-a;
        let t=(xy-a).dot(d)/d.length_squared();
        if !(-PIXEL_EPS..=1.0+PIXEL_EPS).contains(&t) || (a+t*d).distance_squared(xy)>PIXEL_EPS*PIXEL_EPS { continue; }
        let edge=edges[&key(corners[i].vertex,corners[j].vertex)];
        let [u,v]=mesh.edges[edge].map(&cage);
        let d=v-u;
        let t=((sample.cage-u).dot(d)/d.length_squared()).clamp(0.0,1.0);
        let scale=u.abs().max(v.abs()).max_element().max(1.0);
        if u.lerp(v,t).distance(sample.cage)>16.0*f32::EPSILON*scale { continue; }
        if t==0.0 { return End::Vertex(mesh.edges[edge][0]); }
        if t==1.0 { return End::Vertex(mesh.edges[edge][1]); }
        return End::Edge(edge,t);
    }
    End::Face(sample,xy)
}

fn area_normal(corners: &[Corner], at: impl Fn(usize)->Vec3) -> Vec3 {
    let origin=at(corners[0].vertex);
    let mut normal=Vec3::ZERO;
    for ab in corners[1..].windows(2) { normal+=(at(ab[0].vertex)-origin).cross(at(ab[1].vertex)-origin); }
    normal.normalize_or_zero()
}

fn planar(corners: &[Corner], at: impl Fn(usize)->Vec3, normal: Vec3) -> bool {
    let p=at(corners[0].vertex);
    normal!=Vec3::ZERO && corners.iter().skip(1).all(|c| {
        let d=at(c.vertex)-p;
        normal.dot(d).abs() <= 8.0*f32::EPSILON*d.abs().max_element()
    })
}

struct FacePiece { triangle: Option<[usize;3]>, normal: Vec3, origin: Vec3 }

impl FacePiece {
    fn sample(&self, xy: Vec2, ray: impl Fn(Vec2)->(Vec3,Vec3), cage: impl Fn(usize)->Vec3, source: &[Vec3]) -> Option<Sample> {
        let (origin,dir)=ray(xy);
        let t=self.normal.dot(self.origin-origin)/self.normal.dot(dir);
        if !t.is_finite() { return None; }
        let p=origin+t*dir;
        if let Some(ids)=self.triangle {
            let [a,b,c]=ids.map(cage);
            let u=b-a;
            let v=c-a;
            let d=p-a;
            let n=u.cross(v);
            let l=n.length_squared();
            if l==0.0 { return None; }
            let b=d.cross(v).dot(n)/l;
            let c=u.cross(d).dot(n)/l;
            let w=[1.0-b-c,b,c];
            let authored=ids.into_iter().zip(w).map(|(i,w)| source[i]*w).sum();
            Some(Sample {cage:p,authored,triangle:Some((ids,w))})
        } else {
            Some(Sample {cage:p,authored:p,triangle:None})
        }
    }
}

fn prune_piece_vertices(sides:Vec<Edge>,aux:&[Option<usize>])->Vec<Edge> {
    if !aux.iter().any(Option::is_some) {return sides;}
    let mut graph=vec![Vec::new();aux.len()];
    let mut edges=FxHashMap::default();
    let mut rows:Vec<Option<Edge>>=Vec::new();
    for [a,b] in sides {
        if edges.contains_key(&key(a,b)) {continue;}
        let i=rows.len();
        edges.insert(key(a,b),i);
        rows.push(Some([a,b]));
        graph[a].push(i);
        graph[b].push(i);
    }
    for (v,_) in aux.iter().enumerate().filter(|(_,id)|id.is_some()) {
        let mut links=graph[v].iter().copied().filter_map(|i|rows[i].map(|[a,b]|(i,if a==v {b}else{a})));
        let (Some((i,a)),Some((j,b)),None)=(links.next(),links.next(),links.next()) else{continue;};
        rows[i]=None;
        rows[j]=None;
        edges.remove(&key(v,a));
        edges.remove(&key(v,b));
        if a==b||edges.contains_key(&key(a,b)) {continue;}
        let i=rows.len();
        edges.insert(key(a,b),i);
        rows.push(Some([a,b]));
        graph[a].push(i);
        graph[b].push(i);
    }
    rows.into_iter().flatten().collect()
}

pub struct KnifeGesture<'a, P, R, V> {
    pub paths: &'a [Vec<Vec2>],
    pub midpoint_flags: Option<&'a [Vec<bool>]>,
    pub coordinates: Option<&'a [[f32;3]]>,
    pub only_selected: bool,
    pub tag_inside: bool,
    pub select_mode: u8,
    pub project: P,
    pub ray: R,
    pub visible: V,
}

impl Mesh {
    pub fn knife_surface(&self, state: &EditSelection, coordinates: Option<&[[f32;3]]>, world: glam::Mat4)
        -> Result<(crate::dom::geom::bvh::TriBvh,Vec<usize>)>
    {
        use crate::dom::geom::bvh::TriBvh;
        let mut indices=Vec::new();
        let mut faces=Vec::new();
        let mut triangles=Vec::new();
        for (f,face) in self.faces.iter().enumerate() {
            if state.hidden[2][f]!=0 { continue; }
            crate::triangulate::triangles(face.corners.len(),|i| self.positions[face.corners[i].vertex].to_array(),&mut triangles)?;
            indices.extend(triangles.iter().map(|t| t.map(|j| face.corners[j].vertex as u32)));
            faces.extend(std::iter::repeat_n(f,triangles.len()));
        }
        let positions:Vec<_> = self.positions.iter().enumerate().map(|(i,&p)| {
            world.transform_point3(coordinates.map_or(p, |c| Vec3::from_array(c[i]))).to_array().map(f64::from)
        }).collect();
        Ok((TriBvh::build(&positions,&indices),faces))
    }

    pub fn knife_cut(
        &mut self,
        state: &mut EditSelection,
        gesture: KnifeGesture<'_, impl Fn(Vec3) -> Vec2, impl Fn(Vec2) -> (Vec3,Vec3),
            impl FnMut(Vec3,Vec2,&dyn Fn(usize)->bool)->bool>,
    ) -> Result<bool> {
        use crate::blend_bridge::interp_weights_poly;
        let KnifeGesture {paths,midpoint_flags,coordinates,only_selected,tag_inside,select_mode,project,ray,mut visible}=gesture;
        let segments:Vec<_>=paths.iter().enumerate().flat_map(|(i,p)| {
            p.windows(2).enumerate().filter_map(move |(j,s)| {
                let midpoint=midpoint_flags.is_some_and(|flags|flags[i][j+1]);
                (s[0].distance_squared(s[1])>=PIXEL_EPS*PIXEL_EPS).then_some(([s[0],s[1]],midpoint))
            })
        }).collect();
        let faces_len=self.faces.len();
        let verts_len=self.positions.len();
        let edge_uses=self.uses();
        let edge_ids=self.edges.iter().enumerate().map(|(i,&[a,b])| (key(a,b),i)).collect();
        let mut hits=FxHashMap::<usize,Vec<(f32,usize)>>::default();
        let mut edge_order=Vec::new();
        let mut next_hit=0;
        let mut nets=Vec::new();
        let mut clipped=Vec::<([Vec2;2],usize,usize)>::new();
        let mut events=Vec::new();
        let mut cut=FxHashSet::default();
        let mut triangles=Vec::new();
        let mut pieces=Vec::new();
        let mut new_cage=Vec::new();
        state.attach(self);
        let screen: Vec<_> = (0..verts_len).map(|i| project(coordinates.map_or(self.positions[i], |c| Vec3::from_array(c[i])))).collect();
        for f in 0..faces_len {
            if state.hidden[2][f]!=0 || only_selected && state.flags[2][f]==0 { continue; }
            let cage=|i| coordinates.map_or(self.positions[i], |c| Vec3::from_array(c[i]));
            let face=&self.faces[f];
            let polygon: Vec<_>=face.corners.iter().map(|c| screen[c.vertex]).collect();
            let lo=polygon.iter().copied().fold(Vec2::splat(f32::INFINITY),Vec2::min);
            let hi=polygon.iter().copied().fold(Vec2::splat(f32::NEG_INFINITY),Vec2::max);
            let overlaps=|[a,b]:[Vec2;2]| (a.min(b)-hi).max_element()<=0.0 && (lo-a.max(b)).max_element()<=0.0;
            if !segments.iter().any(|&(s,_)|overlaps(s)) { continue; }
            let normal=area_normal(&face.corners,cage);
            pieces.clear();
            if coordinates.is_none() && planar(&face.corners,cage,normal) {
                pieces.push(FacePiece {triangle:None,normal,origin:cage(face.corners[0].vertex)});
            } else {
                crate::triangulate::triangles(face.corners.len(),|j| self.positions[face.corners[j].vertex].to_array(),&mut triangles)?;
                for &t in &triangles {
                    let ids=t.map(|j| face.corners[j].vertex);
                    let [a,b,c]=ids.map(cage);
                    let n=(b-a).cross(c-a).normalize_or_zero();
                    if n!=Vec3::ZERO { pieces.push(FacePiece {triangle:Some(ids),normal:n,origin:a}); }
                }
            }
            clipped.clear();
            for (stroke,&([a,b],_)) in segments.iter().enumerate() {
                if !overlaps([a,b]) { continue; }
                for (i,piece) in pieces.iter().enumerate() {
                    let tri;
                    let xs=if let Some(t)=piece.triangle { tri=t.map(|v| screen[v]); &tri[..] } else { &polygon };
                    intervals(xs,[a,b],&mut events);
                    for w in events.windows(2) {
                        let midpoint=a.lerp(b,(w[0]+w[1])*0.5);
                        if !inside(xs,midpoint) {continue;}
                        let ends=[a.lerp(b,w[0]),a.lerp(b,w[1])];
                        if ends.into_iter().all(|xy|piece.sample(xy,&ray,cage,&self.positions).is_some_and(|p| {
                            let end=classify(self,&face.corners,&polygon,&edge_ids,xy,p,cage);
                            let skip=|other:usize| match end {
                                End::Vertex(v)=>self.faces[other].corners.iter().any(|c|c.vertex==v),
                                End::Edge(e,_)=>{
                                    let [a,b]=self.edges[e];
                                    edge_uses.get(&key(a,b)).is_some_and(|row|row.iter().any(|&(f,_)|f==other))
                                }
                                End::Face(_,_)=>other==f,
                            };
                            visible(p.cage,xy,&skip)
                        })) {
                            clipped.push((ends,i,stroke));
                        }
                    }
                }
            }
            if clipped.is_empty() { continue; }
            let mut points=Vec::<(Vec2,Sample,End)>::new();
            let mut aux=Vec::new();
            let mut sides=Vec::new();
            for (i,&([a,b],piece,stroke)) in clipped.iter().enumerate() {
                let (stroke_ends,midpoint_snap)=segments[stroke];
                events.clear();
                events.extend([0.0,1.0]);
                for (j,&(other,piece2,_)) in clipped.iter().enumerate() {
                    if i!=j && piece==piece2 && let Some((t,_))=intersection([a,b],other) && t>0.0 && t<1.0 { events.push(t); }
                }
                events.sort_unstable_by(f32::total_cmp);
                let mut previous=None;
                for &t in &events {
                    let xy=a.lerp(b,t);
                    let Some(p)=pieces[piece].sample(xy,&ray,cage,&self.positions) else { continue; };
                    let tol=16.0*f32::EPSILON*p.cage.abs().max_element().max(1.0);
                    let mut end=classify(self,&face.corners,&polygon,&edge_ids,xy,p,cage);
                    if midpoint_snap && let End::Edge(edge,_)=end {end=End::Edge(edge,0.5);}
                    let piece_boundary=(t==0.||t==1.)&&matches!(end,End::Face(..))
                        &&pieces[piece].triangle.is_some()
                        &&stroke_ends.iter().all(|&q|q.distance_squared(xy)>PIXEL_EPS*PIXEL_EPS);
                    let temporary=piece_boundary.then_some(stroke);
                    let id=if let Some(id)=points.iter().position(|&(q,s,_)| q.distance_squared(xy)<=PIXEL_EPS*PIXEL_EPS && s.cage.abs_diff_eq(p.cage,tol)) {
                        if aux[id]!=temporary {aux[id]=None;}
                        id
                    }else{
                        points.push((xy,p,end));
                        aux.push(temporary);
                        points.len()-1
                    };
                    if let Some(a)=previous && a!=id { sides.push([a,id]); }
                    previous=Some(id);
                }
            }
            let sides=prune_piece_vertices(sides,&aux);
            let mut used=vec![false;points.len()];
            for &[a,b] in &sides {used[a]=true;used[b]=true;}
            let raw:Vec<_>=polygon.iter().map(|p| p.to_array()).collect();
            let source:Vec<_>=face.corners.iter().map(|c| c.vertex).collect();
            let ids:Vec<_>=points.into_iter().zip(used).map(|((_,_,end),used)| {
                if !used {return 0;}
                match end {
                End::Vertex(v)=>v,
                End::Edge(i,t)=> {
                    let row=hits.entry(i).or_insert_with(|| { edge_order.push(i); Vec::new() });
                    if let Some(j)=row.iter().position(|&(s,_)| (s-t).abs()<1e-6) { return usize::MAX-row[j].1; }
                    let serial=next_hit;
                    next_hit+=1;
                    row.push((t,serial));
                    usize::MAX-serial
                }
                End::Face(p,xy)=> {
                    if coordinates.is_some() { new_cage.push(p.cage); }
                    if let Some((ids,w))=p.triangle {
                        self.add_bary(&[(ids[0],w[0]),(ids[1],w[1]),(ids[2],w[2])],p.authored)
                    } else {
                        let weights=interp_weights_poly(&raw,xy.to_array());
                        let sources:Vec<_>=source.iter().copied().zip(weights).collect();
                        self.add_bary(&sources,p.authored)
                    }
                }
                }
            }).collect();
            nets.push((f,ids,sides));
        }
        let mut resolved=FxHashMap::default();
        for edge in edge_order {
            let row=hits.get_mut(&edge).unwrap();
            let [mut from,to]=self.edges[edge];
            let original=self.edges[edge];
            let [a,b]=original.map(|v| self.positions[v]);
            let radial=&edge_uses[&key(original[0],original[1])];
            let mut previous=0.0;
            row.sort_by(|a,b| a.0.total_cmp(&b.0));
            for &(t,serial) in row.iter() {
                let v=self.split_edge_radial(edge,from,(t-previous)/(1.0-previous),a.lerp(b,t),radial);
                if let Some(c)=coordinates { new_cage.push(Vec3::from_array(c[original[0]]).lerp(Vec3::from_array(c[original[1]]),t)); }
                resolved.insert(usize::MAX-serial,v);
                from=v;
                previous=t;
                debug_assert!(self.edges[edge].contains(&to));
            }
        }
        let mut face_origins=Vec::new();
        for (f,ids,sides) in nets {
            let mut seen=FxHashSet::default();
            let mut sides:Vec<_>=sides.into_iter().filter_map(|p| {
                let [a,b]=p.map(|j| resolved.get(&ids[j]).copied().unwrap_or(ids[j]));
                (a!=b && seen.insert(key(a,b))).then_some([a,b])
            }).collect();
            let original=sides.len();
            self.connect_face_edge_net(f,&mut sides);
            self.connect_partial_islands(f,&mut sides);
            let added=self.split_face_edge_net(f,&sides);
            if added!=0 {
                if tag_inside {face_origins.extend(std::iter::repeat_n(f,added));}
                cut.extend(sides.into_iter().take(original).map(|[a,b]| key(a,b)));
            } else {
                let face=&self.faces[f];
                for [a,b] in sides.into_iter().take(original) {
                    if face.pairs().any(|(u,v)| key(u.vertex,v.vertex)==key(a,b)) { cut.insert(key(a,b)); }
                }
            }
        }
        let changed=!cut.is_empty() || !hits.is_empty();
        if changed { self.rebuild(&FxHashSet::default()); }
        let mut after=EditSelection::from_mesh(self);
        after.active_face=state.active_face;
        if tag_inside {
            let cage=|v| match coordinates {
                Some(c) if v<verts_len => Vec3::from_array(c[v]),
                Some(_) => new_cage[v-verts_len],
                None => self.positions[v],
            };
            after.flags.iter_mut().for_each(|f| f.fill(0));
            let uses=self.uses();
            let mut queue=Vec::new();
            for edge in &cut {
                if let Some(radial)=uses.get(edge) { queue.extend(radial.iter().map(|&(f,_)| f)); }
            }
            let mut seen=vec![false;self.faces.len()];
            while let Some(i)=queue.pop() {
                if std::mem::replace(&mut seen[i],true) || after.hidden[2][i]!=0 { continue; }
                let f=&self.faces[i];
                crate::triangulate::triangles(f.corners.len(),|j| self.positions[f.corners[j].vertex].to_array(),&mut triangles)?;
                let qualifies=triangles.iter().any(|t| {
                    let [a,b,c]=t.map(|j| cage(f.corners[j].vertex));
                    let p=(a+b+c)/3.0;
                    let xy=project(p);
                    let origin=if i<faces_len {i}else{face_origins[i-faces_len]};
                    visible(p,xy,&|other|other==origin) && paths.iter().filter(|s| s.len()>=4 && s.first()==s.last() && inside(s,xy)).count()%2==1
                });
                if !qualifies { continue; }
                after.flags[2][i]=1;
                for (a,b) in f.pairs() {
                    let e=key(a.vertex,b.vertex);
                    if !cut.contains(&e) { queue.extend(uses[&e].iter().map(|&(f,_)| f)); }
                }
            }
            after.reconcile(self,4);
        } else if changed {
            if only_selected { after.flags.iter_mut().for_each(|f| f.fill(0)); }
            for (i,&[a,b]) in self.edges.iter().enumerate() {
                if select_mode&3!=0 && cut.contains(&key(a,b)) {
                    after.flags[0][a]=1;
                    after.flags[0][b]=1;
                    after.flags[1][i]=1;
                }
            }
        }
        if self.positions.len()>verts_len {
            let mut keep=vec![false;self.positions.len()];
            keep[..verts_len].fill(true);
            if let Some(map)=self.compact_vertices(keep) {
                let mut i=0;
                after.flags[0].retain(|_| { let v=map[i]!=usize::MAX; i+=1; v });
                let mut i=0;
                after.hidden[0].retain(|_| { let v=map[i]!=usize::MAX; i+=1; v });
            }
        }
        if !tag_inside { after.reconcile(self,select_mode); }
        *state=after;
        Ok(changed)
    }
}
