use super::{NativeEngine,Kind,RenderOutput,render_id_preview};
use ba_core::dom::{Handle,Result,ShimError};

const SCENE:&[u8]=include_bytes!("../../native_script_ops/ops/library_outliner/preview_scene.blend");

fn socket(engine:&NativeEngine,node:Handle,side:&str,name:&str)->Result<Option<Handle>> {
    Ok(engine.collection_items(node,side)?.into_iter().find(|&h|engine.value(h).is_ok_and(|s|
        s.int("flag")&8==0&&(name.is_empty()||s.string("identifier")==name||s.string("name")==name))))
}

fn route(
    engine:&mut NativeEngine,tree:Handle,node:Handle,terminal:&str,world:bool,
    source:Option<(Handle,Handle)>,
)->Result<bool> {
    let mut output=None;
    for h in engine.nodes(tree)? {
        let value=engine.value(h)?;
        if value.string("idname")==terminal&&(output.is_none()||value.int("flag")&64!=0) {
            output=Some(h);
        }
    }
    // Existing output nodes already evaluate the proper material/world closures.
    let Some((source,port))=source else {
        if engine.value(node)?.string("idname")!=terminal {return Ok(false);}
        engine.set_bool(node,"is_active_output",true)?;
        return Ok(true);
    };
    let output=match output {Some(h)=>h,None=>engine.create_node(tree,terminal,"Preview Output")?};
    engine.set_bool(output,"is_active_output",true)?;
    let input=socket(engine,output,"inputs","Surface")?.ok_or_else(||ShimError::missing("preview surface input"))?;
    for link in engine.collection_items(tree,"links")? {
        if engine.value(link)?.ptr("tonode")==output.old() {engine.remove_link(tree,link)?;}
    }
    if engine.value(port)?.int("type")==3 {
        engine.create_link(tree,source,port,output,input)?;
    } else {
        let id=if world {"ShaderNodeBackground"} else {"ShaderNodeEmission"};
        let bridge=engine.create_node(tree,id,"Preview Value")?;
        let color=socket(engine,bridge,"inputs","Color")?.ok_or_else(||ShimError::missing("preview color input"))?;
        let closure=socket(engine,bridge,"outputs","")?.ok_or_else(||ShimError::missing("preview closure output"))?;
        engine.create_link(tree,source,port,bridge,color)?;
        engine.create_link(tree,bridge,closure,output,input)?;
    }
    Ok(true)
}

pub(crate) fn shader(engine:&NativeEngine,tree:Handle,node:Handle,side:u32)->Result<Option<RenderOutput>> {
    let record=engine.value(node)?;
    if record.ty()!="bNode"||!engine.value(tree)?.list("nodes").any(|n|n.old()==node.old()) {return Ok(None);}
    let name=record.string("name").to_owned();
    let root=[Kind::Material,Kind::World,Kind::Light].into_iter().find_map(|kind|
        engine.items(kind).into_iter().find(|&id|engine.value(id).is_ok_and(|v|v.ptr("nodetree")==tree.old())).map(|id|(kind,id)));
    let world=root.is_some_and(|(kind,_)|kind==Kind::World);
    let light=root.is_some_and(|(kind,_)|kind==Kind::Light);
    let path=engine.file_path();
    let mut preview=NativeEngine::from_bytes_at(SCENE,path.clone().into(),engine.gpu_enabled())?;
    let render_source=root.map_or(tree,|(_,id)|id);
    let imported=preview.load_ids(engine.document(),&path,&[render_source.old()],ba_blend::linker::Mode::Append)?[0];
    let scene=preview.active_scene()?;
    let authored_scene=engine.active_scene()?;
    let renderer=match engine.value(authored_scene)?.string("r.engine") {
        "CYCLES"=>"CYCLES",
        _=>"BLENDER_EEVEE",
    };
    preview.scene_set_frame(engine.frame())?;
    preview.rna_set_bool("scene.render.film_transparent",!world)?;
    for property in ["display_settings.display_device","view_settings.view_transform","view_settings.look","view_settings.exposure","view_settings.gamma"] {
        preview.set_json(scene,property,engine.get_json(authored_scene,property)?)?;
    }
    let collection=preview.ptr(scene,"collection")?.ok_or_else(||ShimError::missing("preview scene collection"))?;
    for child in preview.collection_items(collection,"children")? {
        let keep=if world{"Sky"}else if light{"Lamp"}else{"Sphere"};
        let show=preview.value(child)?.id_name()==keep;
        preview.set_bool(child,"hide_render",!show)?;
    }
    let (material,active_tree,active_node,source)=if root.is_some() {
        let tree=preview.ptr(imported,"nodetree")?.ok_or_else(||ShimError::missing("preview shader tree"))?;
        let node=preview.find_node(tree,&name)?;
        let source=socket(&preview,node,"outputs","")?.map(|port|(node,port));
        (imported,tree,node,source)
    } else {
        let node=preview.find_node(imported,&name)?;
        let Some(port)=socket(&preview,node,"outputs","")? else{return Ok(None);};
        let socket_type=preview.value(port)?.string("idname").to_owned();
        let group_output=match preview.nodes(imported)?.into_iter().find(|&n|preview.value(n).is_ok_and(|v|
            v.string("idname")=="NodeGroupOutput"&&v.int("flag")&64!=0)) {
            Some(output)=>output,
            None=>preview.create_node(imported,"NodeGroupOutput","Preview Group Output")?,
        };
        preview.set_bool(group_output,"is_active_output",true)?;
        let (identifier,_,_,_)=preview.tree_interface_new_socket(imported,"Node Preview","OUTPUT",&socket_type,"")?;
        let output=socket(&preview,group_output,"inputs",&identifier)?.ok_or_else(||ShimError::missing("preview group output"))?;
        preview.create_link(imported,node,port,group_output,output)?;
        let material=preview.create(Kind::Material,"Node Preview Material")?;
        preview.enable_nodes(material)?;
        let tree=preview.node_tree(material)?.ok_or_else(||ShimError::missing("preview material tree"))?;
        let group=preview.create_node(tree,"ShaderNodeGroup","Preview Tree")?;
        preview.set_ptr(group,"node_tree",Some(imported))?;
        let port=socket(&preview,group,"outputs",&identifier)?.ok_or_else(||ShimError::missing("preview group socket"))?;
        (material,tree,group,Some((group,port)))
    };
    let terminal=if world {"ShaderNodeOutputWorld"} else if light {"ShaderNodeOutputLight"} else {"ShaderNodeOutputMaterial"};
    if !route(&mut preview,active_tree,active_node,terminal,world,source)? {return Ok(None);}
    if world {
        preview.set_ptr(scene,"world",Some(material))?;
    } else if light {
        let world=preview.create(Kind::World,"Preview Light World")?;
        preview.enable_world_nodes(world)?;
        let tree=preview.node_tree(world)?.ok_or_else(||ShimError::missing("preview world shader"))?;
        let node=preview.find_node(tree,"Background")?;
        let color=socket(&preview,node,"inputs","Color")?.ok_or_else(||ShimError::missing("preview background input"))?;
        preview.set_socket_color(color,[0.;4])?;
        preview.set_ptr(scene,"world",Some(world))?;
        for object in preview.items(Kind::Object) {
            let value=preview.value(object)?;
            if value.id_name().starts_with('p')&&value.int("type")==10 {preview.set_ptr(object,"data",Some(material))?;}
        }
    } else {
        for object in preview.items(Kind::Object) {
            let value=preview.value(object)?;
            let slot=(value.int("actcol")-1).max(0);
            if value.id_name().starts_with('p')&&slot<value.int("totcol") {
                let data=preview.ptr(object,"data")?.ok_or_else(||ShimError::missing("preview mesh"))?;
                preview.set_material_slot(data,slot as usize,Some(material))?;
            }
        }
    }
    render_id_preview(&mut preview,renderer,side as i32).map(Some).map_err(|e|ShimError::value(e.message))
}
