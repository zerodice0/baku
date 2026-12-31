use super::*;

// Blender 5.3's byte-color inversion uses its color conversion lookup table.
const BYTE_INVERT: [u8; 256] = [
    255,255,255,255,255,255,255,255,255,255,255,255,255,255,254,254,
    254,254,254,254,254,254,254,254,254,254,254,254,254,254,254,253,
    253,253,253,253,253,253,253,253,253,252,252,252,252,252,252,252,
    252,252,251,251,251,251,251,251,251,250,250,250,250,250,250,249,
    249,249,249,249,248,248,248,248,248,247,247,247,247,246,246,246,
    246,246,245,245,245,245,244,244,244,243,243,243,243,242,242,242,
    241,241,241,240,240,240,239,239,239,238,238,238,237,237,237,236,
    236,236,235,235,234,234,233,233,233,232,232,231,231,230,230,230,
    229,229,228,228,227,227,226,226,225,225,224,224,223,222,222,221,
    221,220,220,219,218,218,217,217,216,215,215,214,213,213,212,211,
    211,210,209,208,208,207,206,205,205,204,203,202,202,201,200,199,
    198,197,196,196,195,194,193,192,191,190,189,188,187,186,185,184,
    183,182,181,180,178,177,176,175,174,173,171,170,169,168,166,165,
    164,162,161,159,158,156,155,153,152,150,149,147,145,144,142,140,
    138,136,134,132,130,128,126,124,122,119,117,114,112,109,106,103,
    100,97,94,91,87,83,79,75,70,65,59,53,45,36,24,0,
];

impl NativeEngine {
    pub fn request_weight_group_menu(&mut self, object: Handle, groups: Vec<String>) {
        self.editor_clipboard.weight_group_menu = Some((object, groups.into()));
    }

    pub fn take_weight_group_menu(&mut self) -> Option<(Handle, std::sync::Arc<[String]>)> {
        self.editor_clipboard.weight_group_menu.take()
    }

    pub fn clear_weight_group_menu(&mut self) {
        self.editor_clipboard.weight_group_menu = None;
    }

    pub fn mesh_stored_point_selection(&self, object: Handle) -> Result<Vec<i32>> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let counts = mesh_counts(mesh)?;
        let attrs = collect_attrs(mesh, &counts)?;
        if let Some(col) = find_attr(&attrs, ".select_vert", Some(DOMAIN_POINT), Some(DT_BOOL)) {
            read_attr_ints(mesh, &col, None, 1)
        } else {
            Ok(vec![0; counts.verts])
        }
    }

    pub fn mesh_paint_selection(&mut self, object: Handle, face: bool, action: &str, extend: bool) -> Result<()> {
        let geo=self.mesh_geometry(object)?;
        let mut state=self.mesh_edit_selection(object)?;
        let domain=if face{2}else{0};
        if action=="UNGROUPED" {
            let (mesh,_)=self.mesh_and_object(object)?;
            let weights=extracted_mesh(mesh)?.weights;
            for (i,(selected,hidden)) in state.flags[0].iter_mut().zip(&state.hidden[0]).enumerate(){
                if *hidden==0 && (!extend || *selected==0) {
                    *selected=i32::from(weights.get(i).is_none_or(<[_]>::is_empty));
                }
            }
        } else {
            let action=if action=="TOGGLE"{if state.flags[domain].iter().zip(&state.hidden[domain]).any(|(&s,&h)|s!=0&&h==0){"DESELECT"}else{"SELECT"}}else{action};
            for (s,h) in state.flags[domain].iter_mut().zip(&mut state.hidden[domain]) {
                if *h!=0{continue;}
                match action {
                    "SELECT"=>*s=1,
                    "DESELECT"=>*s=0,
                    "INVERT"=>*s=i32::from(*s==0),
                    "HIDE_SELECTED" if *s!=0=>{*s=0;*h=1;}
                    "HIDE_UNSELECTED" if *s==0=>{*h=1;}
                    _=>{}
                }
            }
        }
        let hiding=action.starts_with("HIDE_");
        if face {
            if hiding {
                let mut seen=vec![false;geo.positions.len()];
                let mut visible=vec![false;geo.positions.len()];
                for (i,w) in geo.face_offsets.windows(2).enumerate(){
                    for &v in &geo.corner_verts[w[0] as usize..w[1] as usize]{
                        seen[v as usize]=true;
                        visible[v as usize]|=state.hidden[2][i]==0;
                    }
                }
                for (i,h) in state.hidden[0].iter_mut().enumerate(){
                    if seen[i]{*h=i32::from(!visible[i]);}
                }
            }
            state.flags[0].fill(0);state.flags[1].fill(0);
            for (i,w) in geo.face_offsets.windows(2).enumerate(){
                if state.flags[2][i]==0 || state.hidden[2][i]!=0{continue;}
                let face=&geo.corner_verts[w[0] as usize..w[1] as usize];
                for &v in face {state.flags[0][v as usize]=1;}
            }
        } else {
            for (i,w) in geo.face_offsets.windows(2).enumerate(){
                let face=&geo.corner_verts[w[0] as usize..w[1] as usize];
                if hiding {state.hidden[2][i]=i32::from(face.iter().any(|&p|state.hidden[0][p as usize]!=0));}
                else {state.flags[2][i]=i32::from(state.hidden[2][i]==0&&face.iter().all(|&p|state.flags[0][p as usize]!=0));}
            }
        }
        for (i,&[a,b]) in geo.edges.iter().enumerate(){
            if !face&&hiding{state.hidden[1][i]=i32::from(state.hidden[0][a as usize]!=0||state.hidden[0][b as usize]!=0);}
            else{state.flags[1][i]=i32::from(state.hidden[1][i]==0&&state.flags[0][a as usize]!=0&&state.flags[0][b as usize]!=0);}
        }
        state.validate_history();
        self.mesh_write_edit_selection(object,&state)?;
        if face&&hiding&&!self.mesh_attributes(object)?.iter().any(|col|col.name==".hide_vert"){
            self.mesh_attribute_set(object,".hide_vert",MeshAttributeDomain::Point,MeshAttributeType::Bool,MeshAttributeValues::Ints(&state.hidden[0]))?;
        }
        Ok(())
    }

    pub fn mesh_paint_color(&mut self, object: Handle, brush: Option<[f32;3]>, opaque: bool) -> Result<bool> {
        let (mesh,_)=self.mesh_and_object(object)?;
        let name=mesh.string("active_color_attribute").to_string();
        let counts=mesh_counts(mesh)?;
        let Some(col)=collect_attrs(mesh,&counts)?.into_iter().find(|a|a.name==name&&matches!(a.data_type,DT_FLOAT_COLOR|DT_BYTE_COLOR)) else{return Ok(false);};
        let edit=mesh.int("editflag");
        let face_mask=edit&8!=0;
        let vertex_mask=edit&32!=0;
        let domain=match col.domain { DOMAIN_POINT=>MeshAttributeDomain::Point, DOMAIN_CORNER=>MeshAttributeDomain::Corner,_=>return Err(ShimError::unsupported("color attribute is not on the point or corner domain"))};
        let state=self.mesh_edit_selection(object)?;
        let geo=if face_mask||vertex_mask{Some(self.mesh_geometry(object)?)}else{None};
        let enabled=|i|{
            let vertex=if col.domain==DOMAIN_POINT {i}else{geo.as_ref().map_or(i,|g|g.corner_verts[i] as usize)};
            if vertex_mask && (state.flags[0][vertex]==0||state.hidden[0][vertex]!=0) {return false;}
            if face_mask {
                if col.domain==DOMAIN_POINT {return state.flags[0][vertex]!=0&&state.hidden[0][vertex]==0;}
                let Some(g)=&geo else {return false;};
                let f=g.face_offsets.partition_point(|&x|(x as usize)<=i)-1;
                return state.flags[2][f]!=0&&state.hidden[2][f]==0;
            }
            true
        };
        if brush.is_none()&&col.data_type==DT_BYTE_COLOR{
            if col.size==0{return Ok(true);}
            let raw=local_payload(mesh,col.values_old)?;
            let mut out=Vec::with_capacity(col.size*4);
            for i in 0..col.size{
                let offset=if col.single{0}else{4*i};
                let rgba=raw.get(offset..offset+4).ok_or_else(||ShimError::value("truncated byte-color attribute"))?;
                if enabled(i){
                    out.extend(rgba[..3].iter().map(|&v|BYTE_INVERT[v as usize]));
                    out.push(rgba[3]);
                }else{out.extend_from_slice(rgba);}
            }
            self.mesh_attribute_set(object,&name,domain,MeshAttributeType::ByteColor,MeshAttributeValues::Bytes(&out))?;
            return Ok(true);
        }
        let mut color=read_attr_floats(mesh,&col,None,4)?;
        for (i,row) in color.chunks_exact_mut(4).enumerate(){
            if !enabled(i){continue;}
            if let Some(rgb)=brush {row[..3].copy_from_slice(&rgb);if opaque{row[3]=1.;}}
            else{for c in &mut row[..3]{*c=1.-*c;}}
        }
        let ty=if col.data_type==DT_BYTE_COLOR{MeshAttributeType::ByteColor}else{MeshAttributeType::FloatColor};
        self.mesh_attribute_set(object,&name,domain,ty,MeshAttributeValues::Floats(&color))?;
        Ok(true)
    }

    pub fn set_weight_paint_sample(&mut self, scene: Handle, unified: bool, weight: f32) -> Result<()> {
        let scene_record = self.value(scene)?;
        let wp = scene_record.follow("toolsettings").and_then(|s| s.follow("wpaint"))
            .ok_or_else(|| ShimError::missing("no weight paint settings"))?;
        let paint = wp.field("paint").ok_or_else(|| ShimError::missing("no weight paint settings"))?;
        let (key, field) = if unified {
            (Key::data(scene.old(), wp.old()), "paint.unified_paint_settings.weight")
        } else {
            let brush = paint.follow("brush").ok_or_else(|| ShimError::missing("no weight paint brush"))?;
            (Key::id(brush.old()), "weight")
        };
        self.edit(|e| e.floats(key, field, &[weight.clamp(0.,1.)]))
    }

    pub fn mesh_paint_weight(&mut self, object: Handle, weight: f32) -> Result<bool> {
        let (mesh,obj)=self.mesh_and_object(object)?;
        let (names,_,_)=group_names(mesh,obj);
        let active=obj.and_then(|v|v.field("vertex_group_active_index")).or_else(||mesh.field("vertex_group_active_index")).or_else(||obj.and_then(|v|v.field("actdef"))).map_or(1,|v|v.int(""));
        let Some(name)=names.get(active.saturating_sub(1) as usize) else{return Ok(false);};
        let edit=mesh.int("editflag");
        let state=self.mesh_edit_selection(object)?;
        let indices=state.flags[0].iter().enumerate().filter(|&(i,&sel)|state.hidden[0][i]==0&&(edit&40==0||sel!=0)).map(|(i,_)|i as i32).collect::<Vec<_>>();
        if indices.is_empty(){return Ok(true);}
        self.vertex_group_assign(object,name,&indices,&vec![weight;indices.len()],0)?;
        Ok(true)
    }
}
