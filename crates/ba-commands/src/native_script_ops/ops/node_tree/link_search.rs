use super::*;

fn socket(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("socket").filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "bNodeSocket"))
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && socket(e, t).is_some()
}

#[derive(Clone,Copy)]
enum Candidate<'a> {
    Declaration { idname: &'static str, label: &'static str, name: &'static str, identifier: &'static str },
    Math(&'static str, &'static str),
    Operation { node: &'static str, label: &'static str, op: &'static str, title: &'static str,
        port: &'static str, weight: i32 },
    Compare { title: &'static str, op: &'static str, ty: &'static str, port: &'static str },
    Mix { name: &'static str, kind: &'static str, port: &'static str, blend: Option<&'static str> },
    Item { node: &'static str, label: &'static str, title: &'static str, list: &'static str, ty: &'static str },
    Configured { node: &'static str, label: &'static str, title: &'static str, port: &'static str,
        property: &'static str, value: &'static str },
    Closure,
    Zone { node: &'static str, entry: &'static str, label: &'static str, items: &'static str,
        ty: &'static str, iterations: bool },
    Reroute,
    GroupInput,
    ExistingInput { name: &'a str, identifier: &'a str },
    Asset { group: Handle, label: &'a str, name: &'a str, identifier: &'a str },
}

impl Candidate<'_> {
    fn label(&self) -> String {
        match self {
            Self::Declaration { label, name, .. } => format!("{label} ▸ {name}"),
            Self::Math(_, label) => format!("Math ▸ {label}"),
            Self::Operation { label, title, .. } => format!("{label} ▸ {title}"),
            Self::Compare { title, .. } => format!("Compare ▸ {title}"),
            Self::Mix { name, .. } => format!("Mix ▸ {name}"),
            Self::Item { label, title, .. } | Self::Configured { label, title, .. } => format!("{label} ▸ {title}"),
            Self::Closure => "Closure".into(),
            Self::Zone { label, iterations, .. } => if *iterations { format!("{label} ▸Iterations") } else { (*label).into() },
            Self::Reroute => "Reroute".into(),
            Self::GroupInput => "Group Input".into(),
            Self::ExistingInput { name, .. } => format!("Group Input ▸ {name}"),
            Self::Asset { label, name, .. } => format!("{label} ▸ {name}"),
        }
    }
}

const MATH: &[(&str, &str)] = &[
    ("ADD", "Add"), ("SUBTRACT", "Subtract"), ("MULTIPLY", "Multiply"), ("DIVIDE", "Divide"),
    ("MULTIPLY_ADD", "Multiply Add"), ("POWER", "Power"), ("LOGARITHM", "Logarithm"),
    ("SQRT", "Square Root"), ("INVERSE_SQRT", "Inverse Square Root"), ("ABSOLUTE", "Absolute"),
    ("EXPONENT", "Exponent"), ("MINIMUM", "Minimum"), ("MAXIMUM", "Maximum"), ("LESS_THAN", "Less Than"),
    ("GREATER_THAN", "Greater Than"), ("SIGN", "Sign"), ("COMPARE", "Compare"), ("SMOOTH_MIN", "Smooth Minimum"),
    ("SMOOTH_MAX", "Smooth Maximum"), ("ROUND", "Round"), ("FLOOR", "Floor"), ("CEIL", "Ceil"),
    ("TRUNC", "Truncate"), ("FRACT", "Fraction"), ("MODULO", "Truncated Modulo"),
    ("FLOORED_MODULO", "Floored Modulo"), ("WRAP", "Wrap"), ("SNAP", "Snap"), ("PINGPONG", "Ping-Pong"),
    ("SINE", "Sine"), ("COSINE", "Cosine"), ("TANGENT", "Tangent"), ("ARCSINE", "Arcsine"),
    ("ARCCOSINE", "Arccosine"), ("ARCTANGENT", "Arctangent"), ("ARCTAN2", "Arctan2"),
    ("SINH", "Hyperbolic Sine"), ("COSH", "Hyperbolic Cosine"), ("TANH", "Hyperbolic Tangent"),
    ("RADIANS", "To Radians"), ("DEGREES", "To Degrees"),
];

fn add_mix(ops: &mut Vec<IndexCandidate<'_>>, to_input: bool, socket_type: i64) {
    let (kind, result, a, b) = match socket_type {
        0 | 4 | 6 => ("FLOAT", "Result_Float", "A_Float", "B_Float"),
        1 => ("VECTOR", "Result_Vector", "A_Vector", "B_Vector"),
        2 => ("RGBA", "Result_Color", "A_Color", "B_Color"),
        14 => ("ROTATION", "Result_Rotation", "A_Rotation", "B_Rotation"),
        _ => return,
    };
    let mut add = |name: &'static str, kind: &'static str, port: &'static str| ops.push(("ShaderNodeMix", Candidate::Mix { name, kind, port, blend: None }));
    if to_input { add("Result", kind, result); } else {
        add("A", kind, a);
        add("B", kind, b);
        if matches!(socket_type, 1 | 2) { add("Factor (Non-Uniform)", "VECTOR", "Factor_Vector"); }
        if socket_type != 14 { add("Factor", kind, "Factor_Float"); }
    }
    if socket_type != 14 {
        for (blend, name) in [
            ("MIX", "Mix"), ("DARKEN", "Darken"), ("MULTIPLY", "Multiply"), ("BURN", "Color Burn"),
            ("LIGHTEN", "Lighten"), ("SCREEN", "Screen"), ("DODGE", "Color Dodge"), ("ADD", "Add"),
            ("OVERLAY", "Overlay"), ("SOFT_LIGHT", "Soft Light"), ("LINEAR_LIGHT", "Linear Light"),
            ("DIFFERENCE", "Difference"), ("EXCLUSION", "Exclusion"), ("SUBTRACT", "Subtract"),
            ("DIVIDE", "Divide"), ("HUE", "Hue"), ("SATURATION", "Saturation"), ("COLOR", "Color"), ("VALUE", "Value"),
        ] {
            ops.push(("ShaderNodeMix", Candidate::Mix {
                name, kind: "RGBA", port: if to_input { "Result_Color" } else { "A_Color" }, blend: Some(blend),
            }));
        }
    }
}

const VECTOR_OPS: &[(&str, &str)] = &[
    ("ADD","Add"), ("SUBTRACT","Subtract"), ("MULTIPLY","Multiply"), ("DIVIDE","Divide"),
    ("MULTIPLY_ADD","Multiply Add"), ("CROSS_PRODUCT","Cross Product"), ("PROJECT","Project"),
    ("REFLECT","Reflect"), ("REFRACT","Refract"), ("FACEFORWARD","Faceforward"),
    ("DOT_PRODUCT","Dot Product"), ("DISTANCE","Distance"), ("LENGTH","Length"), ("SCALE","Scale"),
    ("NORMALIZE","Normalize"), ("ABSOLUTE","Absolute"), ("POWER","Power"), ("SIGN","Sign"),
    ("MINIMUM","Minimum"), ("MAXIMUM","Maximum"), ("ROUND","Round"), ("FLOOR","Floor"),
    ("CEIL","Ceil"), ("FRACTION","Fraction"), ("MODULO","Modulo"), ("WRAP","Wrap"), ("SNAP","Snap"),
    ("SINE","Sine"), ("COSINE","Cosine"), ("TANGENT","Tangent"),
];

const INTEGER_OPS: &[(&str, &str)] = &[
    ("ADD","Add"), ("SUBTRACT","Subtract"), ("MULTIPLY","Multiply"), ("DIVIDE","Divide"),
    ("MULTIPLY_ADD","Multiply Add"), ("ABSOLUTE","Absolute"), ("NEGATE","Negate"), ("POWER","Power"),
    ("MINIMUM","Minimum"), ("MAXIMUM","Maximum"), ("SIGN","Sign"), ("DIVIDE_ROUND","Divide Round"),
    ("DIVIDE_FLOOR","Divide Floor"), ("DIVIDE_CEIL","Divide Ceiling"), ("FLOORED_MODULO","Floored Modulo"),
    ("MODULO","Modulo"), ("GCD","Greatest Common Divisor"), ("LCM","Least Common Multiple"),
];

fn add_compare(ops: &mut Vec<IndexCandidate<'_>>, tree: &str, to_input: bool, ty: i64) {
    let node = "FunctionNodeCompare";
    if to_input && !NativeEngine::editor_link_search_compatible(tree,4,ty) { return; }
    for (op,title) in [("LESS_THAN","Less Than"), ("LESS_EQUAL","Less Than or Equal"),
        ("GREATER_THAN","Greater Than"), ("GREATER_EQUAL","Greater Than or Equal"),
        ("EQUAL","Equal"), ("NOT_EQUAL","Not Equal"), ("BRIGHTER","Brighter"), ("DARKER","Darker")] {
        let eq = matches!(op,"EQUAL"|"NOT_EQUAL");
        let color = matches!(op,"BRIGHTER"|"DARKER");
        let ty = if to_input {
            if color { "RGBA" } else if eq { "INT" } else { "FLOAT" }
        } else {
            match ty {
                0 | 1 | 6 if color => "RGBA",
                0 => "FLOAT", 1 => "VECTOR", 6 => "INT",
                2 if color || eq => "RGBA", 2 => "VECTOR",
                7 if eq => "STRING",
                8 if eq && tree == "GeometryNodeTree" => "OBJECT",
                9 if eq => "IMAGE",
                11 if eq && tree == "GeometryNodeTree" => "COLLECTION",
                13 if eq && tree == "GeometryNodeTree" => "MATERIAL",
                19 if eq && tree == "GeometryNodeTree" => "FONT",
                23 if eq && tree == "GeometryNodeTree" => "SOUND",
                _ => continue,
            }
        };
        ops.push((node,Candidate::Compare {title,op,ty,port:if to_input {"Result"} else {"A"}}));
    }
    if !to_input && matches!(ty,0|1|2|6) {
        ops.push((node,Candidate::Compare {title:"Angle",op:"GREATER_THAN",ty:"VECTOR",port:"Angle"}));
    }
}

type IndexCandidate<'a> = (&'static str, Candidate<'a>);

struct Search<'a> {
    owner: Handle,
    to_input: bool,
    ops: Vec<(Candidate<'a>,i32)>,
}

impl Search<'_> {
    fn rank(&mut self) {
        self.ops.sort_by_key(|&(_,weight)| std::cmp::Reverse(weight));
    }
}

fn typed_asset_ports<'a>(group: ba_blend::Value<'a>, kind: i64, to_input: bool) -> Option<Vec<(i64,&'a str,&'a str)>> {
    let metadata = group.follow("id.asset_data")?.follow("properties")?;
    let member = |parent: ba_blend::Value<'a>, key: &str| parent.list("data.group").find(|p| p.string("name") == key);
    let Some(ty) = member(metadata,"type") else { return Some(Vec::new()); };
    if ty.int("type") != 1 || ty.int("data.val") != kind { return Some(Vec::new()); }
    let list = if to_input { "output_sockets" } else { "inputs" };
    let Some(sockets) = member(metadata,"properties").and_then(|p| member(p,list)) else { return Some(Vec::new()); };
    if sockets.int("type") != 6 { return Some(Vec::new()); }
    Some(sockets.list("data.group").filter_map(|socket| {
        if socket.int("type") != 6 { return None; }
        let ty = member(socket,"type").filter(|p| p.int("type") == 1)?.int("data.val");
        let id = socket.string("name");
        let name = member(socket,"name").and_then(|s| s.data("data.pointer"))
            .and_then(|raw| std::str::from_utf8(&raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())]).ok())
            .unwrap_or(id);
        Some((ty,name,id))
    }).collect())
}

fn candidates(e: &NativeEngine, graph: Handle, socket: Handle) -> Rna<Option<Search<'_>>> {
    let kind = e.value(graph)?.string("idname");
    let socket_value = e.value(socket)?;
    let to_input = socket_value.int("in_out") & 1 != 0;
    let list = if to_input { "inputs" } else { "outputs" };
    let Some(owner) = e.nodes(graph)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.list(list).any(|s| s.old() == socket.old())))
        else { return Ok(None); };
    let ty = socket_value.int("type");
    let grid = socket_value.int("display_shape") == 7;
    let mut declarations = NativeEngine::editor_link_search_declarations(kind, to_input, ty).into_iter()
        .filter(|&(idname, _, _, identifier)| kind != "GeometryNodeTree" || match idname {
            "GeometryNodeCaptureAttribute" | "GeometryNodeBake" | "GeometryNodeFieldToGrid" | "GeometryNodeViewer"
            | "GeometryNodeGridToPoints" | "GeometryNodeGridInfo" | "GeometryNodeGridDeactivateVoxels"
            | "GeometryNodeForeachGeometryElementInput" => false,
            "GeometryNodeGetNamedGrid" | "GeometryNodeGridTopologyBoolean" => grid || !matches!(identifier, "Grid" | "Grid 1" | "Grid 2"),
            "GeometryNodeBoneInfo" => identifier != "Exists" || ty == 4,
            _ => true,
        })
        .filter(|&(idname, ..)| !matches!(idname, "ShaderNodeMath" | "ShaderNodeMix" | "NodeCombineBundle" | "NodeSeparateBundle" | "NodeEvaluateClosure"
            | "FunctionNodeBooleanMath" | "ShaderNodeVectorMath" | "FunctionNodeIntegerMath" | "FunctionNodeCompare"
            | "NodeClosureInput" | "NodeClosureOutput" | "GeometryNodeClosureToList" | "GeometryNodeListGetItem" | "GeometryNodeListLength"
            | "GeometryNodeCombineList" | "GeometryNodeFieldToList" | "GeometryNodeFilterList" | "GeometryNodeSortList"
            | "GeometryNodeSwitch" | "GeometryNodeIndexSwitch" | "GeometryNodeMenuSwitch"
            | "GeometryNodeRepeatInput" | "GeometryNodeRepeatOutput" | "GeometryNodeSimulationInput" | "GeometryNodeSimulationOutput"
            | "FunctionNodeMatchString"))
        .map(|(idname, label, name, identifier)| (idname, Candidate::Declaration { idname, label, name, identifier }))
        .collect::<Vec<_>>();
    let registered = |id| NativeEngine::editor_node_registered(kind, id);
    if registered("ShaderNodeMath") && NativeEngine::editor_link_search_compatible(kind, ty, 0) {
        for &(op, label) in MATH {
            if matches!(kind, "GeometryNodeTree" | "CompositorNodeTree") &&
                matches!(op, "COMPARE" | "GREATER_THAN" | "LESS_THAN") { continue; }
            declarations.push(("ShaderNodeMath", Candidate::Math(op, label)));
        }
    }
    if registered("ShaderNodeMix") { add_mix(&mut declarations, to_input, ty); }
    for (node,label,code,items) in [
        ("ShaderNodeVectorMath","Vector Math",1,VECTOR_OPS),
        ("FunctionNodeIntegerMath","Integer Math",6,INTEGER_OPS),
    ] {
        if !registered(node) || !NativeEngine::editor_link_search_compatible(kind,ty,code) { continue; }
        let vector = code == 1;
        let weight = if ty == code || vector && ty == 2 { 0 } else { -1 };
        for &(op,title) in items {
            let port = if !vector || to_input && matches!(op,"DOT_PRODUCT"|"DISTANCE"|"LENGTH") { "Value" } else { "Vector" };
            declarations.push((node,Candidate::Operation {node,label,op,title,port,weight}));
        }
    }
    if registered("FunctionNodeCompare") { add_compare(&mut declarations,kind,to_input,ty); }
    if registered("FunctionNodeBooleanMath") && (if to_input {
        NativeEngine::editor_link_search_compatible(kind,4,ty)
    } else { NativeEngine::editor_link_search_compatible(kind,ty,4) }) {
        for (value,title) in [("AND","And"),("OR","Or"),("NOT","Not"),("NAND","Not And"),("NOR","Nor"),
            ("XNOR","Equal"),("XOR","Not Equal"),("IMPLY","Imply"),("NIMPLY","Subtract")] {
            declarations.push(("FunctionNodeBooleanMath",Candidate::Configured {node:"FunctionNodeBooleanMath",
                label:"Boolean Math",title,port:"Boolean",property:"operation",value}));
        }
    }
    if to_input && ty == 18 && registered("NodeClosureOutput") {
        declarations.push(("NodeClosureOutput",Candidate::Closure));
    }
    let item_types = ["FLOAT", "VECTOR", "RGBA", "SHADER", "BOOLEAN", "", "INT", "STRING", "OBJECT", "IMAGE", "GEOMETRY",
        "COLLECTION", "TEXTURE", "MATERIAL", "ROTATION", "MENU", "MATRIX", "BUNDLE", "CLOSURE", "FONT", "SCENE", "TEXT", "MASK", "SOUND", "INT_VECTOR"];
    for (node, label, is_output, link_type, link_name, list) in [
        ("NodeCombineBundle", "Combine Bundle", true, 17, "Bundle", "bundle_items"),
        ("NodeSeparateBundle", "Separate Bundle", false, 17, "Bundle", "bundle_items"),
        ("NodeEvaluateClosure", "Evaluate Closure", false, 18, "Closure", if to_input { "output_items" } else { "input_items" }),
    ] {
        if !registered(node) { continue; }
        if to_input == is_output && ty == link_type {
            declarations.push((node, Candidate::Declaration { idname: node, label, name: link_name, identifier: link_name }));
        }
        if (to_input != is_output || node == "NodeEvaluateClosure") &&
            let Some(&ty) = item_types.get(ty as usize).filter(|&&ty| !ty.is_empty())
        {
            declarations.push((node, Candidate::Item { node, label, title:"Item", list, ty }));
        }
    }
    let item_type = item_types.get(ty as usize).copied().filter(|ty| !ty.is_empty());
    if let Some(value) = item_type {
        if kind == "GeometryNodeTree" {
            let mut add_item = |node, label, title, list, ty| {
                if registered(node) { declarations.push((node, Candidate::Item {node,label,title,list,ty})); }
            };
            if matches!(ty, 0 | 1 | 2 | 4 | 6 | 14 | 16 | 24) {
                add_item("GeometryNodeCaptureAttribute", "Capture Attribute", "Value", "capture_items", value);
            }
            if matches!(ty, 0 | 1 | 2 | 4 | 6 | 7 | 10 | 14 | 16 | 17) {
                add_item("GeometryNodeBake", "Bake", "Value", "bake_items", value);
            }
            let grid_type = match ty { 0 => Some("FLOAT"), 1|2 => Some("VECTOR"), 4 => Some("BOOLEAN"), 6 => Some("INT"), _ => None };
            if let Some(ty) = grid_type {
                add_item("GeometryNodeFieldToGrid", "Field to Grid", if to_input { "Grid" } else { "Field" }, "grid_items", ty);
            }
            if !to_input {
                add_item("GeometryNodeViewer", "Viewer", "Value", "viewer_items", value);
            }
            if ty == 10 && registered("GeometryNodeCaptureAttribute") {
                let idname = "GeometryNodeCaptureAttribute";
                let name = "Geometry";
                declarations.insert(declarations.iter().position(|&(id,_)|id==idname).unwrap_or(declarations.len()),
                    (idname, Candidate::Declaration { idname, label:"Capture Attribute", name, identifier:name }));
            }
            let mut add = |node, label, port, property, value| {
                if registered(node) { declarations.push((node, Candidate::Configured { node, label, title:port, port, property, value })); }
            };
            if let Some(value) = grid_type {
                if !to_input {
                    add("GeometryNodeFieldToGrid", "Field to Grid", "Topology", "data_type", value);
                    if grid {
                        add("GeometryNodeGridToPoints", "Grid to Points", "Grid", "data_type", value);
                        add("GeometryNodeGridInfo", "Grid Info", "Grid", "data_type", value);
                    }
                } else {
                    add("GeometryNodeGridToPoints", "Grid to Points", "Value", "data_type", value);
                    add("GeometryNodeGridInfo", "Grid Info", "Background Value", "data_type", value);
                }
                if grid {
                    add("GeometryNodeGridDeactivateVoxels", "Deactivate Voxels", "Grid", "data_type", value);
                }
            }
            if to_input && ty == 10 {
                add("GeometryNodeGridToPoints", "Grid to Points", "Points", "data_type", "FLOAT");
            }
            if to_input && ty == 16 {
                add("GeometryNodeGridInfo", "Grid Info", "Transform", "data_type", "FLOAT");
            }
            if !to_input && NativeEngine::editor_link_search_compatible(kind, ty, 4) {
                add("GeometryNodeGridDeactivateVoxels", "Deactivate Voxels", "Selection", "data_type", "FLOAT");
            }
        }
        let index = "GeometryNodeIndexSwitch";
        let switch = "GeometryNodeSwitch";
        let menu = "GeometryNodeMenuSwitch";
        let mut add = |node, label, title, port, property, value| {
            if registered(node) { declarations.push((node, Candidate::Configured { node, label, title, port, property, value })); }
        };
        if to_input {
            add(index, "Index Switch", "Output", "Output", "data_type", value);
            add(switch, "Switch", "Output", "Output", "input_type", value);
            if ty != 15 { add(menu, "Menu Switch", "Output", "Output", "data_type", value); }
        } else {
            if NativeEngine::editor_link_search_compatible(kind, ty, 6) {
                add(index, "Index Switch", "Index", "Index", "data_type", "FLOAT");
            }
            add(index, "Index Switch", "Value", "Item_0", "data_type", value);
            if ty == 4 { add(switch, "Switch", "Switch", "Switch", "input_type", "FLOAT"); }
            add(switch, "Switch", "False", "False", "input_type", value);
            add(switch, "Switch", "True", "True", "input_type", value);
            if ty == 15 { add(menu, "Menu Switch", "Menu", "Menu", "data_type", "GEOMETRY"); }
        }
        if kind == "GeometryNodeTree" && !matches!(ty, 3 | 5 | 12 | 20 | 21 | 22) {
            for (node, entry, label, items) in [
                ("GeometryNodeRepeatOutput", "GeometryNodeRepeatInput", "Repeat", "repeat_items"),
                ("GeometryNodeSimulationOutput", "GeometryNodeSimulationInput", "Simulation", "state_items"),
            ] {
                if !registered(node) || label == "Simulation" && !matches!(ty, 0 | 1 | 2 | 4 | 6 | 7 | 10 | 14 | 16 | 17) { continue; }
                if !to_input && label == "Repeat" {
                    declarations.push((node, Candidate::Zone { node, entry, label, items, ty: value, iterations: true }));
                }
                declarations.push((node, Candidate::Zone { node, entry, label, items, ty: value, iterations: false }));
            }
        }
    }
    if registered("FunctionNodeMatchString") && to_input {
        declarations.push(("FunctionNodeMatchString", Candidate::Declaration { idname: "FunctionNodeMatchString",
            label: "Match String", name: "Result", identifier: "Result" }));
    }
    for (node,label,property) in [
        ("GeometryNodeListGetItem","Get List Item","socket_type"),
        ("GeometryNodeListLength","List Length","data_type"),
    ] {
        if !registered(node) { continue; }
        let is_length = node == "GeometryNodeListLength";
        if (!is_length || !to_input) && let Some(value) = item_type {
            let port = if to_input { "Value" } else { "List" };
            declarations.push((node,Candidate::Configured {node,label,title:port,port,property,value}));
        }
        let numeric = if to_input { NativeEngine::editor_link_search_compatible(kind,6,ty) }
            else { NativeEngine::editor_link_search_compatible(kind,ty,6) };
        if to_input == is_length && numeric {
            let port = if is_length { "Length" } else { "Index" };
            let choice = Candidate::Configured {node,label,title:port,port,property,value:"INT"};
            if !is_length { declarations.insert(declarations.iter().position(|&(id,_)| id == node).unwrap_or(declarations.len()),(node,choice)); }
            else { declarations.push((node,choice)); }
        }
    }
    let node = "GeometryNodeClosureToList";
    if registered(node) {
        let label = "Closure to List";
        if to_input {
            if let Some(ty) = item_type {
                declarations.push((node,Candidate::Item {node,label,title:"List",list:"list_items",ty}));
            }
        } else {
            for (port,target) in [("Count",6),("Closure",18)] {
                if NativeEngine::editor_link_search_compatible(kind,ty,target) {
                    declarations.push((node,Candidate::Declaration {idname:node,label,name:port,identifier:port}));
                }
            }
        }
    }
    if registered("GeometryNodeFieldToList") {
        let node = "GeometryNodeFieldToList";
        let label = "Field to List";
        if !to_input && NativeEngine::editor_link_search_compatible(kind,ty,6) {
            declarations.push((node,Candidate::Declaration {idname:node,label,name:"Count",identifier:"Count"}));
        }
        if matches!(ty,0|1|2|4|6|7|14|15|16) && let Some(ty) = item_type {
            declarations.push((node,Candidate::Item {node,label,title:if to_input {"List"} else {"Field"},list:"list_items",ty}));
        }
    }
    if let Some(value) = item_type {
        for (node,label) in [("GeometryNodeCombineList","Combine List"),("GeometryNodeFilterList","Filter List"),
            ("GeometryNodeSortList","Sort List")] {
            if !registered(node) { continue; }
            let property = if node == "GeometryNodeCombineList" {"data_type"} else {"socket_type"};
            let mut add = |title,port,value| {
                declarations.push((node,Candidate::Configured {node,label,title,port,property,value}));
            };
            match node {
                "GeometryNodeCombineList" => {
                    if to_input { add("List","List",value); } else { add("Item","Item_0",value); }
                }
                "GeometryNodeFilterList" => {
                    if to_input {
                        add("Selection","Selection",value);
                        add("Inverted","Inverted",value);
                    } else {
                        if NativeEngine::editor_link_search_compatible(kind,ty,4) { add("Selection","Selection","BOOLEAN"); }
                        add("List","List",value);
                    }
                }
                _ => {
                    if !to_input && NativeEngine::editor_link_search_compatible(kind,ty,0) { add("Sort Weight","Sort Weight","FLOAT"); }
                    add("List","List",value);
                }
            }
        }
    }
    declarations.sort_by_cached_key(|&(idname, _)| NativeEngine::editor_link_search_rank(kind, idname));
    let mut ops = Vec::with_capacity(declarations.len());
    for group in declarations.chunk_by(|a,b| a.0 == b.0) {
        let main = group.iter().rposition(|&(id,choice)| matches!(choice,Candidate::Declaration { identifier,.. }
            if NativeEngine::editor_declared_main_socket(id,identifier))).unwrap_or(0);
        for (index,&(_,entry)) in group.iter().enumerate() {
            let weight = match entry {
                Candidate::Operation {weight,..} => weight,
                Candidate::Math(..) if !matches!(ty,0|4|6) => -1,
                Candidate::Item {node:"GeometryNodeBake",..} => -1,
                Candidate::Declaration {..} if index != main => -1-index as i32,
                _ => 0,
            };
            ops.push((entry,weight));
        }
    }
    ops.push((Candidate::Reroute,0));
    if to_input && e.value(graph)?.int("id.flag") & (1 << 10) == 0 {
        ops.push((Candidate::GroupInput,0));
        let mut weight = -1;
        for item in e.geometry_interface_items(graph)? {
            let v = e.value(item)?;
            if v.ty() != "bNodeTreeInterfaceSocket" || v.int("flag") & 1 == 0 { continue; }
            let Some(code) = NativeEngine::editor_socket_type_code(v.string("socket_type")) else { continue; };
            if NativeEngine::editor_link_search_compatible(kind, code, ty) {
                ops.push((Candidate::ExistingInput { name: v.string("name"), identifier: v.string("identifier") },weight));
                weight -= 1;
            }
        }
    }
    for group in e.items(Kind::ShaderNodeTree) {
        if group == graph { continue; }
        let v = e.value(group)?;
        if v.ptr("id.asset_data") == 0 || v.string("idname") != kind { continue; }
        let mut seen = std::collections::HashSet::new();
        let mut weight = -1;
        let ports = if let Some(ports) = typed_asset_ports(v,e.value(graph)?.int("type"),to_input) { ports } else {
            // An asset marked in this session may not yet have serialized index metadata.
            e.geometry_interface_items(group)?.into_iter().filter_map(|item| {
                let s = e.value(item).ok()?;
                if s.ty() != "bNodeTreeInterfaceSocket" || s.int("flag") & (if to_input { 2 } else { 1 }) == 0 {
                    return None;
                }
                let code = NativeEngine::editor_socket_type_code(s.string("socket_type"))?;
                Some((code,s.string("name"),s.string("identifier")))
            }).collect()
        };
        for (code,name,identifier) in ports {
            let (from,to) = if to_input { (code,ty) } else { (ty,code) };
            if NativeEngine::editor_link_search_compatible(kind,from,to) && seen.insert(name) {
                ops.push((Candidate::Asset {group,label:v.id_name(),name,identifier},weight));
                weight -= 1;
            }
        }
    }
    Ok(Some(Search { owner, to_input, ops }))
}

pub(in crate::native_script_ops) fn studio_link_search(e: &NativeEngine, tree: Handle, socket: Handle) -> Rna<Vec<String>> {
    Ok(candidates(e, tree, socket)?.map_or_else(Vec::new, |mut search| {
        search.rank();
        search.ops.iter().map(|(choice,_)| choice.label()).collect()
    }))
}

pub(super) fn run<const STUDIO: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let Some(socket) = socket(e, t) else { return Ok(CANCELLED); };
    let search = operator_bool(kw, "find_link_operations", false)?;
    let index = super::super::data_blocks::operator_int(kw, "link_operation_index", -1)?;
    let Some(mut candidates) = candidates(e,graph,socket)? else { return Ok(CANCELLED); };
    if STUDIO { candidates.rank(); }
    let Search {owner,to_input,ops} = candidates;
    let new_list = if to_input { "outputs" } else { "inputs" };
    let socket_value = e.value(socket)?;
    if search {
        let names = ops.iter().map(|(choice,_)| choice.label()).collect::<Vec<_>>();
        e.idprop_set(graph, "link_operation_names", json!(names))?;
        return Ok(FINISHED);
    }
    let Some((candidate,_)) = usize::try_from(index).ok().and_then(|i| ops.get(i)) else {
        reports.push("Link operation index out of range".into());
        return Ok(CANCELLED);
    };
    let (node_type, mut port, asset) = match candidate {
        Candidate::Declaration { idname, identifier, .. } => (*idname, (*identifier).to_owned(), None),
        Candidate::Math(..) => ("ShaderNodeMath", "Value".to_owned(), None),
        Candidate::Operation {node,port,..} => (*node,(*port).to_owned(),None),
        Candidate::Compare {port,..} => ("FunctionNodeCompare",(*port).to_owned(),None),
        Candidate::Mix { port, .. } => ("ShaderNodeMix", (*port).to_owned(), None),
        Candidate::Item { node, .. } => (*node, String::new(), None),
        Candidate::Configured { node, port, .. } => (*node,(*port).to_owned(),None),
        Candidate::Closure => ("NodeClosureOutput","Closure".to_owned(),None),
        Candidate::Zone { node, .. } => (*node, String::new(), None),
        Candidate::Reroute => ("NodeReroute", String::new(), None),
        Candidate::GroupInput => ("NodeGroupInput", String::new(), None),
        Candidate::ExistingInput { identifier, .. } => ("NodeGroupInput", (*identifier).to_owned(), None),
        Candidate::Asset { group, label, identifier, .. } => ("", (*identifier).to_owned(), Some((*group, (*label).to_owned()))),
    };
    let reroute_type = socket_value.string("idname").to_owned();
    let name = socket_value.string("name").to_owned();
    let new_default = if matches!(candidate, Candidate::GroupInput) { e.get_json(socket, "default_value").ok() } else { None };
    let configuration: Candidate<'static> = match candidate {
        Candidate::Declaration { idname, label, name, identifier } => Candidate::Declaration { idname, label, name, identifier },
        Candidate::Math(op, label) => Candidate::Math(op, label),
        Candidate::Operation {node,label,op,title,port,weight} => Candidate::Operation {node,label,op,title,port,weight:*weight},
        Candidate::Compare {title,op,ty,port} => Candidate::Compare {title,op,ty,port},
        Candidate::Mix { name, kind, port, blend } => Candidate::Mix { name, kind, port, blend: *blend },
        Candidate::Item {node,label,title,list,ty} => Candidate::Item {node,label,title,list,ty},
        Candidate::Configured {node,label,title,port,property,value} =>
            Candidate::Configured {node,label,title,port,property,value},
        Candidate::Closure => Candidate::Closure,
        Candidate::Zone { node, entry, label, items, ty, iterations } =>
            Candidate::Zone { node, entry, label, items, ty, iterations: *iterations },
        _ => Candidate::Reroute,
    };
    let at = cursor(e, t);
    e.transaction(|e| {
        if node_type == "NodeGroupInput" && port.is_empty() {
            port = e.tree_interface_new_socket(graph, &name, "INPUT", &reroute_type, "")?.0;
        }
        let mut node = if let Some((group, label)) = &asset {
            let node = add::place_group(e, graph, *group, at, false)?;
            e.editor_node_unique_name(graph, node, label)?;
            node
        } else { make_node(e, graph, node_type, at)? };
        let made_available = match &configuration {
            Candidate::Declaration { identifier, .. } => e.editor_make_search_socket_available(node, to_input, identifier)?,
            _ => false,
        };
        match &configuration {
            Candidate::Math(operation, _) => e.set_json(node, "operation", json!(operation))?,
            Candidate::Operation {node:node_type,op,..} => {
                e.set_json(node,"operation",json!(op))?;
                let vector = *node_type == "ShaderNodeVectorMath";
                let defaults = match (*node_type,*op) {
                    ("ShaderNodeVectorMath","MULTIPLY"|"DIVIDE"|"POWER"|"MODULO"|"MULTIPLY_ADD") => Some(json!([1.0,1.0,1.0])),
                    ("FunctionNodeIntegerMath","MULTIPLY"|"DIVIDE"|"MULTIPLY_ADD"|"DIVIDE_CEIL"|"DIVIDE_FLOOR"|"DIVIDE_ROUND"|"FLOORED_MODULO"|"MODULO") => Some(json!(1)),
                    _ => None,
                };
                if let Some(default) = defaults {
                    let name = if vector {"Vector_001"} else {"Value_001"};
                    let socket = e.collection_items(node,"inputs")?.into_iter()
                        .find(|&h| e.value(h).is_ok_and(|s| s.string("identifier") == name))
                        .ok_or_else(|| ShimError::missing("math operand socket"))?;
                    e.set_json(socket,"default_value",default)?;
                }
            }
            Candidate::Compare {op,ty,port,..} => {
                e.set_json(node,"data_type",json!(ty))?;
                e.set_json(node,"operation",json!(op))?;
                if *port == "Angle" { e.set_json(node,"mode",json!("DIRECTION"))?; }
            }
            Candidate::Mix { kind, name, blend, .. } => {
                e.set_json(node, "data_type", json!(kind))?;
                if *name == "Factor (Non-Uniform)" { e.set_json(node, "factor_mode", json!("NON_UNIFORM"))?; }
                if let Some(blend) = blend { e.set_json(node, "blend_type", json!(blend))?; }
            }
            Candidate::Configured {property,value,..} => e.set_json(node,property,json!(value))?,
            Candidate::Closure => {
                let entry = make_node(e,graph,"NodeClosureInput",[at[0]-300.,at[1]])?;
                e.geometry_pair_zone(entry,node)?;
            }
            Candidate::Zone { entry, items, ty, iterations, .. } => {
                let output = node;
                e.set_json(output, "location", json!([at[0] + 300.0, at[1]]))?;
                let input = make_node(e, graph, entry, at)?;
                e.geometry_pair_zone(input, output)?;
                e.geometry_item_edit(output, items, "clear", 0, 0, "")?;
                if *iterations {
                    node = input;
                    port = "Iterations".into();
                } else {
                    let item = e.geometry_node_new_item(output, items, ty, &name)?;
                    let id = item["identifier"].as_i64().ok_or_else(|| ShimError::missing("zone item identifier"))?;
                    port = format!("Item_{id}");
                    let find = |e: &NativeEngine, node, side| -> Rna<Handle> {
                        e.collection_items(node, side)?.into_iter()
                            .find(|&s| e.value(s).is_ok_and(|s| s.string("identifier") == port))
                            .ok_or_else(|| ShimError::missing("zone relay socket"))
                    };
                    let send = find(e, input, "outputs")?;
                    let recv = find(e, output, "inputs")?;
                    links::add_link(e, graph, input, send, output, recv, true)?;
                    node = if to_input { output } else { input };
                }
            }
            Candidate::Item { list, ty, .. } => {
                let row = e.geometry_node_new_item(node, list, ty, &name)?;
                let id = row["identifier"].as_i64().ok_or_else(|| ShimError::missing("new search item identifier"))?;
                let prefix = match node_type {
                    "GeometryNodeClosureToList" => "List",
                    "GeometryNodeFieldToList" => if to_input {"List"} else {"Field"},
                    "GeometryNodeFieldToGrid" => if to_input {"Grid"} else {"Field"},
                    "GeometryNodeCaptureAttribute" => if to_input {"Attribute"} else {"Value"},
                    _ => "Item",
                };
                port = if id == 0 && node_type == "GeometryNodeCaptureAttribute" { prefix.to_owned() }
                    else { format!("{prefix}_{id}") };
            }
            _ => (),
        }
        if node_type == "NodeReroute" {
            e.set_json(node, "socket_idname", json!(reroute_type))?;
        } else if node_type == "NodeGroupInput" {
            e.sync_group_node_sockets(node, Some(graph))?;
            if let Some(value) = &new_default {
                let interface = e.geometry_interface_items(graph)?.into_iter()
                    .find(|&h| e.value(h).is_ok_and(|v| v.string("identifier") == port))
                    .ok_or_else(|| ShimError::missing("new group input socket"))?;
                e.set_json(interface, "default_value", value.clone())?;
                e.sync_group_node_sockets(node, Some(graph))?;
            }
            for s in e.collection_items(node, "outputs")? {
                let keep = e.value(s)?.string("identifier") == port;
                e.set_bool(s, "hide", !keep)?;
            }
        }
        let new_socket = e.collection_items(node, new_list)?.into_iter().find(|&h| {
            port.is_empty() || e.value(h).is_ok_and(|v| v.string("identifier") == port)
        }).ok_or_else(|| ShimError::missing("link search socket"))?;
        if made_available && e.value(new_socket)?.int("flag") & 8 != 0 {
            e.editor_set_node_flags(&[(new_socket, 0)], 8)?;
        }
        if to_input {
            links::add_link(e, graph, node, new_socket, owner, socket, true)?;
            e.editor_transfer_search_default(socket, node, new_socket)?;
        } else { links::add_link(e, graph, owner, socket, node, new_socket, true)?; }
        let sync_target = match (node_type, port.as_str()) {
            ("NodeSeparateBundle", "Bundle") | ("NodeEvaluateClosure", "Closure") => Some(node),
            ("NodeCombineBundle", "Bundle") if e.value(owner)?.string("idname") == "NodeSeparateBundle" => Some(owner),
            _ => None,
        };
        if let Some(target) = sync_target {
            let name = e.value(target)?.string("name").to_owned();
            sync::run(e, &Map::from_iter([("node_name".to_owned(), json!(name))]), t, reports)?;
        }
        if node_type == "GeometryNodeViewer" {
            super::viewer::activate(e, t, graph, node, false)?;
        }
        deselect(e, graph)?;
        e.set_bool(node, "select", true)?;
        Ok(FINISHED)
    })
}
