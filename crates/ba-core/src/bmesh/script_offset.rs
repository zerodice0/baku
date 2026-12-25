use super::{Corner, EditSelection, Mesh, attrs::AttrElem, key};
use anyhow::{Result, ensure};
use rustc_hash::FxHashSet;
use std::collections::{BTreeMap,BTreeSet};

impl Mesh {
    /// Insert parallel bands on both sides of selected quad edges.
    pub fn offset_edit_loops(&mut self, s:&EditSelection, slide:f32, correct_uv:bool, cap:bool) -> Result<bool> {
        let selected: BTreeSet<_> = s.domain_ids(1).map(|i|key(self.edges[i][0],self.edges[i][1])).collect();
        if selected.is_empty(){return Ok(false);}
        let uses=self.uses();
        let mut faces=BTreeMap::new();
        for e in &selected {
            let incidence=uses.get(e).filter(|u|u.len()==2);
            ensure!(incidence.is_some(),"'use_cap_endpoint={cap}' requires two incident faces on every selected edge");
            for &(f,j) in incidence.unwrap() {
                ensure!(self.faces[f].corners.len()==4 && faces.insert(f,j).is_none(),"'use_cap_endpoint={cap}' requires one selected edge per adjacent quad");
            }
        }
        let mut rails=BTreeMap::<[usize;2],usize>::new();
        for (&f,&j) in &faces {
            let vs=&self.faces[f].corners;
            for (a,b) in [(j,(j+3)%4),((j+1)%4,(j+2)%4)] {
                *rails.entry([vs[a].vertex,vs[b].vertex]).or_default()+=1;
            }
        }
        for (&[a,b],&n) in &rails {
            ensure!(!rails.contains_key(&[b,a]) && uses.get(&key(a,b)).is_some_and(|uses|uses.len()==n),"'use_cap_endpoint={cap}' requires continuous quad strips or boundary endpoints");
        }
        let ids:BTreeMap<_,_>=rails.into_keys().map(|[a,b]| {
            let p=self.positions[a].lerp(self.positions[b],slide);
            let i=self.add_copy(a,p);
            self.attrs.blend_vert_into(i,&[(a,1.-slide),(b,slide)]);
            ([a,b],i)
        }).collect();
        let rails: FxHashSet<_> = ids.keys().map(|&[a,b]|key(a,b)).collect();
        self.edges.retain(|&[a,b]|!rails.contains(&key(a,b)));
        for (&[a,b],&i) in &ids {
            self.edges.extend([[a,i],[i,b]]);
            for attr in &mut self.attrs.edge_attrs {
                if let Some(value)=attr.values.remove(&key(a,b)) {
                    attr.values.insert(key(a,i),value);
                    attr.values.insert(key(i,b),value);
                }
            }
        }
        let mut other=Vec::with_capacity(faces.len());
        let mut added=BTreeSet::new();
        for (f,j) in faces {
            let face=&self.faces[f];
            let [l,r,n,p]=[j,(j+1)%4,(j+2)%4,(j+3)%4];
            let corners=face.corners.as_slice();
            let sources=self.attrs.capture_face_corners(f,4);
            let interpolate=|a:usize,b:usize| {
                let (a,b)=(corners[a],corners[b]);
                Corner{vertex:ids[&[a.vertex,b.vertex]],uv:if correct_uv{a.uv.lerp(b.uv,slide)}else{a.uv}}
            };
            let lerp_attrs=|a:usize,b:usize| {
                self.attrs.corner_attrs.iter().enumerate().map(|(i,attr)| {
                    if !correct_uv && matches!(attr.default,AttrElem::Float2(_)){sources[a][i]}
                    else{AttrElem::lerp(sources[a][i],sources[b][i],slide,attr.name=="custom_normal")}
                }).collect::<Vec<_>>()
            };
            let (left,right)=(interpolate(l,p),interpolate(r,n));
            let (left_attrs,right_attrs)=(lerp_attrs(l,p),lerp_attrs(r,n));
            let mut inner=[left,corners[l],corners[r],right];
            let mut inner_attrs=[left_attrs.clone(),sources[l].clone(),sources[r].clone(),right_attrs.clone()];
            if r==0 {inner.rotate_left(2);inner_attrs.rotate_left(2);}
            let mut outer=face.clone();
            outer.corners[l]=left;
            outer.corners[r]=right;
            let mut outer_attrs=sources;
            outer_attrs[l]=left_attrs;
            outer_attrs[r]=right_attrs;
            let face_attrs=self.attrs.capture_face(f);
            let original=key(corners[l].vertex,corners[r].vertex);
            self.faces[f]=face.child(inner);
            for (i,attr) in self.attrs.corner_attrs.iter_mut().enumerate() {
                attr.values[f]=inner_attrs.iter().map(|a|a[i]).collect();
            }
            added.insert(key(left.vertex,right.vertex));
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&v)=attr.values.get(&original) {
                    attr.values.insert(key(left.vertex,right.vertex),v);
                }
            }
            other.push((outer,face_attrs,outer_attrs));
        }
        for (face,attrs,corner_attrs) in other.into_iter().rev() {
            self.faces.push(face);
            self.attrs.push_face(&attrs,&corner_attrs);
        }
        self.rebuild(&rails);
        let mut output=EditSelection::from_mesh(self);
        output.flags[2].fill(0);
        for (i,&[a,b]) in self.edges.iter().enumerate(){output.flags[1][i]=i32::from(added.contains(&key(a,b)));}
        output.reconcile(self,2);
        output.attach(self);
        Ok(true)
    }
}
