use super::*;
use rustc_hash::FxHashSet;
use std::borrow::Cow;

const SELECT: [&str; 3] = [".select_vert", ".select_edge", ".select_poly"];
const HIDE: [&str; 3] = [".hide_vert", ".hide_edge", ".hide_poly"];

fn rows<const N: usize>(column: &BlockPayload) -> Option<Cow<'_, [[u8; N]]>> {
    let mut chunks = column.chunks();
    let Some(first) = chunks.next() else { return Some(Cow::Borrowed(&[])); };
    let aligned = |bytes: &[u8]| bytes.len().is_multiple_of(N);
    if !aligned(first) { return None; }
    let Some(second) = chunks.next() else { return Some(Cow::Borrowed(first.as_chunks().0)); };
    let mut result = Vec::with_capacity(column.len() / N);
    for bytes in [first, second].into_iter().chain(chunks) {
        if !aligned(bytes) { return None; }
        result.extend_from_slice(bytes.as_chunks().0);
    }
    Some(Cow::Owned(result))
}

fn flags(source: &DenseColumns<'_>, names: [&str; 3]) -> Option<[Option<Vec<u8>>; 3]> {
    let read = |i: usize| source.optional_attr(names[i], i as i8, 1).map(|payload| {
        payload.map(|p| p.chunks().flatten().map(|&v|u8::from(v!=0)).collect())
    });
    Some([read(0)?,read(1)?,read(2)?])
}

fn selected(source:&DenseColumns<'_>)->Option<([Vec<u8>;3],[bool;3])> {
    let stored=flags(source,SELECT)?;
    let existed=stored.each_ref().map(Option::is_some);
    let [v,e,f]=stored;
    Some(([v.unwrap_or_else(||vec![0;source.counts[0]]),
        e.unwrap_or_else(||vec![0;source.counts[1]]),f.unwrap_or_else(||vec![0;source.counts[2]])],existed))
}

fn topology(source:&DenseColumns<'_>)->Option<[BlockPayload;3]> {
    let nf=source.counts[2];
    let col = |name, domain: i8, width| if source.counts[domain as usize]==0 {Some(BlockPayload::zeroed(0))}
        else{source.attr(name,domain,width)};
    let endpoint = col(".edge_verts",DOMAIN_EDGE,8)?;
    let corners = col(".corner_edge",DOMAIN_CORNER,4)?;
    let offsets = if nf==0 {BlockPayload::zeroed(0)}else{
        source.payload(source.mesh.ptr("poly_offset_indices"),(nf+1)*4)?
    };
    Some([endpoint,corners,offsets])
}

fn invert(source: &DenseColumns<'_>, mode: u8) -> Option<([Vec<u8>; 3], [bool; 3])> {
    let ( [mut v,mut e,mut f],existed)=selected(source)?;
    let hidden = flags(source, HIDE)?;
    let hidden_at = |domain: usize,index: usize| hidden[domain].as_ref().is_some_and(|p|p[index]!=0);
    let [endpoint,corners,offsets]=topology(source)?;
    let edges=rows::<8>(&endpoint)?;
    let corner_edges=rows::<4>(&corners)?;
    let offsets=rows::<4>(&offsets)?;
    if edges.len()!=source.counts[1] || corner_edges.len()!=source.counts[3] {return None;}
    let index=|p:[u8;4]|i32::from_le_bytes(p) as usize;
    let face_edges=|i:usize|corner_edges.get(index(*offsets.get(i)?)..index(*offsets.get(i+1)?));
    let ends=|p:&[u8;8]|p.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(index);
    let domain=if mode&1!=0 {0}else if mode&2!=0 {1}else{2};
    for (i,flag) in [&mut v,&mut e,&mut f][domain].iter_mut().enumerate() {
        if !hidden_at(domain,i) {*flag^=1;}
    }
    if domain==0 {
        for (i,(ends,flag)) in edges.iter().map(ends).zip(&mut e).enumerate() {
            if !hidden_at(1,i) {*flag=u8::from(*v.get(ends[0])?!=0&&*v.get(ends[1])?!=0);}
        }
    }else{
        // The second bit denotes incidence; isolated elements keep their own flag.
        let propagate=|flag:&mut u8,on:u8| { *flag=2|if *flag&2==0 {on}else{*flag&1|on}; };
        if domain==2 {
            for (i,&on) in f.iter().enumerate() {
                for &edge in face_edges(i)? {propagate(e.get_mut(index(edge))?,on);}
            }
            e.iter_mut().for_each(|flag| *flag&=1);
        }
        for (&on,[a,b]) in e.iter().zip(edges.iter().map(ends)) {
            propagate(v.get_mut(a)?,on);
            propagate(v.get_mut(b)?,on);
        }
        for (i,flag) in v.iter_mut().enumerate() {
            if *flag&2!=0 {*flag=(*flag&1)*u8::from(!hidden_at(0,i));}
        }
    }
    if domain!=2 {
        for (i,flag) in f.iter_mut().enumerate() {
            if hidden_at(2,i) {continue;}
            *flag=1;
            for &edge in face_edges(i)? {
                if *e.get(index(edge))?==0 {*flag=0;break;}
            }
        }
    }
    Some(([v,e,f],existed))
}

#[cfg(test)]
#[test]
fn linked_faces_cross_a_radial_branch_only_when_its_edge_is_not_delimited()->Result<()> {
    let mut e=NativeEngine::new()?;
    e.mesh_upload("Branch", &[0.,0.,0., 1.,0.,0., 0.,1.,0., 0.,-1.,0., 0.,0.,1.],
        &[0,1,2, 1,0,3, 0,1,4], &[3,3,3], false)?;
    let obj=e.find(Kind::Object,"Branch")?;
    let mesh=e.bmesh_read(obj)?;
    let edge=mesh.edges.iter().position(|edge|edge.contains(&0)&&edge.contains(&1)).unwrap();
    let mut state=e.mesh_edit_selection(obj)?;
    state.flags.iter_mut().for_each(|r|r.fill(0));
    state.select_element(&mesh,2,0,true).map_err(ShimError::invalid)?;
    e.mesh_write_edit_selection(obj,&state)?;
    e.mesh_set_flag_rows(obj,"edges","use_seam",&[edge],true)?;
    assert!(e.mesh_linked_face_selection(obj,true,false)?);
    assert_eq!(e.mesh_edit_selection(obj)?.flags[2],[1,0,0]);
    assert!(e.mesh_linked_face_selection(obj,false,false)?);
    assert_eq!(e.mesh_edit_selection(obj)?.flags[2],[1,1,1]);
    assert!(e.mesh_invert_edit_selection(obj,4)?);
    assert_eq!(e.mesh_edit_selection(obj)?.flags,[vec![0;5],vec![0;7],vec![0;3]]);
    Ok(())
}

impl NativeEngine {
    /// Invert the edit selection directly on byte columns and the authored topology.
    pub fn mesh_invert_edit_selection(&mut self,h:Handle,mode:u8)->Result<bool> {
        let mesh=self.mesh_target_write(h)?;
        let Some(source)=DenseColumns::open(self,mesh)? else{return Ok(false);};
        let Some((flags,existed))=invert(&source,mode) else{return Ok(false);};
        self.apply_edit_selection_bytes(h,mesh,flags,existed)?;
        Ok(true)
    }

    pub(in crate::dom::mesh) fn apply_edit_selection_bytes(&mut self,h:Handle,mesh:Handle,flags:[Vec<u8>;3],existed:[bool;3])->Result<()> {
        let raw=self.value(mesh)?;
        let limit=raw.int("totselect").max(0) as usize;
        let mut seen=FxHashSet::default();
        let history:Vec<_>=raw.array("mselect").take(limit).filter_map(|m| {
            let d=m.int("type") as usize;
            let i=m.int("index") as usize;
            (flags.get(d)?.get(i).copied().unwrap_or(0)!=0&&seen.insert([d,i])).then_some([d,i])
        }).collect();
        let active_face=self.mesh_active_face(mesh)?;
        let direct = if let Ok(schema) = require_modern_mesh(self.document(), raw) {
            let inspect = inspect_attrs(raw, &schema)?;
            std::array::from_fn(|i| {
                if !existed[i] { return None; }
                let attr = inspect.attrs.iter().find(|a| a.name == SELECT[i] && a.domain == i as i8
                    && a.data_type == DT_BOOL && !a.is_single && a.array_size == flags[i].len() as i64)?;
                let ptr = attr.values_ptr;
                if ptr == 0 || inspect.attrs.iter().filter(|a| a.values_ptr == ptr).count() != 1 { return None; }
                // The block may be padded to four bytes past the last row.
                let stored = self.document().local_block_meta(mesh.old(), ptr)?.len;
                Some((Key::data(mesh.old(), ptr), stored))
            })
        } else { [None; 3] };
        let generation=self.doc_generation();
        let revision=self.mesh_revision(mesh.old());
        let proof=self.topology_rewrite_basis();
        self.transaction(|e| {
            let mut flags = flags.map(Some);
            if direct.iter().any(Option::is_some) {
                e.edit(|edit| {
                    for (out, key) in flags.iter_mut().zip(direct) {
                        if let Some((key, stored)) = key {
                            let mut bytes = out.take().unwrap();
                            bytes.resize(stored, 0);
                            edit.set_shared_data(key, bytes.into())?;
                        }
                    }
                    edit.note_topology_neutral();
                    Ok(())
                })?;
            }
            for (domain,(flags,existed)) in flags.into_iter().zip(existed).enumerate() {
                if let Some(flags) = flags { e.mesh_set_selection_bytes(mesh,domain,flags,existed)?; }
            }
            if history.len()!=limit {
                e.mesh_write_history(mesh,&EditSelection {history,active_face,..Default::default()})?;
            }
            if generation!=e.doc_generation() {
                e.retain_edit_selection_cage(h,generation);
                e.finish_topology_rewrite(proof, mesh, super::super::super::MeshTopologyProof::Local);
            }
            Ok(())
        })?;
        self.carry_live_mesh(mesh.old(),revision,false);
        Ok(())
    }
}
