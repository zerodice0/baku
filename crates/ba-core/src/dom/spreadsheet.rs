use super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value;

#[derive(Clone, Copy)]
pub struct SpreadsheetColumn {
    pub index: usize,
    pub width: f32,
}

fn viewer_element(r: Value<'_>) -> (&str, u64, i64, i64) {
    let (ptr,id,item)=match r.ty() {
        "IDViewerPathElem"=>(r.ptr("id"),0,0),
        "ModifierViewerPathElem"=>(0,r.int("modifier_uid"),0),
        "SimulationZoneViewerPathElem"=>(0,r.int("sim_output_node_id"),0),
        "RepeatZoneViewerPathElem"=>(0,r.int("repeat_output_node_id"),r.int("iteration")),
        "ForeachGeometryElementZoneViewerPathElem"=>(0,r.int("zone_output_node_id"),r.int("index")),
        "EvaluateClosureNodeViewerPathElem"=>(r.ptr("source_node_tree"),r.int("evaluate_node_id"),r.int("source_output_node_id")),
        _=>(0,r.int("node_id"),0),
    };
    (r.ty(),ptr,id,item)
}

fn bundle_items<'a>(path: Value<'a>) -> impl Iterator<Item=&'a str> {
    path.array("bundle_path").take(path.int("bundle_path_num").max(0) as usize)
        .map(|elem|elem.string("identifier"))
}

fn column_width(kind:&str) -> f32 {
    match kind {
        "FLOAT_VECTOR" => 9.0,
        "FLOAT2"|"INT16_2D"|"INT32_2D" => 6.0,
        "FLOAT_COLOR"|"BYTE_COLOR"|"QUATERNION"|"FLOAT4"|"FLOAT4X4" => 12.0,
        "BOOLEAN" => 2.0,
        "STRING" => 10.0,
        _ => 3.0,
    }
}

const ATTR_KIND: &[&str] = &["BOOLEAN","INT8","INT16_2D","INT","INT32_2D","FLOAT","FLOAT2","FLOAT_VECTOR","FLOAT4X4","BYTE_COLOR","FLOAT_COLOR","QUATERNION","STRING","FLOAT4"];

fn attr_schema(storage: Option<Value<'_>>, domain:i64, internal:bool, seed: &mut Vec<(String,f32)>) {
    if let Some(storage)=storage {
        for a in storage.array("dna_attributes").take(storage.int("dna_attributes_num").max(0) as usize) {
            let name=a.string("name");
            if a.int("domain")==domain && !name.is_empty() && (internal || !name.starts_with('.'))
                && let Some(kind)=ATTR_KIND.get(a.int("data_type") as usize)
            { seed.push((name.into(),column_width(kind))); }
        }
    }
}

fn viewer_request(geo:Value<'_>,component:&str,domain:&str) -> Result<serde_json::Value> {
    use serde_json::json;
    let mut elements=geo.list("viewer_path.path");
    elements.next().filter(|el|el.ty()=="IDViewerPathElem")
        .ok_or_else(||ShimError::missing("Spreadsheet Viewer object"))?;
    let modifier=elements.next().filter(|el|el.ty()=="ModifierViewerPathElem")
        .ok_or_else(||ShimError::missing("Spreadsheet Viewer modifier"))?.int("modifier_uid");
    let (mut groups,mut zones)=(Vec::new(),Vec::new());
    let mut viewer=None;
    let mut closure=None;
    for e in elements {
        match e.ty() {
            "GroupNodeViewerPathElem"=>groups.push(e.int("node_id")),
            "ViewerNodeViewerPathElem"=>viewer=Some(e.int("node_id")),
            "SimulationZoneViewerPathElem"=>zones.push(json!({"type":"SIMULATION","node":e.int("sim_output_node_id")})),
            "RepeatZoneViewerPathElem"=>zones.push(json!({"type":"REPEAT","node":e.int("repeat_output_node_id"),"iteration":e.int("iteration")})),
            "ForeachGeometryElementZoneViewerPathElem"=>zones.push(json!({"type":"FOREACH","node":e.int("zone_output_node_id"),"index":e.int("index")})),
            "EvaluateClosureNodeViewerPathElem"=>closure=Some(json!({"node":e.int("evaluate_node_id"),"source_output":e.int("source_output_node_id")})),
            ty=>return Err(ShimError::unsupported(format!("unknown Viewer path item {ty}"))),
        }
    }
    let viewer=viewer.ok_or_else(||ShimError::missing("Spreadsheet Viewer node"))?;
    let item=geo.int("viewer_item_identifier");
    let bundle=geo.field("viewer_item_bundle_path").into_iter().flat_map(bundle_items).collect::<Vec<_>>();
    let geometry_bundle=geo.field("geometry_bundle_path").into_iter().flat_map(bundle_items).collect::<Vec<_>>();
    Ok(json!({"modifier":modifier,"groups":groups,"viewer":viewer,"item":(item!=0).then_some(item),
        "page":{"start":0,"end":0,"component":component,"domain":domain,
            "bundle":bundle,"geometry_bundle":geometry_bundle,"zones":zones,"closure":closure}}))
}

fn active_table(space: Value<'_>) -> Option<Value<'_>> {
    let keys = ["base.type", "geometry_component_type", "attribute_domain", "object_eval_state", "geometry_item_type", "layer_index", "viewer_item_identifier", "instance_ids_num", "viewer_item_bundle_path.bundle_path_num", "geometry_bundle_path.bundle_path_num"];
    let g = space.field("geometry_id")?;
    let same = |id: Value<'_>| {
        if !keys.into_iter().all(|key| id.int(key) == g.int(key)) { return false; }
        if id.data("instance_ids")!=g.data("instance_ids") {return false;}
        for field in ["viewer_item_bundle_path","geometry_bundle_path"] {
            let (Some(a),Some(b))=(id.field(field),g.field(field)) else {return false;};
            if a.int("closure_input_output")!=b.int("closure_input_output") || !bundle_items(a).eq(bundle_items(b)) {return false;}
        }
        let a = id.list("viewer_path.path");
        let b = g.list("viewer_path.path");
        a.map(viewer_element).eq(b.map(viewer_element))
    };
    space.pointers("tables").take(space.int("num_tables").max(0) as usize).filter_map(|ptr| space.get(ptr))
        .find(|table| table.follow("id").is_some_and(same))
}

impl NativeEngine {
    pub fn spreadsheet_filter(&mut self, space: Handle, remove: Option<usize>) -> Result<bool> {
        let v = self.value(space)?;
        if v.ty() != "SpaceSpreadsheet" { return Err(ShimError::value("expected Spreadsheet space")); }
        if let Some(index) = remove {
            let Some(filter) = v.list("row_filters").nth(index) else { return Ok(false); };
            let key = Key::data(space.owner(), filter.old());
            let text = filter.ptr("value_string");
            self.edit(|e| {
                e.unlink(space.key, "row_filters", key)?;
                if text != 0 { e.delete(Key::data(space.owner(), text))?; }
                e.delete(key)
            })?;
        } else {
            self.edit(|e| {
                let item = e.add(space.owner(), "SpreadsheetRowFilter", 1)?;
                e.int(item, "flag", 5)?;
                e.int(item, "operation", 2)?;
                e.floats(item, "threshold", &[0.01])?;
                e.push(space.key, "row_filters", item)
            })?;
        }
        Ok(true)
    }

    pub fn spreadsheet_source(&mut self, space: Handle, component: i64, domain: i64) -> Result<()> {
        self.value(space)?;
        self.edit(|e| {
            e.int(space.key, "geometry_id.geometry_component_type", component)?;
            e.int(space.key, "geometry_id.attribute_domain", domain)
        })
    }

    pub fn spreadsheet_pin(&mut self, space: Handle, active: Option<Handle>) -> Result<()> {
        let v = self.value(space)?;
        let flag = v.int("flag");
        let insert = flag & 1 == 0 && v.ptr("geometry_id.viewer_path.path.first") == 0;
        self.edit(|e| {
            if insert && let Some(object) = active {
                let el = e.add(space.owner(), "IDViewerPathElem", 1)?;
                e.ptr(el, "id", object.old())?;
                e.push(space.key, "geometry_id.viewer_path.path", el)?;
            }
            e.int(space.key, "flag", flag ^ 1)
        })
    }

    pub fn spreadsheet_prepare_mesh_columns(&mut self, space: Handle, object: Option<Handle>, warnings: &mut Vec<String>) -> Result<bool> {
        let space_data = self.value(space)?;
        if active_table(space_data).is_some() { return Ok(true); }
        let Some(geometry) = space_data.field("geometry_id") else { return Ok(false); };
        if geometry.int("geometry_item_type") != 0 || geometry.int("instance_ids_num") != 0 { return Ok(false); }
        let eval=geometry.int("object_eval_state");
        let pinned=geometry.list("viewer_path.path").next().filter(|el|el.ty()=="IDViewerPathElem").map(|el|el.ptr("id"));
        let use_path=eval==2 || space_data.int("flag")&1!=0;
        let object=if use_path {pinned.and_then(|ptr|self.handle(Key::id(ptr)).ok())} else {object};
        let Some(object)=object else {return Ok(false);};
        let obj=self.value(object)?;
        if obj.ty()!="Object" {return Ok(false);}
        let component=match geometry.int("geometry_component_type") {
            0=>"mesh",1=>"pointcloud",2=>"instances",3=>"volume",4=>"curves",6=>"grease_pencil",
            _=>return Ok(false),
        };
        let domain_id=geometry.int("attribute_domain");
        let domain=if component=="volume" {"GRID"} else {
            let Some(domain)=["POINT","EDGE","FACE","CORNER","CURVE","INSTANCE","LAYER"].get(domain_id as usize) else {return Ok(false);};
            domain
        };
        let internal=space_data.int("flag")&4!=0;
        let show=|name:&str|internal || !name.starts_with('.') || name==".viewer";
        let mut seed=Vec::new();
        if eval==2 {
            let result=self.evaluated_viewer_geometry(object,viewer_request(geometry,component,domain)?)?;
            for attr in result[component]["attributes"].as_array().into_iter().flatten() {
                if attr["domain"].as_str()!=Some(domain) {continue;}
                if let (Some(name),Some(kind))=(attr["name"].as_str(),attr["data_type"].as_str()) && show(name) {
                    seed.push((name.into(),column_width(kind)));
                }
            }
        } else if let Some(data)=obj.follow("data") {
            match (component,data.ty()) {
                ("mesh","Mesh") if eval==1 || obj.ptr("modifiers.first")==0 => {
                    for attr in self.mesh_attributes(object)? {
                        if attr.domain==domain && show(&attr.name) {seed.push((attr.name,column_width(attr.data_type)));}
                    }
                }
                ("mesh","Mesh") => {
                    let Some(mesh)=self.evaluated_polygon_mesh(object,warnings)? else {return Ok(false);};
                    if domain=="POINT" {seed.push(("position".into(),9.0));}
                    if domain=="FACE" && mesh.material_indices.iter().any(|&i|i!=0) {seed.push(("material_index".into(),3.0));}
                    seed.extend(mesh.float2_attributes.into_iter().filter(|a|a.domain.as_str()==domain && show(&a.name)).map(|a|(a.name,6.0)));
                    seed.extend(mesh.colors.into_iter().filter(|a|a.domain.as_str()==domain && show(&a.name)).map(|a|(a.name,12.0)));
                }
                ("curves","Curves") if eval==1 || obj.ptr("modifiers.first")==0 => {
                    attr_schema(data.field("geometry.attribute_storage"),domain_id,internal,&mut seed);
                }
                ("pointcloud","PointCloud") if eval==1 || obj.ptr("modifiers.first")==0 => {
                    attr_schema(data.field("attribute_storage"),domain_id,internal,&mut seed);
                }
                ("grease_pencil","GreasePencil") if domain=="LAYER" && (eval==1 || obj.ptr("modifiers.first")==0) => {
                    seed.push(("Name".into(),10.0));
                    attr_schema(data.field("attribute_storage"),domain_id,internal,&mut seed);
                }
                _=>return Ok(false),
            }
        }
        if seed.is_empty() { return Ok(false); }
        self.edit_view_state(|e| {
            let state = e.value(space.key)?;
            let key = state.field("geometry_id").ok_or_else(|| ShimError::missing("Spreadsheet geometry ID"))?;
            let owner = space.owner();
            let id = e.add(owner,"SpreadsheetTableIDGeometry",1)?;
            e.bytes_mut(id)?.copy_from_slice(key.bytes());
            e.ptr(id,"viewer_path.path.first",0)?;
            e.ptr(id,"viewer_path.path.last",0)?;
            for element in key.list("viewer_path.path") {
                let clone = e.add(owner,element.ty(),1)?;
                let data = e.bytes_mut(clone)?;
                data.copy_from_slice(element.bytes());
                let label=element.string("base.ui_name");
                if !label.is_empty() {
                    let mut text=Vec::with_capacity(label.len()+1);
                    text.extend_from_slice(label.as_bytes());
                    text.push(0);
                    let bytes=e.raw(owner,&text)?;
                    e.ptr(clone,"base.ui_name",bytes.old)?;
                }
                e.push(id,"viewer_path.path",clone)?;
            }
            for field in ["viewer_item_bundle_path","geometry_bundle_path"] {
                let Some(path)=key.field(field) else {continue;};
                let count=path.int("bundle_path_num").max(0) as usize;
                if count==0 {continue;}
                let copy=e.add(owner,"SpreadsheetBundlePathElem",count)?;
                for (i,identifier) in bundle_items(path).enumerate() {
                    let mut text=Vec::with_capacity(identifier.len()+1);
                    text.extend_from_slice(identifier.as_bytes());
                    text.push(0);
                    let bytes=e.raw(owner,&text)?;
                    e.bytes_mut(copy)?[i*8..i*8+8].copy_from_slice(&bytes.old.to_le_bytes());
                }
                e.ptr(id,&format!("{field}.bundle_path"),copy.old)?;
            }
            let table = e.add(owner,"SpreadsheetTable",1)?;
            let mut columns = Vec::with_capacity(seed.len()*8);
            for (name,width) in &seed {
                let column = e.add(owner,"SpreadsheetColumn",1)?;
                let column_id = e.add(owner,"SpreadsheetColumnID",1)?;
                let mut string = name.as_bytes().to_vec();
                string.push(0);
                let name = e.raw(owner,&string)?;
                e.ptr(column_id,"name",name.old)?;
                e.ptr(column,"id",column_id.old)?;
                e.floats(column,"width",std::slice::from_ref(width))?;
                columns.extend_from_slice(&column.old.to_le_bytes());
            }
            let count = columns.len()/8;
            let columns = e.raw(owner,&columns)?;
            e.ptr(table,"id",id.old)?;
            e.ptr(table,"columns",columns.old)?;
            e.int(table,"num_columns",count as i64)?;
            let tables_old = state.ptr("tables");
            let mut tables: Vec<_> = state.pointers("tables").take(state.int("num_tables").max(0) as usize)
                .flat_map(u64::to_le_bytes).collect();
            tables.extend_from_slice(&table.old.to_le_bytes());
            let ptr = e.raw(owner,&tables)?;
            e.ptr(space.key,"tables",ptr.old)?;
            e.int(space.key,"num_tables",(tables.len()/8) as i64)?;
            if tables_old != 0 { e.delete(Key::data(owner,tables_old))?; }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn spreadsheet_columns(&self, space: Handle) -> Result<Vec<SpreadsheetColumn>> {
        let Some(table) = active_table(self.value(space)?) else { return Ok(Vec::new()); };
        Ok(table.pointers("columns").take(table.int("num_columns").max(0) as usize).enumerate().filter_map(|(index, ptr)| {
            let c = table.get(ptr)?;
            (c.int("flag") & 1 == 0).then_some(SpreadsheetColumn { index, width: c.float("width") as f32 })
        }).collect())
    }

    pub fn spreadsheet_column_edit(&mut self, space: Handle, from: usize, to: usize, width: Option<f32>) -> Result<bool> {
        let Some(table) = active_table(self.value(space)?) else { return Ok(false); };
        let count = table.int("num_columns").max(0) as usize;
        let Some(ptr) = table.pointers("columns").nth(from).filter(|_| from < count && to < count) else { return Ok(false); };
        let key = Key::data(space.owner(), table.old());
        let columns = Key::data(space.owner(), table.ptr("columns"));
        let flag = table.int("flag");
        self.edit(|edit| {
            if let Some(width) = width { edit.floats(Key::data(space.owner(), ptr), "width", &[width])?; }
            else if from != to {
                let lo = from.min(to) * 8;
                let hi = (from.max(to) + 1) * 8;
                let data = edit.bytes_mut(columns)?.get_mut(lo..hi).ok_or_else(|| ShimError::value("truncated spreadsheet column array"))?;
                if from < to { data.rotate_left(8); } else { data.rotate_right(8); }
            }
            edit.int(key, "flag", flag | 1)
        })?;
        Ok(true)
    }
}
