//! `io_scene_gltf2/blender/imp/vnode.py`: the tree of Blender objects and bones
//! that the glTF nodes become.
use super::{Doc, Options, Heuristic};
use glam::{Mat3, Mat4, Quat, Vec3};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

pub(super) const ROOT: usize = usize::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Object,
    Bone,
    DummyRoot,
    Inst,
}

pub(super) struct VNode {
    pub kind: Kind,
    pub name: Option<String>,
    pub default_name: String,
    pub children: Vec<usize>,
    pub parent: Option<usize>,
    pub is_arma: bool,
    pub arma_name: String,
    pub base: (Vec3, Quat, Vec3),
    pub rot_after: Quat,
    pub rot_before: Quat,
    pub mesh_node: Option<usize>,
    pub camera_node: Option<usize>,
    pub light_node: Option<usize>,
    /// The mesh of a GPU instance.
    pub inst_mesh: Option<usize>,
    /// The glTF node this vnode stands for, when it stands for one.
    pub node: Option<usize>,
    pub scenes: Vec<usize>,
    pub bone_arma: usize,
    pub bind_trans: Vec3,
    pub bind_rot: Quat,
    pub edit_trans: Vec3,
    pub edit_rot: Quat,
    pub bone_length: f32,
    pub bind_arma: Mat4,
    pub edit_arma: Mat4,
}

impl VNode {
    fn new() -> Self {
        Self {
            kind: Kind::Object,
            name: None,
            default_name: "Node".into(),
            children: Vec::new(),
            parent: None,
            is_arma: false,
            arma_name: String::new(),
            base: (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
            rot_after: Quat::IDENTITY,
            rot_before: Quat::IDENTITY,
            mesh_node: None,
            camera_node: None,
            light_node: None,
            inst_mesh: None,
            node: None,
            scenes: Vec::new(),
            bone_arma: ROOT,
            bind_trans: Vec3::ZERO,
            bind_rot: Quat::IDENTITY,
            edit_trans: Vec3::ZERO,
            edit_rot: Quat::IDENTITY,
            bone_length: 1.,
            bind_arma: Mat4::IDENTITY,
            edit_arma: Mat4::IDENTITY,
        }
    }

    pub fn trs(&self) -> (Vec3, Quat, Vec3) {
        let (t, r, s) = self.base;
        (
            self.rot_after * t,
            self.rot_after * r * self.rot_before,
            swap_scale(self.rot_before) * s,
        )
    }

    pub fn final_loc(&self, loc: Vec3) -> Vec3 {
        self.rot_after * loc
    }

    pub fn final_rot(&self, rot: Quat) -> Quat {
        self.rot_after * rot * self.rot_before
    }

    pub fn final_scale(&self, scale: Vec3) -> Vec3 {
        swap_scale(self.rot_before) * scale
    }
}

/// The rows of `nearby_signed_perm_matrix`.
fn signed_perm_rows(rot: Quat) -> [[f32; 3]; 3] {
    let columns = Mat3::from_quat(rot);
    let mut m = [0, 1, 2].map(|row| [columns.x_axis[row], columns.y_axis[row], columns.z_axis[row]]);
    let sign = |v: f32| if v > 0. { 1. } else { -1. };
    let [a, b, c] = m[0].map(f32::abs);
    let i = if a >= b && a >= c { 0 } else if b >= c { 1 } else { 2 };
    m[0] = [0.; 3];
    m[0][i] = sign(Mat3::from_quat(rot).col(i)[0]);
    let y = m[1];
    let j = if y[(i + 1) % 3].abs() >= y[(i + 2) % 3].abs() { (i + 1) % 3 } else { (i + 2) % 3 };
    let value = sign(y[j]);
    m[1] = [0.; 3];
    m[1][j] = value;
    let k = 3 - i - j;
    let value = sign(m[2][k]);
    m[2] = [0.; 3];
    m[2][k] = value;
    m
}

pub(super) fn signed_perm_quat(rot: Quat) -> Quat {
    let m = signed_perm_rows(rot);
    Quat::from_mat3(&Mat3::from_cols(Vec3::from_array(m[0]), Vec3::from_array(m[1]), Vec3::from_array(m[2])).transpose())
}

/// `scale_rot_swap_matrix`: `Scale[s] Rot[rot] = Rot[rot] Scale[m s]`.
fn swap_scale(rot: Quat) -> Mat3 {
    let m = signed_perm_rows(rot);
    // The rows of the transposed matrix are its columns here.
    Mat3::from_cols_array_2d(&m.map(|row| row.map(f32::abs)))
}

/// `Matrix.decompose`: a negative determinant negates rotation and every scale.
pub(in super::super) fn decompose(m: Mat4) -> (Vec3, Quat, Vec3) {
    let mut axes = [m.x_axis.truncate(), m.y_axis.truncate(), m.z_axis.truncate()];
    let mut scale = Vec3::from_array(axes.map(|a| a.length()));
    for (axis, len) in axes.iter_mut().zip(scale.to_array()) {
        *axis = if len > 0. { *axis / len } else { Vec3::ZERO };
    }
    if Mat3::from_cols(axes[0], axes[1], axes[2]).determinant() < 0. {
        axes = axes.map(|a| -a);
        scale = -scale;
    }
    let mut rot = Quat::from_mat3(&Mat3::from_cols(axes[0], axes[1], axes[2])).normalize();
    if !rot.is_finite() {
        rot = Quat::IDENTITY;
    }
    if rot.w < 0. {
        rot = -rot;
    }
    (m.w_axis.truncate(), rot, scale)
}

pub(super) struct Tree {
    pub nodes: Vec<VNode>,
    pub root: usize,
    /// The vnode of each glTF node.
    pub of_node: Vec<usize>,
}

impl Tree {
    pub fn get(&self, id: usize) -> &VNode {
        &self.nodes[id]
    }

    fn push(&mut self, node: VNode) -> usize {
        self.nodes.push(node);
        self.nodes.len() - 1
    }
}

fn indices(value: &Value) -> impl Iterator<Item = usize> + '_ {
    value.as_array().into_iter().flatten().filter_map(|v| v.as_u64().map(|v| v as usize))
}

pub(super) fn compute(doc: &Doc, options: &Options) -> Result<Tree, String> {
    let mut tree = init(doc)?;
    mark_bones_and_armas(&mut tree, doc)?;
    move_skinned_meshes(&mut tree, doc)?;
    fixup_multitype_nodes(&mut tree);
    correct_cameras_and_lights(&mut tree);
    pick_bind_pose(&mut tree, doc, options)?;
    prettify(&mut tree, options);
    calc_bone_matrices(&mut tree);
    Ok(tree)
}

fn node_trs(doc: &Doc, node: &Value) -> (Vec3, Quat, Vec3) {
    if let Some(m) = node["matrix"].as_array() {
        let m: Vec<f32> = m.iter().map(|v| v.as_f64().unwrap_or(0.) as f32).collect();
        if m.len() == 16 {
            return decompose(doc.matrix(&m));
        }
    }
    (
        doc.loc(floats(&node["translation"], [0.; 3])),
        doc.quat(floats(&node["rotation"], [0., 0., 0., 1.])),
        doc.scale(floats(&node["scale"], [1.; 3])),
    )
}

pub(super) fn floats<const N: usize>(value: &Value, default: [f32; N]) -> [f32; N] {
    let mut out = default;
    if let Some(list) = value.as_array() {
        for (slot, item) in out.iter_mut().zip(list) {
            if let Some(v) = item.as_f64() {
                *slot = v as f32;
            }
        }
    }
    out
}

fn init(doc: &Doc) -> Result<Tree, String> {
    let nodes = doc.list("nodes");
    let mut tree = Tree { nodes: Vec::new(), root: 0, of_node: Vec::with_capacity(nodes.len()) };
    let mut glb_children = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        let mut vnode = VNode::new();
        vnode.node = Some(i);
        vnode.name = node["name"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        vnode.default_name = format!("Node_{i}");
        vnode.base = node_trs(doc, node);
        let mut instances = Vec::new();
        if let Some(mesh) = node["mesh"].as_u64() {
            match node["extensions"].get("EXT_mesh_gpu_instancing") {
                Some(ext) => instances = gpu_instances(doc, ext, mesh as usize, i)?,
                None => vnode.mesh_node = Some(i),
            }
        }
        if node["camera"].is_u64() {
            vnode.camera_node = Some(i);
        }
        if node["extensions"].get("KHR_lights_punctual").is_some() {
            vnode.light_node = Some(i);
        }
        let id = tree.push(vnode);
        tree.of_node.push(id);
        let mut own = Vec::new();
        for instance in instances {
            own.push(tree.push(instance));
        }
        glb_children.push(own);
    }
    for (i, node) in nodes.iter().enumerate() {
        let id = tree.of_node[i];
        let mut children = Vec::new();
        for child in indices(&node["children"]) {
            children.push(*tree.of_node.get(child).ok_or("a node names a missing child")?);
        }
        children.append(&mut glb_children[i]);
        for &child in &children {
            if tree.nodes[child].parent.replace(id).is_some() {
                return Err("a glTF node has multiple parents".into());
            }
        }
        tree.nodes[id].children = children;
    }
    // A cycle leaves nodes that no root reaches.
    let roots: Vec<usize> = (0..tree.nodes.len()).filter(|&id| tree.nodes[id].parent.is_none()).collect();
    let mut reached = 0;
    let mut pending = roots.clone();
    while let Some(id) = pending.pop() {
        reached += 1;
        pending.extend_from_slice(&tree.nodes[id].children);
    }
    if reached != tree.nodes.len() {
        return Err("glTF nodes have a parent cycle".into());
    }
    for (scene, value) in doc.list("scenes").iter().enumerate() {
        let mut pending: Vec<usize> = indices(&value["nodes"]).filter_map(|n| tree.of_node.get(n).copied()).collect();
        while let Some(id) = pending.pop() {
            if !tree.nodes[id].scenes.contains(&scene) {
                tree.nodes[id].scenes.push(scene);
                pending.extend_from_slice(&tree.nodes[id].children);
            }
        }
    }
    let mut root = VNode::new();
    root.kind = Kind::DummyRoot;
    root.default_name = "Root".into();
    root.children = roots.clone();
    tree.root = tree.push(root);
    for id in roots {
        tree.nodes[id].parent = Some(tree.root);
    }
    Ok(tree)
}

fn gpu_instances(doc: &Doc, ext: &Value, mesh: usize, node: usize) -> Result<Vec<VNode>, String> {
    let read = |name: &str| match ext["attributes"][name].as_u64() {
        Some(accessor) => doc.accessor(accessor as usize).map(Some),
        None => Ok(None),
    };
    let translation = read("TRANSLATION")?;
    let rotation = read("ROTATION")?;
    let scale = read("SCALE")?;
    let count = [&translation, &rotation, &scale].iter().find_map(|a| a.as_ref().map(|a| a.count()));
    let Some(count) = count else { return Ok(Vec::new()) };
    for a in [&translation, &rotation, &scale].into_iter().flatten() {
        if a.count() != count {
            return Err("GPU instance attributes have different counts".into());
        }
    }
    Ok((0..count)
        .map(|i| {
            let mut vnode = VNode::new();
            vnode.kind = Kind::Inst;
            vnode.default_name = format!("Node_{node}.{i}");
            vnode.base = (
                doc.loc(translation.as_ref().map_or([0.; 3], |a| a.array(i))),
                doc.quat(rotation.as_ref().map_or([0., 0., 0., 1.], |a| a.array(i))),
                doc.scale(scale.as_ref().map_or([1.; 3], |a| a.array(i))),
            );
            vnode.inst_mesh = Some(mesh);
            vnode
        })
        .collect())
}

fn path_from_root(tree: &Tree, id: usize) -> Vec<usize> {
    let mut path = Vec::new();
    let mut next = Some(id);
    while let Some(id) = next {
        path.push(id);
        next = tree.nodes[id].parent;
    }
    path.reverse();
    path
}

fn mark_bones_and_armas(tree: &mut Tree, doc: &Doc) -> Result<(), String> {
    for skin in doc.list("skins") {
        let joints: Vec<usize> = indices(&skin["joints"])
            .map(|j| tree.of_node.get(j).copied().ok_or("a skin names a missing joint"))
            .collect::<Result<_, _>>()?;
        if joints.is_empty() {
            return Err("a skin has no joints".into());
        }
        let skeleton = skin["skeleton"].as_u64().and_then(|n| tree.of_node.get(n as usize).copied());
        let mut common: Vec<usize> = Vec::new();
        for &id in joints.iter().chain(&skeleton) {
            let path = path_from_root(tree, id);
            if common.is_empty() {
                common = path;
            } else {
                let same = common.iter().zip(&path).take_while(|(a, b)| a == b).count();
                common.truncate(same);
            }
        }
        let mut arma = *common.last().ok_or("a skin has no common ancestor")?;
        if joints.contains(&arma) {
            arma = tree.nodes[arma].parent.unwrap_or(tree.root);
        }
        if tree.nodes[arma].kind != Kind::Bone {
            let scenes: BTreeSet<usize> = joints.iter().flat_map(|&j| tree.nodes[j].scenes.iter().copied()).collect();
            let node = &mut tree.nodes[arma];
            node.kind = Kind::Object;
            node.is_arma = true;
            node.arma_name = skin["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Armature").to_owned();
            node.scenes = scenes.into_iter().collect();
        }
        for &joint in &joints {
            let mut joint = joint;
            while joint != arma {
                tree.nodes[joint].kind = Kind::Bone;
                tree.nodes[joint].is_arma = false;
                match tree.nodes[joint].parent {
                    Some(parent) => joint = parent,
                    None => break,
                }
            }
        }
    }
    let mut pending = vec![(tree.root, ROOT)];
    while let Some((id, mut arma)) = pending.pop() {
        if tree.nodes[id].is_arma {
            arma = id;
        } else if tree.nodes[id].kind == Kind::Bone {
            tree.nodes[id].bone_arma = arma;
        } else {
            arma = ROOT;
        }
        pending.extend(tree.nodes[id].children.iter().map(|&child| (child, arma)));
    }
    Ok(())
}

fn move_skinned_meshes(tree: &mut Tree, doc: &Doc) -> Result<(), String> {
    for id in 0..tree.nodes.len() {
        let Some(mesh_node) = tree.nodes[id].mesh_node else { continue };
        let Some(skin) = doc.list("nodes")[mesh_node]["skin"].as_u64() else { continue };
        let first = doc.list("skins").get(skin as usize).and_then(|s| s["joints"][0].as_u64())
            .ok_or("a node names a missing skin")?;
        let arma = tree.nodes[tree.of_node[first as usize]].bone_arma;
        if arma == ROOT {
            return Err("a skin joint has no armature".into());
        }
        let animated = tree.nodes[id].node.is_some_and(|node| doc.animated_node(node));
        let node = &tree.nodes[id];
        let ok_to_move = !animated && node.kind == Kind::Object && !node.is_arma && node.children.is_empty()
            && node.camera_node.is_none() && node.light_node.is_none();
        if ok_to_move {
            if node.parent != Some(arma) {
                if let Some(parent) = node.parent {
                    tree.nodes[parent].children.retain(|&c| c != id);
                }
                tree.nodes[id].parent = Some(arma);
                tree.nodes[arma].children.push(id);
            }
            tree.nodes[id].base = (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE);
            continue;
        }
        let mut moved = VNode::new();
        moved.parent = Some(arma);
        moved.mesh_node = Some(mesh_node);
        moved.scenes = node.scenes.clone();
        let moved = tree.push(moved);
        tree.nodes[arma].children.push(moved);
        tree.nodes[id].mesh_node = None;
    }
    Ok(())
}

fn fixup_multitype_nodes(tree: &mut Tree) {
    for id in 0..tree.nodes.len() {
        let mut needs_move = tree.nodes[id].is_arma || tree.nodes[id].kind == Kind::Bone;
        for what in 0..3 {
            let node = &tree.nodes[id];
            let value = [node.mesh_node, node.camera_node, node.light_node][what];
            if value.is_none() {
                continue;
            }
            if needs_move {
                let mut child = VNode::new();
                match what {
                    0 => child.mesh_node = value,
                    1 => child.camera_node = value,
                    _ => child.light_node = value,
                }
                child.parent = Some(id);
                child.scenes = tree.nodes[id].scenes.clone();
                let child = tree.push(child);
                tree.nodes[id].children.push(child);
                match what {
                    0 => tree.nodes[id].mesh_node = None,
                    1 => tree.nodes[id].camera_node = None,
                    _ => tree.nodes[id].light_node = None,
                }
            }
            needs_move = true;
        }
    }
}

/// Append a local rotation to a vnode's world transform, leaving its children's.
fn local_rotation(tree: &mut Tree, id: usize, rot: Quat) {
    tree.nodes[id].rot_before *= rot;
    let inverse = rot.conjugate();
    for child in tree.nodes[id].children.clone() {
        tree.nodes[child].rot_after = inverse * tree.nodes[child].rot_after;
    }
}

fn correct_cameras_and_lights(tree: &mut Tree) {
    let half = std::f32::consts::FRAC_1_SQRT_2;
    for id in 0..tree.nodes.len() {
        if tree.nodes[id].camera_node.is_some() || tree.nodes[id].light_node.is_some() {
            local_rotation(tree, id, Quat::from_xyzw(half, 0., 0., half));
        }
    }
}

fn pick_bind_pose(tree: &mut Tree, doc: &Doc, options: &Options) -> Result<(), String> {
    let mut inverse_binds: HashMap<usize, Mat4> = HashMap::new();
    if options.guess_original_bind_pose {
        inverse_binds.insert(tree.root, Mat4::IDENTITY);
        for skin in doc.list("skins") {
            let Some(accessor) = skin["inverseBindMatrices"].as_u64() else { continue };
            if let Some(skeleton) = skin["skeleton"].as_u64() {
                let mut skeleton = *tree.of_node.get(skeleton as usize).ok_or("a skin names a missing skeleton")?;
                if indices(&skin["joints"]).any(|j| tree.of_node.get(j) == Some(&skeleton)) {
                    skeleton = tree.nodes[skeleton].parent.unwrap_or(tree.root);
                }
                inverse_binds.entry(skeleton).or_insert(Mat4::IDENTITY);
            }
            let matrices = doc.accessor(accessor as usize)?;
            for (i, joint) in indices(&skin["joints"]).enumerate() {
                if i >= matrices.count() {
                    return Err("a skin has fewer inverse bind matrices than joints".into());
                }
                inverse_binds.insert(tree.of_node[joint], doc.matrix(matrices.row(i)));
            }
        }
    }
    for id in 0..tree.nodes.len() {
        if tree.nodes[id].kind != Kind::Bone {
            continue;
        }
        let (mut trans, mut rot) = (tree.nodes[id].base.0, tree.nodes[id].base.1);
        if options.guess_original_bind_pose
            && let Some(own) = inverse_binds.get(&id)
            && let Some(parent) = tree.nodes[id].parent.and_then(|p| inverse_binds.get(&p))
        {
            let inverse = if own.determinant() != 0. { own.inverse() } else { Mat4::IDENTITY };
            let (t, r, _) = decompose(*parent * inverse);
            (trans, rot) = (t, r);
        }
        let node = &mut tree.nodes[id];
        (node.bind_trans, node.bind_rot) = (trans, rot);
        (node.edit_trans, node.edit_rot) = (trans, rot);
    }
    Ok(())
}

const MIN_BONE_LENGTH: f32 = 0.004;

fn bone_children(tree: &Tree, id: usize) -> impl Iterator<Item = Vec3> + '_ {
    tree.nodes[id].children.iter()
        .filter(|&&c| tree.nodes[c].kind == Kind::Bone)
        .map(|&c| tree.nodes[c].edit_trans)
        .filter(|loc| loc.length() > MIN_BONE_LENGTH)
}

fn prettify(tree: &mut Tree, options: &Options) {
    let mut pending = vec![(tree.root, None::<Quat>)];
    while let Some((id, parent_rot)) = pending.pop() {
        let mut rot = None;
        if tree.nodes[id].kind == Kind::Bone {
            let parent = tree.nodes[id].parent.map(|p| &tree.nodes[p]);
            let shortest = bone_children(tree, id).map(|loc| loc.length()).reduce(f32::min);
            let length = shortest.unwrap_or_else(|| match parent {
                Some(parent) if parent.kind == Kind::Bone => parent.bone_length,
                _ if tree.nodes[id].edit_trans.length() > MIN_BONE_LENGTH => tree.nodes[id].edit_trans.length(),
                _ => 1.,
            });
            tree.nodes[id].bone_length = length;
            let half = std::f32::consts::FRAC_1_SQRT_2;
            rot = match options.bone_heuristic {
                Heuristic::Blender => Some(Quat::from_xyzw(half, 0., 0., half)),
                Heuristic::Temperance | Heuristic::Fortune => {
                    let mut centroid = Vec3::ZERO;
                    let mut any = false;
                    for loc in bone_children(tree, id) {
                        centroid += loc;
                        any = true;
                    }
                    if !any {
                        parent_rot
                    } else {
                        let rot = centroid.try_normalize()
                            .map_or(Quat::IDENTITY, |c| Quat::from_rotation_arc(Vec3::Y, c));
                        Some(if options.bone_heuristic == Heuristic::Temperance { signed_perm_quat(rot) } else { rot })
                    }
                }
            };
            if let Some(rot) = rot {
                tree.nodes[id].edit_rot *= rot;
                let inverse = rot.conjugate();
                for child in tree.nodes[id].children.clone() {
                    let node = &mut tree.nodes[child];
                    if node.kind == Kind::Bone {
                        node.edit_trans = inverse * node.edit_trans;
                        node.edit_rot = inverse * node.edit_rot;
                    }
                }
                local_rotation(tree, id, rot);
            }
        }
        // Depth first, in order: the last child pushed is visited first.
        pending.extend(tree.nodes[id].children.iter().rev().map(|&c| (c, rot)));
    }
}

fn calc_bone_matrices(tree: &mut Tree) {
    let mut pending = vec![tree.root];
    while let Some(id) = pending.pop() {
        if tree.nodes[id].kind == Kind::Bone {
            let parent = tree.nodes[id].parent.map(|p| &tree.nodes[p]).filter(|p| p.kind == Kind::Bone);
            let (bind, edit) = parent.map_or((Mat4::IDENTITY, Mat4::IDENTITY), |p| (p.bind_arma, p.edit_arma));
            let node = &mut tree.nodes[id];
            node.bind_arma = bind * Mat4::from_rotation_translation(node.bind_rot, node.bind_trans);
            node.edit_arma = edit * Mat4::from_rotation_translation(node.edit_rot, node.edit_trans);
        }
        pending.extend_from_slice(&tree.nodes[id].children);
    }
}
