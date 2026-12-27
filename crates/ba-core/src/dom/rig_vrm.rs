// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Handle, Kind, NativeEngine, Result, custom::{init_record_system_group, init_system_group}};
use glam::{Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

pub struct VrmRig {
    pub tall: f32,
    pub head_ratio: f32,
    pub head_width_ratio: f32,
    pub aging_ratio: f32,
    pub eye_depth: f32,
    pub shoulder_in_width: f32,
    pub shoulder_width: f32,
    pub arm_length_ratio: f32,
    pub hand_ratio: f32,
    pub finger_1_2_ratio: f32,
    pub finger_2_3_ratio: f32,
    pub nail_bone: bool,
    pub leg_length_ratio: f32,
    pub leg_width_ratio: f32,
    pub leg_size: f32,
    pub skip_heavy_setup: bool,
}

struct Bone {
    name: String,
    human: Option<String>,
    human1: Option<String>,
    head: Vec3,
    tail: Vec3,
    parent: Option<usize>,
    radius: f32,
}

#[derive(Default)]
struct Skeleton(Vec<Bone>);

impl Skeleton {
    fn single(&mut self, name: &str, head: Vec3, tail: Vec3, parent: Option<usize>) -> usize {
        let id = self.0.len();
        let human = parent.map(|_| name.to_owned());
        self.0.push(Bone { name: name.to_owned(), human1: human.clone(), human, head, tail, parent, radius: 0.1 });
        id
    }

    fn pair(&mut self, name: &str, human: Option<(&str, &str)>, head: Vec3, tail: Vec3, parents: [usize; 2], radius: f32) -> [usize; 2] {
        std::array::from_fn(|side| {
            let i = self.0.len();
            let (suffix, key, flip) = if side == 0 { ("L", "left", Vec3::ONE) } else { ("R", "right", Vec3::new(-1.,1.,1.)) };
            self.0.push(Bone {
                name: format!("{name}.{suffix}"),
                human: human.map(|(name, _)| format!("{key}{name}")),
                human1: human.map(|(_, name)| format!("{key}_{name}")),
                head: head * flip, tail: tail * flip, parent: Some(parents[side]), radius,
            });
            i
        })
    }

    fn tail(&self, pair: [usize; 2]) -> Vec3 { self.0[pair[0]].tail }
}

impl VrmRig {
    fn skeleton(&self) -> Skeleton {
        let mut b = Skeleton::default();
        let head_size = self.tall / self.head_ratio;
        let hand_size = head_size * 0.75 * self.hand_ratio;
        let adult = 1. - self.leg_length_ratio;
        let child = 0.625 * (1. - self.aging_ratio) + adult * self.aging_ratio;
        let fraction = (8. - self.head_ratio) / 4.;
        let groin = self.tall * (1. - (adult * (1. - fraction) + child * fraction));
        let neck_length = head_size * (2. / 3.);
        let hips_z = groin + head_size * 0.75;
        let thorax = self.tall - hips_z - head_size - neck_length * 0.5;
        let spine_z = hips_z + thorax * (5. / 17.);
        let chest_z = hips_z + thorax;
        let neck_z = self.tall - head_size - neck_length * 0.5;
        let head_z = self.tall - head_size + neck_length * 0.5;
        let root = b.single("root", Vec3::ZERO, Vec3::Z * 0.3, None);
        let hips = b.single("hips", Vec3::Z * groin, Vec3::Z * hips_z, Some(root));
        let spine = b.single("spine", Vec3::Z * hips_z, Vec3::Z * spine_z, Some(hips));
        let chest = b.single("chest", Vec3::Z * spine_z, Vec3::Z * chest_z, Some(spine));
        let neck = b.single("neck", Vec3::Z * neck_z, Vec3::Z * head_z, Some(chest));
        let head = b.single("head", Vec3::Z * head_z, Vec3::Z * self.tall, Some(neck));
        let eye = Vec3::new(head_size * self.head_width_ratio / 5., 0., self.tall - head_size * 0.5);
        b.pair("eye", Some(("Eye", "eye")), eye, eye + Vec3::Y * self.eye_depth, [head; 2], 0.1);
        let width = head_size * self.leg_width_ratio * 0.25;
        let thigh_z = groin + head_size * (3. / 8.);
        let ankle_z = self.tall * 0.05;
        let leg = b.pair("upper_leg", Some(("UpperLeg", "upper_leg")), Vec3::new(width,0.,thigh_z),
            Vec3::new(width,0.,thigh_z - (thigh_z - ankle_z) * 0.5), [hips; 2], width * 0.9);
        let shin = b.pair("lower_leg", Some(("LowerLeg", "lower_leg")), b.tail(leg), Vec3::new(width,0.,ankle_z), leg, width * 0.9);
        let foot = b.pair("foot", Some(("Foot", "foot")), b.tail(shin), Vec3::new(width,-self.leg_size * (2. / 3.),0.), shin, width * 0.9);
        b.pair("toes", Some(("Toes", "toes")), b.tail(foot), Vec3::new(width,-self.leg_size,0.), foot, width * 0.5);
        let start = Vec3::new(self.shoulder_in_width * 0.5,0.,chest_z);
        let shoulders = b.pair("shoulder", Some(("Shoulder", "shoulder")), start, start + Vec3::X * self.shoulder_width, [chest; 2], hand_size * 0.4);
        let ratio = (self.head_ratio - 6.) * 0.5;
        let arm_length = head_size * ((1. - ratio) + 1.5 * ratio) * self.arm_length_ratio;
        let arms = b.pair("upper_arm", Some(("UpperArm", "upper_arm")), b.tail(shoulders), b.tail(shoulders) + Vec3::X * arm_length, shoulders, hand_size * 0.4);
        let forearm_length = (arm_length - hand_size * 0.5).max(arm_length * 0.8);
        let forearms = b.pair("lower_arm", Some(("LowerArm", "lower_arm")), b.tail(arms), b.tail(arms) + Vec3::X * forearm_length, arms, hand_size * 0.4);
        let half = hand_size * 0.5;
        let hands = b.pair("hand", Some(("Hand", "hand")), b.tail(forearms), b.tail(forearms) + Vec3::X * half, forearms, hand_size * 0.25);
        let offset = -hand_size / 16.;
        let short = half - (1. / 2.3125) * half / 3.;
        for (finger, label, base, lateral, length) in [
            ("thumb", "Thumb", b.0[hands[0]].head, 3., half), ("index", "Index", b.tail(hands), 3., short),
            ("middle", "Middle", b.tail(hands), 1., half), ("ring", "Ring", b.tail(hands), -1., short),
            ("little", "Little", b.tail(hands), -3., short * ((1. / 2.3125) + (1. / 2.3125) * 0.75)),
        ] {
            let r = self.finger_1_2_ratio;
            let rr = r * self.finger_2_3_ratio;
            let total = length / (1. + r + rr);
            let mut start = base + Vec3::Y * offset * lateral;
            let mut parent = hands;
            let first = b.0.len();
            for (index, (part, label_part, length)) in [("proximal", "Proximal", total), ("intermediate", "Intermediate", total * r), ("distal", "Distal", total * rr)].into_iter().enumerate() {
                let name0 = format!("{label}{label_part}");
                let part1 = if finger == "thumb" { ["metacarpal", "proximal", "distal"][index] } else { part };
                let name1 = format!("{finger}_{part1}");
                let end = start + Vec3::X * length;
                parent = b.pair(&format!("{finger}_{part}"), Some((&name0, &name1)), start, end, parent, hand_size / 18.);
                start = end;
            }
            if self.nail_bone {
                b.pair(&format!("{finger}_nail"), None, start, start + Vec3::X * (total * rr), parent, hand_size / 20.);
            }
            if finger == "thumb" {
                for side in 0..2 {
                    let pivot = b.0[first + side].head;
                    let rotate = Quat::from_rotation_z(if side == 0 { -std::f32::consts::FRAC_PI_4 } else { std::f32::consts::FRAC_PI_4 });
                    for i in (first + side..first + 6).step_by(2) {
                        let bone = &mut b.0[i];
                        bone.head = pivot + rotate * (bone.head - pivot);
                        bone.tail = pivot + rotate * (bone.tail - pivot);
                    }
                }
            }
        }
        let mut closest: Vec<Option<(f32, usize)>> = vec![None; b.0.len()];
        for (i, bone) in b.0.iter().enumerate() {
            if let Some(p) = bone.parent {
                let distance = (b.0[p].tail - bone.head).length_squared();
                if closest[p].is_none_or(|(d, _)| distance < d) { closest[p] = Some((distance, i)); }
            }
        }
        for (i, child) in closest.into_iter().enumerate() {
            if let Some((d, j)) = child && d < 1e-12 && (b.0[i].head - b.0[j].head).length_squared() >= 1e-10 {
                b.0[i].tail = b.0[j].head;
            }
        }
        b
    }
}

fn metadata(options: &VrmRig, head_id: &str, map: &HashMap<&str, &str>, map1: &HashMap<&str, &str>) -> Value {
    let mut human_bones = Vec::new();
    let mut add = |bone: String| {
        human_bones.push(if let Some(id) = map.get(bone.as_str()) {
            json!({"bone": bone,"node":{"bone_uuid":id}})
        } else { json!({"bone":bone}) });
    };
    for name in ["hips","spine","chest","upperChest","neck","head","leftEye","rightEye","jaw"] { add(name.to_owned()); }
    for parts in [["UpperLeg","LowerLeg","Foot","Toes"],["Shoulder","UpperArm","LowerArm","Hand"]] {
        for side in ["left","right"] { for part in parts { add(format!("{side}{part}")); } }
    }
    for side in ["left","right"] {
        for finger in ["Thumb","Index","Middle","Ring","Little"] {
            for part in ["Proximal","Intermediate","Distal"] { add(format!("{side}{finger}{part}")); }
        }
    }
    let mut human_bones1 = Map::new();
    if !options.skip_heavy_setup {
        human_bones1.insert("initial_automatic_bone_assignment".to_owned(), json!(false));
        for (&name, &uuid) in map1 { human_bones1.insert(name.to_owned(), json!({"node":{"bone_uuid":uuid}})); }
    }
    let presets: Vec<_> = ["Neutral","A","I","U","E","O","Blink","Joy","Angry","Sorrow","Fun","LookUp","LookDown","LookLeft","LookRight","Blink_L","Blink_R"]
        .into_iter().enumerate().map(|(i,name)| json!({"name":name,"preset_name":i+1})).collect();
    json!({
        "addon_version":[4,10,6],
        "vrm0":{
            "humanoid":{"human_bones":human_bones,"pose":0},
            "first_person":{"first_person_bone":{"bone_uuid":head_id},"first_person_bone_offset":[0.,0.,0.06],
                "look_at_horizontal_inner":{"y_range":8.},"look_at_horizontal_outer":{"y_range":12.}},
            "meta":{"author":"undefined","contact_information":"undefined","reference":"undefined","title":"undefined","version":"undefined"},
            "blend_shape_master":{"blend_shape_groups":presets}
        },
        "vrm1":{"humanoid":{"pose":0,"human_bones":human_bones1},"look_at":{"offset_from_head_bone":[-options.eye_depth, options.tall / options.head_ratio / 6.,0.]}}
    })
}

impl NativeEngine {
    pub fn add_vrm_rig(&mut self, options: &VrmRig, collection: Option<Handle>, custom_property: &str) -> Result<Handle> {
        let skeleton = options.skeleton();
        self.transaction(|engine| engine.defer_evaluation(|engine| {
            let arm = engine.create(Kind::Armature, "Armature")?;
            let mut ids = Vec::<Option<Handle>>::with_capacity(skeleton.0.len());
            for bone in &skeleton.0 {
                let parent = bone.parent.and_then(|i| ids[i]);
                ids.push(if bone.head.distance_squared(bone.tail) <= 1e-12 { parent } else {
                    Some(engine.create_bone(arm, &bone.name, bone.head.to_array(), bone.tail.to_array(), parent)?)
                });
            }
            let object = if let Some(collection) = collection {
                let object = engine.create_unlinked_object("Armature", Some(arm))?;
                engine.link_object(collection, object)?;
                object
            } else { engine.create_object("Armature", Some(arm))? };
            engine.ensure_object_pose(object)?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let uuids: Vec<_> = (0..ids.len()).map(|i| {
                let mut h = blake3::Hasher::new();
                h.update(&now.to_le_bytes());
                h.update(&arm.old().to_le_bytes());
                h.update(&(i as u64).to_le_bytes());
                let hash = h.finalize().to_hex();
                hash[..32].to_owned()
            }).collect();
            let mut map = HashMap::new();
            let mut map1 = HashMap::new();
            engine.edit(|edit| {
                for (i, (bone, handle)) in skeleton.0.iter().zip(ids).enumerate() {
                    if bone.head.distance_squared(bone.tail) <= 1e-12 { continue; }
                    let handle = handle.expect("defined bone has an SDNA record");
                    let connected = bone.parent.is_some_and(|p| skeleton.0[p].tail == bone.head);
                    edit.int(handle.key, "flag", if connected { 1 << 4 } else { 0 })?;
                    if edit.value(handle.key)?.field("drawtype").is_some() { edit.int(handle.key, "drawtype", -1)?; }
                    edit.floats(handle.key, "rad_head", &[bone.radius])?;
                    edit.floats(handle.key, "rad_tail", &[bone.radius])?;
                    edit.floats(handle.key, "dist", &[0.01])?;
                    init_record_system_group(edit, handle.key, "system_properties", "vrm_addon_extension", &json!({"uuid":uuids[i]}))?;
                    if !options.skip_heavy_setup {
                        if let Some(name) = &bone.human { map.insert(name.as_str(), uuids[i].as_str()); }
                        if let Some(name) = &bone.human1 { map1.insert(name.as_str(), uuids[i].as_str()); }
                    }
                }
                init_system_group(edit, arm.old(), "vrm_addon_extension", &metadata(options, &uuids[5], &map, &map1))
            })?;
            if !custom_property.is_empty() { engine.idprop_set(object, custom_property, json!(true))?; }
            engine.select(&[object], Some(object))?;
            Ok(object)
        }))
    }
}
