use super::surface::{self, Definition, Target, shader_attributes};
use anyhow::{Context, Result};
use ba_blend::{Blend, material::{Link, Mix, Node, NodeTree, Socket, SocketValue as S}};
use ba_scene_graph::{MaterialGraph, Scene, shader::Value};
use std::path::Path;

pub(crate) const COLOR: &str = ".cycles.attr.Color";
pub(crate) const ALPHA: &str = ".cycles.attr.Alpha";
pub(crate) const UV: [&str; 2] = [".cycles.uv.along_stroke", ".cycles.uv.along_stroke_tips"];
const ATTRIBUTE: &str = "BakuFreestyleAttribute";

pub(super) fn attribute(node: &Node) -> Option<Definition> {
    if node.idname != ATTRIBUTE { return None; }
    Some(Definition::new("attribute").param("attribute", Value::Str(node.label.clone()))
        .out("Color", "color").out("Alpha", "alpha").out("UV", "vector"))
}

pub(crate) fn render_settings(file: &Blend<'_>, scene: &mut Scene) -> Result<()> {
    // The Cycles worker only reads Blender film and sampling settings from
    // Blender-derived snapshots. The stroke mesh is built from this file too.
    scene.provenance = format!("ba-blend {}", file.header().version);
    if let Some(source) = super::source_scene(file) {
        scene.frame = source.int("r.cfra") as i32;
        scene.subframe = source.float("r.subframe");
        if let Some(render) = source.field("r") { scene.fps = super::render_fps(render); }
    }
    surface::world_settings::apply_for_render(file, scene, Some(1))?;
    scene.render.shutter = [0.; 2];
    Ok(())
}

pub(crate) fn vertex_data(scene: &mut Scene, entity: ba_scene_graph::Id, mesh: &ba_scene_graph::Mesh,
    channels: &[(&str, bool, &[[f32; 4]])],
) {
    let bytes = |values: &[[f32; 4]]| values.iter().flatten().flat_map(|&v| {
        if v == 0. { 0f32.to_le_bytes() } else { v.to_le_bytes() }
    }).collect::<Vec<_>>();
    let raw = |format, stride, count, bytes: Vec<u8>|
        ba_scene_graph::wire::slab_hash(13, format, stride, count, &bytes);
    let coordinates = mesh.positions.iter().flatten().flat_map(|&v| {
        if v == 0. { 0f32.to_le_bytes() } else { v.to_le_bytes() }
    }).collect::<Vec<_>>();
    let indices = mesh.indices.iter().flatten().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
    let positions = raw(7,12,mesh.positions.len() as u64,coordinates);
    let indices = raw(9,12,mesh.indices.len() as u64,indices);
    for &(name, corners, values) in channels {
        let (id,payload) = shader_attributes::encode_baattr02(positions,indices,entity,name,corners,&bytes(values));
        scene.assets.0.insert(id,payload.into());
    }
}

pub(crate) fn material(file: &Blend<'_>, style: ba_blend::Value<'_>, scene: &mut Scene, dir: &Path,
    cycles: bool, warnings: &mut Vec<String>,
) -> Result<(MaterialGraph,bool)> {
    let authored = (style.int("use_nodes") != 0).then(|| style.follow("nodetree")).flatten();
    let mut tree = authored.map_or_else(|| NodeTree {
        old:0, name:"Freestyle".into(), idname:"ShaderNodeTree".into(), description:String::new(),
        tree_type:0, owner_id:0, nodes:Vec::new(), links:Vec::new(),
    }, NodeTree::from_value);
    let output = tree.nodes.iter().find(|node| node.idname == "ShaderNodeOutputLineStyle" && node.flag & 64 != 0).cloned();
    // Blender copies the line-style tree into a material, replacing its
    // UV Along Stroke nodes with named UV Map nodes before material export.
    for node in tree.nodes.iter_mut().filter(|node| node.idname == "ShaderNodeUVAlongStroke") {
        node.idname = ATTRIBUTE.into();
        node.label = UV[usize::from(node.custom1 & 1 != 0)].into();
    }
    let mut next = tree.nodes.iter().flat_map(|node| {
        std::iter::once(node.old).chain(node.inputs.iter().chain(&node.outputs).map(|socket| socket.old))
    }).max().unwrap_or(0);
    let mut node = |kind: &str, ins: &[(&str, S)], outs: &[(&str, S)]| {
        next += 1;
        let old = next;
        let mut sockets = |spec: &[(&str, S)], input| spec.iter().map(|(name,value)| {
            next += 1;
            let id = next;
            let (idname, type_code) = match value {
                S::Float(_) => ("NodeSocketFloat",0), S::Color(_) => ("NodeSocketColor",2),
                _ => ("NodeSocketShader",3),
            };
            Socket { old:id, identifier:(*name).into(), name:(*name).into(), idname:idname.into(),
                type_code, flag:0, in_out:if input { 1 } else { 2 },is_input:input,is_output:!input,
                linked:false,default:value.clone() }
        }).collect();
        Node { old, name:kind.into(), idname:kind.into(), label:String::new(), node_type:0,
            identifier:0,flag:0,location:[0.;2],width:0.,height:0.,custom1:0,custom2:0,custom3:0.,custom4:0.,id:0,
            inputs:sockets(ins,true),outputs:sockets(outs,false),principled:None,noise:None,wave:None,
            image:None,color_ramp:None,bump:None,mix:None,mapping:None,tex_coord:None }
    };
    let rgba = |v| S::Color([v,v,v,1.]);
    let closure = |name| (name, S::None);
    let socket_value = |name: &str, default: S, linked: S| {
        let Some((node,socket)) = output.as_ref().and_then(|node| Some((node,node.input(name)?))) else {
            return default;
        };
        if tree.links.iter().any(|link| link.to_node == node.old && link.to_socket == socket.old) {
            linked
        } else {
            socket.default.clone()
        }
    };
    let mut attr_color = node(ATTRIBUTE,&[],&[("Color",rgba(0.))]);
    attr_color.label = COLOR.into();
    let mut attr_alpha = node(ATTRIBUTE,&[],&[("Color",rgba(0.))]);
    attr_alpha.label = ALPHA.into();
    let mut mix = |factor, color: S, mode, clamp| {
        let factor = match factor { S::Float(v) => v, _ => 0. };
        let color = match color { S::Color(v) => v, S::Float(v) => [v,v,v,1.], _ => [0.,0.,0.,1.] };
        let mut n = node("ShaderNodeMixRGB",&[("Fac",S::Float(factor)),("Color1",rgba(0.)),("Color2",S::Color(color))],&[("Color",rgba(0.))]);
        n.mix = Some(Box::new(Mix { old:n.old,name:n.name.clone(),data_type:2,factor_mode:0,
            clamp_factor:true,clamp_result:clamp,blend_type:mode,factor,factor_vector:[0.;3],a_float:0.,b_float:0.,
            a_vector:[0.;3],b_vector:[0.;3],a_color:[0.;4],b_color:color }));
        n
    };
    let color = mix(socket_value("Color Fac", S::Float(0.),S::Float(0.)),socket_value("Color",rgba(0.),rgba(0.5)),
        output.as_ref().map_or(0, |n| i32::from(n.custom1)), output.as_ref().is_some_and(|n| n.custom2 & 2 != 0));
    let alpha = mix(socket_value("Alpha Fac", S::Float(0.),S::Float(0.)),socket_value("Alpha",S::Float(1.),rgba(0.5)),0,false);
    let emit = node("ShaderNodeEmission",&[("Color",rgba(0.)),("Strength",S::Float(1.))],&[closure("Emission")]);
    let path = node("ShaderNodeLightPath",&[],&[("Is Camera Ray",S::Float(1.))]);
    let only_camera = node("ShaderNodeMixShader",&[("Fac",S::Float(1.)),closure("Shader"),closure("Shader_001")],&[closure("Shader")]);
    let transparent = node("ShaderNodeBsdfTransparent",&[("Color",rgba(1.))],&[closure("BSDF")]);
    let opacity = node("ShaderNodeMixShader",&[("Fac",S::Float(0.)),closure("Shader"),closure("Shader_001")],&[closure("Shader")]);
    let mut sink = node("ShaderNodeOutputMaterial",&[closure("Surface")],&[]);
    sink.flag = 64;
    let mut add = |src: &Node, dst: &Node, index: usize| {
        let (s,d) = (&src.outputs[0], &dst.inputs[index]);
        tree.links.push(Link { old:0,from_node:src.old,to_node:dst.old,from_socket:s.old,to_socket:d.old,
            from_node_name:src.name.clone(),to_node_name:dst.name.clone(),from_socket_name:s.name.clone(),
            to_socket_name:d.name.clone(),from_socket_identifier:s.identifier.clone(),to_socket_identifier:d.identifier.clone(),
            flag:2,multi_input_index:0,muted:false });
    };
    add(&attr_color,&color,1);
    add(&attr_alpha,&alpha,1);
    add(&color,&emit,0);
    add(&path,&only_camera,0);
    add(&emit,&only_camera,2);
    add(&alpha,&opacity,0);
    add(&transparent,&opacity,1);
    add(&only_camera,&opacity,2);
    add(&opacity,&sink,0);
    if let Some(output) = output.as_ref() {
        for link in tree.links.iter_mut().filter(|link| link.to_node == output.old) {
            let Some(index) = output.inputs.iter().position(|socket| socket.old == link.to_socket) else { continue; };
            let target = match index { 0 | 1 => &color, 2 | 3 => &alpha, _ => continue };
            let socket = &target.inputs[if index % 2 == 0 { 2 } else { 0 }];
            link.to_node = target.old;
            link.to_socket = socket.old;
            link.to_socket_name.clone_from(&socket.name);
            link.to_socket_identifier.clone_from(&socket.identifier);
        }
    }
    tree.nodes.extend([attr_color,attr_alpha,color,alpha,emit,path,only_camera,transparent,opacity,sink]);
    let graph = surface::graph_with_context(file, &tree, scene, dir, "ShaderNodeOutputMaterial", "bump", None,
        "Freestyle stroke material", warnings, if cycles { Target::Cycles } else { Target::Eevee })?
        .context("Freestyle synthetic material has no surface")?;
    Ok((graph, authored.is_some()))
}
