//! Pointer names and target types for rigid-body settings.
use super::{COLLECTION_KINDS, OBJECT_KINDS, TargetCheck, Value};

pub(super) fn pointer_field(value: Value<'_>, key: &str) -> Option<String> {
    Some(
        match (value.ty(), key) {
            ("Object", "rigid_body") => "rigidbody_object",
            ("Object", "field") => "pd",
            ("Object", "rigid_body_constraint") => "rigidbody_constraint",
            ("RigidBodyWorld", "collection") => "group",
            ("EffectorWeights", "collection") => "group",
            ("PartDeflect", "source_object") => "f_source",
            ("PartDeflect", "texture") => "tex",
            ("RigidBodyCon", "object1") => "ob1",
            ("RigidBodyCon", "object2") => "ob2",
            _ => return None,
        }
        .into(),
    )
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    let kinds = match (ty, key) {
        ("RigidBodyWorld", "collection" | "constraints")
        | ("EffectorWeights", "collection" | "group") => COLLECTION_KINDS,
        ("RigidBodyCon", "object1" | "object2") | ("PartDeflect", "source_object") => OBJECT_KINDS,
        ("PartDeflect", "texture") => return Some((TargetCheck::AnyId, false)),
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), false))
}
