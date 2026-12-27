use super::{Edit, Key, NativeEngine, Result, ShimError};
use ba_blend::{Endian,Value};
use glam::{Mat3,Vec3};
use std::collections::{HashMap,HashSet};

#[derive(Clone, Copy)]
struct WorkingTransform {
    transform: Mat3,
    clamp_gamut: bool,
}

impl WorkingTransform {
    fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        (self.transform*Vec3::from_array(rgb)).to_array().map(|v| {
            let v = if v.abs() < 5e-5 { 0.0 } else if (1.0-v).abs() < 5e-5 { 1.0 } else { v };
            if self.clamp_gamut { v.clamp(0.0,1.0) } else { v }
        })
    }
}

fn srgb(v: f32) -> f32 {
    if v <= 0.003_130_8 { v.max(0.0)*12.92 } else { 1.055*v.powf(1.0/2.4)-0.055 }
}

fn float(bytes:&[u8],endian:Endian)->f32 {
    let bytes=bytes.try_into().unwrap();
    match endian {Endian::Little=>f32::from_le_bytes(bytes),Endian::Big=>f32::from_be_bytes(bytes)}
}

fn rgb(bytes:&[u8],endian:Endian)->[f32;3] {
    std::array::from_fn(|i|float(&bytes[4*i..4*i+4],endian))
}

fn store(bytes:&mut [u8],rgb:[f32;3],endian:Endian) {
    for (c,v) in bytes.chunks_exact_mut(4).zip(rgb) {
        c.copy_from_slice(&match endian {Endian::Little=>v.to_le_bytes(),Endian::Big=>v.to_be_bytes()});
    }
}

fn record(owner: u64, data: Value<'_>) -> Key {
    if owner == data.old() { Key::id(owner) } else { Key::data(owner,data.old()) }
}

fn rgb_offset(e: &mut Edit<'_>, key: Key, offset: usize, transform: WorkingTransform, vector: bool) -> Result<Option<[f32; 3]>> {
    let src=e.bytes(key)?.get(offset..offset+12).ok_or_else(||ShimError::value("truncated scene-linear color"))?;
    let endian=e.file.header().endian;
    let old=rgb(src,endian);
    if old.iter().any(|v| !v.is_finite()) { return Ok(None); }
    let length=if vector {(old[0]*old[0]+old[1]*old[1]+old[2]*old[2]).sqrt()} else { 1.0 };
    if length == 0.0 || !length.is_finite() { return Ok(Some(old)); }
    let converted=transform.apply(old.map(|v|v/length)).map(|v|v*length);
    if old != converted { store(&mut e.bytes_mut(key)?[offset..offset+12],converted,endian); }
    Ok(Some(converted))
}

struct Visit {
    transform: WorkingTransform,
    trees: HashSet<u64>,
    columns: HashMap<u64,(Key,usize)>,
}

impl Visit {
    fn color(&self,e: &mut Edit<'_>,owner: u64,v:Value<'_>, field:&str) -> Result<()> {
        if let Some(f)=v.field(field) { rgb_offset(e, record(owner,v), f.offset(), self.transform, false)?; }
        Ok(())
    }

    fn legacy(&self,e:&mut Edit<'_>,owner:u64,v:Value<'_>,field:&str,legacy:&str) -> Result<()> {
        if let Some(f)=v.field(field)
            && let Some(new)=rgb_offset(e,record(owner,v),f.offset(),self.transform,false)?
            && v.field(legacy).is_some()
        { e.floats(record(owner,v),legacy,&new.map(srgb))?; }
        Ok(())
    }

    fn ramp(&self,e:&mut Edit<'_>,owner:u64, v:Option<Value<'_>>) -> Result<()> {
        let Some(v)=v.filter(|v|v.ty()=="ColorBand") else {return Ok(());};
        let Some(data)=v.field("data") else {return Ok(());};
        for i in 0..v.int("tot").clamp(0,32) as usize {
            if let Some(color)=data.at(i).and_then(|item|item.field("r")) {
                rgb_offset(e,record(owner,v),color.offset(),self.transform,false)?;
            }
        }
        Ok(())
    }

    fn attributes(&mut self,owner:u64,storage:Option<Value<'_>>) -> Result<()> {
        let Some(storage)=storage else { return Ok(()); };
        for attr in storage.array("dna_attributes").take(storage.int("dna_attributes_num").max(0) as usize) {
            // Byte colors are always encoded in Rec.709 sRGB independent of working space.
            if attr.int("data_type")!=10 {continue;}
            let Some(memory)=attr.follow("data") else {continue;};
            let count=match attr.int("storage_type") {0=>memory.int("size"),1=>1,_=>continue};
            let address=memory.ptr("data");
            if address==0 || count<=0 {continue;}
            let key=Key::data(owner,address);
            let len=usize::try_from(count).ok().and_then(|n|n.checked_mul(16)).ok_or_else(||ShimError::range("invalid float color column size"))?;
            let size=&mut self.columns.entry(address).or_insert((key,len)).1;
            *size=(*size).max(len);
        }
        Ok(())
    }

    fn convert_attributes(&self,e:&mut Edit<'_>)->Result<()> {
        let endian=e.file.header().endian;
        for &(key,len) in self.columns.values() {
            let data=e.bytes_mut(key)?.get_mut(..len).ok_or_else(||ShimError::value("truncated float color column"))?;
            for value in data.chunks_exact_mut(16) {
                let a=float(&value[12..16],endian);
                let old=rgb(value,endian);
                if !a.is_finite() || old.iter().any(|v|!v.is_finite()) {continue;}
                let straight=if a==0.0 {old} else {old.map(|v|v/a)};
                let converted=self.transform.apply(straight);
                store(value,if a==0.0 {converted} else {converted.map(|v|v*a)},endian);
            }
        }
        Ok(())
    }

    fn tree(&mut self,e:&mut Edit<'_>,owner:u64,tree:Value<'_>) -> Result<()> {
        if !self.trees.insert(tree.old()) {return Ok(());}
        let owner=if e.file.id_block_meta(tree.old()).is_some() {tree.old()} else {owner};
        for node in tree.list("nodes") {
            let kind=node.string("idname");
            if matches!(kind,"ShaderNodeNormalMap"|"ShaderNodeVectorDisplacement") {continue;}
            for (sockets,input) in [("inputs",true),("outputs",false)] {
                for socket in node.list(sockets) {
                    let Some(default)=socket.follow("default_value") else {continue;};
                    if default.ty()=="bNodeSocketValueRGBA" {self.color(e,owner,default,"value")?;}
                    else if input && default.ty()=="bNodeSocketValueVector" {
                        let name=socket.string("name");
                        if matches!(name,"Subsurface Radius"|"Subsurface Radius Scale")
                            || kind=="ShaderNodeSubsurfaceScattering" && name=="Radius"
                            || kind=="ShaderNodeBsdfMetallic" && matches!(name,"IOR"|"Extinction")
                        {
                            if let Some(f)=default.field("value") {
                                rgb_offset(e,record(owner,default),f.offset(),self.transform,true)?;
                            }
                        }
                    }
                }
            }
            if let Some(value)=node.follow("storage") {
                match value.ty() {
                    "NodeInputColor"=>self.color(e,owner,value,"color")?,
                    "ColorBand"=>self.ramp(e,owner,Some(value))?,
                    _=>(),
                }
            }
        }
        if let Some(root)=tree.field("tree_interface.root_panel") {
            let mut panels=vec![root];
            let mut seen=HashSet::new();
            while let Some(panel)=panels.pop() {
                for ptr in panel.pointers("items_array").take(panel.int("items_num").max(0) as usize) {
                    if !seen.insert(ptr) {continue;}
                    let Some(item)=panel.get(ptr) else {continue;};
                    if item.ty()=="bNodeTreeInterfacePanel" {panels.push(item);}
                    if let Some(data)=item.follow("socket_data").filter(|data|data.ty()=="bNodeSocketValueRGBA") {
                        self.color(e,owner,data,"value")?;
                    }
                }
            }
        }
        Ok(())
    }

    fn datablock(&mut self,e:&mut Edit<'_>,code:&str,id:Value<'_>) -> Result<()> {
        let owner=id.old();
        match code {
            "BR" => {
                self.legacy(e,owner,id,"color","rgb")?;
                self.legacy(e,owner,id,"secondary_color","secondary_rgb")?;
                self.ramp(e,owner,id.follow("gradient"))?;
            }
            "PL" => for color in id.list("colors") {self.legacy(e,owner,color,"color","rgb")?;},
            "LA"|"LS" => self.color(e,owner,id,"r")?,
            "WO" => self.color(e,owner,id,"horr")?,
            "MA" => {
                for key in ["r","specr","line_col"] {self.color(e,owner,id,key)?;}
                if let Some(gp)=id.follow("gp_style") {
                    for key in ["stroke_rgba","fill_rgba"] {self.color(e,owner,gp,key)?;}
                    self.ramp(e,owner,gp.follow("gradient"))?;
                }
            }
            "OB" => {
                self.color(e,owner,id,"color")?;
                for effect in id.list("shader_fx") {
                    let colors:&[&str]=match effect.ty() {
                        "ColorizeShaderFxData"=>&["low_color","high_color"],
                        "GlowShaderFxData"=>&["glow_color","select_color"],
                        "RimShaderFxData"=>&["rim_rgb","mask_rgb"],
                        "ShadowShaderFxData"=>&["shadow_rgba"],
                        _=>&[],
                    };
                    for key in colors {self.color(e,owner,effect,key)?;}
                }
                for modifier in id.list("modifiers").filter(|m|m.ty()=="GreasePencilTintModifierData") {
                    self.color(e,owner,modifier,"color")?;
                    self.ramp(e,owner,modifier.follow("color_ramp"))?;
                }
            }
            "SC" => if let Some(settings)=id.follow("toolsettings") {
                for key in ["imapaint.paint.unified_paint_settings.color","imapaint.paint.unified_paint_settings.secondary_color"] {
                    self.color(e,owner,settings,key)?;
                }
                for key in ["vpaint","wpaint","sculpt","gp_paint","gp_vertexpaint","gp_sculptpaint","gp_weightpaint","curves_sculpt"] {
                    if let Some(paint)=settings.follow(key) {
                        for path in ["paint.unified_paint_settings.color","paint.unified_paint_settings.secondary_color"] {
                            self.color(e,owner,paint,path)?;
                        }
                    }
                }
            },
            "GP" => {
                for key in ["onion_skinning_settings.color_before","onion_skinning_settings.color_after"] { self.color(e,owner,id,key)?; }
                if let Some(group)=id.follow("root_group_ptr") {
                    let mut groups=vec![group];
                    let mut seen=HashSet::new();
                    while let Some(group)=groups.pop() {
                        if !seen.insert(group.old()) {continue;}
                        for child in group.list("children") {
                            self.color(e,owner,child,"base.color")?;
                            if child.ty()=="GreasePencilLayerTreeGroup" {groups.push(child);}
                        }
                    }
                }
                self.attributes(owner,id.field("attribute_storage"))?;
            }
            "ME"|"PT"=>self.attributes(owner,id.field("attribute_storage"))?,
            "CV"=>self.attributes(owner,id.field("geometry.attribute_storage"))?,
            "NT"=>self.tree(e,owner,id)?,
            _=>(),
        }
        if let Some(tree)=id.follow("nodetree") {self.tree(e,owner,tree)?;}
        Ok(())
    }
}

impl NativeEngine {
    /// Translate authored scene-linear color values. Encoded external/packed images and
    /// Rec.709 byte attributes remain in their declared space; their decoded caches are discarded.
    pub fn set_working_color_space(&mut self, name:&str, convert:bool) -> Result<bool> {
        let current=self.apidata_global("colorspace.working_space");
        let current=current.as_str().unwrap_or("Linear Rec.709");
        if current==name {return Ok(false);}
        let target=Mat3::from_cols_array_2d(&self.ocio_scene_linear_to_xyz(name)?).transpose();
        let basis=target.to_cols_array();
        if !target.is_finite() || target.determinant().abs()<1e-8 {
            return Err(ShimError::value("working space has a singular RGB-to-XYZ matrix"));
        }
        let transform=if convert {
            let mut source=self.document().ids("GLOB").next()
                .map_or(Mat3::ZERO,|global|Mat3::from_cols_array(&global.floats::<9>("colorspace_scene_linear_to_xyz")));
            if source==Mat3::ZERO {
                source=Mat3::from_cols_array_2d(&self.ocio_scene_linear_to_xyz(current)?).transpose();
            }
            let transform=target.inverse()*source;
            if !transform.is_finite() || transform.determinant().abs()<1e-8 {
                return Err(ShimError::value("invalid scene-linear conversion matrix"));
            }
            let m=transform.to_cols_array();
            if m.into_iter().zip(Mat3::IDENTITY.to_cols_array()).all(|(a,b)|(a-b).abs()<1e-6) {None}
            else {Some(WorkingTransform {transform,clamp_gamut:m.into_iter().any(|x|x<0.0)})}
        } else {None};
        self.edit(|e| {
            let file=e.file;
            let global=file.ids("GLOB").next().ok_or_else(||ShimError::missing("file global settings"))?;
            if let Some(transform)=transform {
                let mut visit=Visit{transform,trees:HashSet::new(),columns:HashMap::new()};
                for code in ["BR","PL","LA","LS","WO","MA","OB","SC","GP","ME","PT","CV","NT","TE"] {
                    for id in file.ids(code) {visit.datablock(e,code,id)?;}
                }
                visit.convert_attributes(e)?;
            }
            let key=Key::id(global.old());
            e.string(key,"colorspace_scene_linear_name",name)?;
            e.floats(key,"colorspace_scene_linear_to_xyz",&basis)
        })?;
        let images=self.items(super::Kind::Image);
        for image in images { self.image_editor_clear_file_passes(image); }
        Ok(true)
    }
}
