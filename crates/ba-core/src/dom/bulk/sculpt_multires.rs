use super::*;
use crate::dom::authoring::write_uint_slice;
use crate::blend_bridge::multires_geometry::{Multires,SculptDisplacementFrame,SculptGridView};
use ba_blend::multires::{DisplacementGrids,MultiresSettings};

const GRID_MASK:i64=35;
const DISPLACEMENT:i64=19;

pub(super) struct SculptMultires {
    pub modifier:Handle,
    pub level:u32,
    pub(super) displacement:Option<SculptDisplacementFrame>,
    pub(super) side:usize,
    pub(super) vertices:std::sync::Arc<Vec<usize>>,
    pub face_offsets:Vec<i32>,
    pub cage:Option<ba_blend::mesh::Mesh>,
}

pub(super) struct SculptGridColumns {
    pub geometry:ba_blend::mesh::Mesh,
    pub grid:SculptMultires,
    pub mask:Vec<f32>,
    pub hidden:Vec<i32>,
    pub hide_face:Vec<i32>,
}

fn corner_data(mesh:Value<'_>)->&'static str {
    if mesh.field("corner_data").is_some(){"corner_data"}else{"ldata"}
}

fn layer(mesh:Value<'_>,ty:i64)->Option<Value<'_>> {
    mesh.array(&format!("{}.layers",corner_data(mesh))).find(|l|l.int("type")==ty)
}

fn input(file:&Blend<'_>,base:&ba_blend::mesh::Mesh,settings:MultiresSettings,displaced:bool)->Result<Multires> {
    Ok(Multires{settings,grids:if displaced{file.multires_displacements(base)?}else{None}})
}

fn sample_index(i:usize,side:usize,stored:usize)->usize {
    let step=stored-1;
    let ratio=side-1;
    let x=((i%side)*step+ratio/2)/ratio;
    let y=((i/side)*step+ratio/2)/ratio;
    y*stored+x
}

fn u32_at(endian:Endian,bytes:&[u8],i:usize)->Option<u32> {
    Some(endian.u32(bytes.get(i*4..i*4+4)?.try_into().ok()?))
}

fn seed_corner_mask(mesh:Value<'_>,side:usize,corner_count:usize,mut corner:impl FnMut(usize,[f32;4]))->Result<()> {
    let counts=mesh_counts(mesh)?;
    let attrs=collect_attrs(mesh,&counts)?;
    let Some(mask)=find_attr(&attrs,".sculpt_mask",Some(DOMAIN_POINT),Some(DT_FLOAT))else{return Ok(());};
    let values=read_attr_floats(mesh,&mask,None,1)?;
    let verts=read_corner_verts(mesh,&attrs,counts.corners)?;
    let faces=read_face_offsets(mesh,counts.faces)?;
    if side<2 || verts.len()!=corner_count{return Err(ShimError::invalid("invalid multires base mask layout"));}
    for range in faces.windows(2) {
        let start=range[0] as usize;
        let verts=&verts[start..range[1] as usize];
        if verts.is_empty(){continue;}
        let mean=verts.iter().map(|&v|values[v as usize]).sum::<f32>()/verts.len() as f32;
        for (i,&v) in verts.iter().enumerate(){
            let a=values[v as usize];
            let n=values[verts[(i+1)%verts.len()] as usize];
            let p=values[verts[(i+verts.len()-1)%verts.len()] as usize];
            corner(start+i,[mean,(a+n)*0.5,(a+p)*0.5,a]);
        }
    }
    Ok(())
}

impl NativeEngine {
    fn sculpt_multires_stage(&self,h:Handle)->Result<Option<(Handle,MultiresSettings)>> {
        let (_,Some(object))=self.mesh_and_object(h)? else{return Ok(None);};
        if object.int("mode")&2==0{return Ok(None);}
        let mut mods=object.list("modifiers").filter(|m|m.int("modifier.mode")&1!=0);
        while let Some(m)=mods.next(){
            if let Some(settings)=MultiresSettings::read(m) {
                if settings.sculpt_level==0 || settings.total_level==0 || settings.flags&(1<<4)!=0{return Ok(None);}
                return Ok(Some((self.handle(Key::data(h.old(),m.old()))?,settings)));
            }
        }
        Ok(None)
    }

    fn sculpt_multires_has_prefix(&self,h:Handle,modifier:Handle)->Result<bool> {
        Ok(self.value(h)?.list("modifiers").take_while(|m|m.old()!=modifier.old())
            .any(|m|m.int("modifier.mode")&1!=0))
    }

    pub(super) fn direct_sculpt_multires_stage(&self,h:Handle)->Result<Option<(Handle,MultiresSettings)>> {
        let Some((modifier, settings)) = self.sculpt_multires_stage(h)? else { return Ok(None); };
        Ok((!self.sculpt_multires_has_prefix(h,modifier)?).then_some((modifier, settings)))
    }

    fn sculpt_multires_cage(&self,h:Handle,modifier:Handle,base:&ba_blend::mesh::Mesh)->Result<Option<ba_blend::mesh::Mesh>> {
        if !self.sculpt_multires_has_prefix(h,modifier)? { return Ok(None); }
        let mut cage=crate::blend_bridge::mesh_before_modifier(self.document(),h.old(),modifier.old())
            .map_err(|err|ShimError::unsupported(format!("sculpt Multires input: {err:#}")))?;
        if cage.positions.len()!=base.positions.len() || cage.face_offsets!=base.face_offsets || cage.corner_verts!=base.corner_verts {
            return Err(ShimError::unsupported("sculpt Multires requires the input modifier to preserve the cage topology"));
        }
        cage.old=base.old;
        Ok(Some(cage))
    }

    pub fn sculpt_multires_limit(&self,h:Handle)->Result<Vec<[f32;3]>> {
        let Some((modifier,settings))=self.sculpt_multires_stage(h)? else{return Err(ShimError::missing("active sculpt displacement grid"));};
        let base=self.mesh_read(h)?;
        let cage=self.sculpt_multires_cage(h,modifier,&base)?;
        let stage=input(self.document(),&base,settings,false)?;
        let mut work=usize::MAX;
        Ok(stage.evaluate_level(cage.as_ref().unwrap_or(&base),settings.sculpt_level.min(settings.total_level),&mut work)
            .map_err(|e|ShimError::invalid(e.to_string()))?.positions.into_vec())
    }

    pub fn sculpt_uses_multires(&self,h:Handle)->Result<bool> {
        Ok(self.sculpt_multires_stage(h)?.is_some())
    }

    pub fn sculpt_surface_face_sets(&self,h:Handle,sets:Vec<i32>)->Result<Vec<i32>> {
        if sets.is_empty(){return Ok(sets);}
        let Some((_,settings))=self.sculpt_multires_stage(h)? else{return Ok(sets);};
        let level=settings.sculpt_level.min(settings.total_level);
        let (mesh,_)=self.mesh_and_object(h)?;
        let offsets=read_face_offsets(mesh,mesh_counts(mesh)?.faces)?;
        let faces_per_corner=1usize<<(2*(level-1));
        Ok(offsets.windows(2).zip(sets).flat_map(|(span,id)|
            std::iter::repeat_n(id,(span[1]-span[0]) as usize*faces_per_corner)).collect())
    }

    pub(super) fn sculpt_multires_columns(&self,h:Handle,base:&ba_blend::mesh::Mesh)->Result<Option<SculptGridColumns>> {
        let Some((modifier,settings))=self.sculpt_multires_stage(h)? else{return Ok(None);};
        let level=settings.sculpt_level.min(settings.total_level);
        let stage=input(self.document(),base,settings,true)?;
        let cage=self.sculpt_multires_cage(h,modifier,base)?;
        let mut work=usize::MAX;
        let SculptGridView{mesh:geometry,side,vertices,displacement}=stage.sculpt_grid_view(cage.as_ref().unwrap_or(base),level,&mut work)
            .map_err(|e|ShimError::invalid(e.to_string()))?;
        let (mesh,_)=self.mesh_and_object(h)?;
        let endian=mesh.header().endian;
        let mut masks=vec![0.;geometry.positions.len()];
        let mut hidden=vec![0;geometry.positions.len()];
        let area=side*side;
        if let Some(layer)=layer(mesh,GRID_MASK) {
            let mut count=vec![0u32;masks.len()];
            for (row,indices) in layer.array("data").zip(vertices.chunks_exact(area)) {
                let values=row.data("data");
                let stored=DisplacementGrids::side_for_level(row.int("level") as u32);
                for (i,&v) in indices.iter().enumerate() {
                    if let Some((values,stored))=values.zip(stored){
                        let f=u32_at(endian,values,sample_index(i,side,stored)).ok_or_else(||ShimError::range("multires mask grid"))?;
                        masks[v]+=f32::from_bits(f);
                    }
                    count[v]+=1;
                }
            }
            for (mask,n) in masks.iter_mut().zip(count){
                if n>1{*mask/=n as f32;}
            }
        }else{
            let mut init=Vec::new();
            seed_corner_mask(mesh,side,vertices.len()/area,|_,values|init.push(values))?;
            if !init.is_empty(){
                let mut count=vec![0u32;masks.len()];
                for (indices,values) in vertices.chunks_exact(area).zip(init) {
                    for (i,&v) in indices.iter().enumerate(){
                        masks[v]+=values.get(i).copied().unwrap_or(0.);
                        count[v]+=1;
                    }
                }
                for (mask,n) in masks.iter_mut().zip(count){
                    if n>1{*mask/=n as f32;}
                }
            }
        }
        if let Some(layer)=layer(mesh,DISPLACEMENT) {
            for (row,indices) in layer.array("data").zip(vertices.chunks_exact(area)) {
                let Some(bits)=row.data("hidden") else{continue;};
                let stored=usize::try_from(row.int("totdisp")).unwrap_or(0).isqrt();
                if stored<=1{continue;}
                for (i,&v) in indices.iter().enumerate() {
                    let index=sample_index(i,side,stored);
                    let word=u32_at(endian,bits,index/32).ok_or_else(||ShimError::range("multires hidden bitmap"))?;
                    hidden[v]|=((word>>(index%32))&1) as i32;
                }
            }
        }
        let faces_per_corner=(side-1)*(side-1);
        let hide_face=self.foreach_get_ints(h,"polygons","hide",1)?;
        let mut grid_hidden=Vec::with_capacity(geometry.face_offsets.len().saturating_sub(1));
        for (f,corners) in base.face_offsets.windows(2).map(|w|(w[1]-w[0]) as usize).enumerate(){
            grid_hidden.extend(std::iter::repeat_n(hide_face[f],faces_per_corner*corners));
        }
        for (hide,quad) in grid_hidden.iter_mut().zip(geometry.corner_verts.as_chunks::<4>().0) {
            if quad.iter().any(|&v|hidden[v as usize]!=0){*hide=1;}
        }
        let grid=SculptMultires{modifier,level,displacement,side,vertices:std::sync::Arc::new(vertices),cage,face_offsets:base.face_offsets.iter()
            .map(|&i|i*faces_per_corner as i32).collect()};
        Ok(Some(SculptGridColumns{geometry,grid,mask:masks,hidden,hide_face:grid_hidden}))
    }

    pub(super) fn sculpt_write_multires_mask(&mut self,h:Handle,grid:&SculptMultires,rows:&[(usize,f32)])->Result<()> {
        if rows.is_empty(){return Ok(());}
        let (mesh,_)=self.mesh_and_object(h)?;
        let mesh=self.handle(Key::id(mesh.old()))?;
        self.writable(mesh)?;
        self.edit(|edit| {
            let value=edit.value(mesh.key)?;
            let area=grid.side*grid.side;
            let corners=grid.vertices.len()/area;
            let header=value.header();
            let mut init=Vec::new();
            let mask_table=if let Some(layer)=layer(value,GRID_MASK) {
                Key::data(mesh.old(),layer.ptr("data"))
            }else{
                init.resize(corners,[0.;4]);
                seed_corner_mask(value,grid.side,corners,|i,c|init[i]=c)?;
                let table=edit.add(mesh.old(),"GridPaintMask",corners)?;
                insert_grid_mask_layer(edit,mesh.key,value,table)?;
                table
            };
            let dna=edit.file.dna();
            let sdna=dna.find("GridPaintMask").ok_or_else(||ShimError::missing("GridPaintMask"))?;
            let size=dna.structure(sdna).unwrap().size;
            let data=dna.field(sdna,"data").ok_or_else(||ShimError::missing("GridPaintMask.data"))?.offset;
            let level=dna.field(sdna,"level").ok_or_else(||ShimError::missing("GridPaintMask.level"))?.offset;
            let existing=layer(value,GRID_MASK);
            let mut old=existing.into_iter().flat_map(|layer|layer.array("data"));
            for (corner,indices) in grid.vertices.chunks_exact(area).enumerate(){
                let previous=old.next();
                let old_ptr=previous.map_or(0,|old|old.ptr("data"));
                let mut bytes=[0;4];
                let mut changes=indices.iter().enumerate()
                    .filter_map(|(i,&v)|rows.binary_search_by_key(&v,|r|r.0).ok().map(|r|(i,rows[r].1))).peekable();
                let stored=if old_ptr!=0 {
                    DisplacementGrids::side_for_level(previous.unwrap().int("level") as u32)
                        .ok_or_else(||ShimError::invalid("invalid mask grid level"))?
                }else{0};
                if old_ptr!=0 && changes.peek().is_none(){continue;}
                if stored>=grid.side {
                    for (i,f) in changes {
                        write_uint_slice(header.endian,&mut bytes,u64::from(f.to_bits()))?;
                        edit.patch_data(Key::data(mesh.old(),old_ptr),sample_index(i,grid.side,stored)*4,&bytes)?;
                    }
                }else{
                    let payload=edit.raw_zeroed(mesh.old(),area*4)?;
                    let buf=edit.bytes_mut(payload)?;
                    if let Some(old)=previous.and_then(|row|row.data("data")).filter(|_|stored>0) {
                        for (i,dst) in buf.chunks_exact_mut(4).enumerate() {
                            let value=u32_at(header.endian,old,sample_index(i,grid.side,stored))
                                .ok_or_else(||ShimError::range("multires mask grid"))?;
                            write_uint_slice(header.endian,dst,u64::from(value))?;
                        }
                    }else if let Some(initial)=init.get(corner) {
                        for (dst,f) in buf.chunks_exact_mut(4).zip(initial) {write_uint_slice(header.endian,dst,u64::from(f.to_bits()))?;}
                    }
                    for (i,f) in changes {write_uint_slice(header.endian,&mut buf[4*i..4*i+4],u64::from(f.to_bits()))?;}
                    let row=&mut edit.bytes_mut(mask_table)?[corner*size..][..size];
                    write_uint_slice(header.endian,&mut row[data..data+header.pointer_size],payload.old)?;
                    write_uint_slice(header.endian,&mut row[level..level+4],u64::from(grid.level))?;
                }
            }
            Ok(())
        })
    }
}

fn insert_grid_mask_layer(edit:&mut Edit<'_>,mesh:Key,value:Value<'_>,table:Key)->Result<()> {
    let domain=corner_data(value);
    let head=value.header();
    let path=format!("{domain}.layers");
    let count=value.int(&format!("{domain}.totlayer")) as usize;
    let dna=edit.file.dna();
    let sdna=dna.find("CustomDataLayer").ok_or_else(||ShimError::missing("CustomDataLayer"))?;
    let size=dna.structure(sdna).unwrap().size;
    let ty=dna.field(sdna,"type").ok_or_else(||ShimError::missing("layer type"))?.offset;
    let data=dna.field(sdna,"data").ok_or_else(||ShimError::missing("layer data"))?.offset;
    let index=value.array(&path).take(count).position(|l|l.int("type")>GRID_MASK).unwrap_or(count);
    let layers=edit.add(mesh.old,"CustomDataLayer",count+1)?;
    let output=edit.bytes_mut(layers)?;
    if count!=0 {
        let input=value.data(&path).and_then(|bytes|bytes.get(..count*size)).ok_or_else(||ShimError::invalid("truncated CustomData table"))?;
        output[..index*size].copy_from_slice(&input[..index*size]);
        output[(index+1)*size..].copy_from_slice(&input[index*size..]);
    }
    let record=&mut output[index*size..][..size];
    write_uint_slice(head.endian,&mut record[ty..ty+4],GRID_MASK as u64)?;
    write_uint_slice(head.endian,&mut record[data..data+head.pointer_size],table.old)?;
    edit.ptr(mesh,&path,layers.old)?;
    for field in ["totlayer","maxlayer"]{edit.int(mesh,&format!("{domain}.{field}"),(count+1) as i64)?;}
    let typemap=edit.field(mesh,&format!("{domain}.typemap"))?;
    for row in typemap.chunks_exact_mut(4) {
        let i=head.endian.u32((&*row).try_into().unwrap()) as i32;
        if i>=index as i32 {write_uint_slice(head.endian,row,(i+1) as u64)?;}
    }
    write_uint_slice(head.endian,&mut typemap[GRID_MASK as usize*4..][..4],index as u64)?;
    if count!=0 {edit.delete(Key::data(mesh.old,value.ptr(&path)))?;}
    Ok(())
}
