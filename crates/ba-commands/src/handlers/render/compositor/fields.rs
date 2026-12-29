//! Function and texture nodes in compositor trees: single values are folded
//! while compiling, images are evaluated pixel by pixel.

use super::*;
use ba_core::blend_bridge::{ColumnKind, FieldColumn, FieldNode, FieldResult, evaluate_field_node};
use std::borrow::Cow;
use ba_blend::Blend;
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Op {
    file: Arc<Blend<'static>>,
    spec: FieldNode,
    /// Unlinked texture coordinates read the image's uniform coordinates.
    coordinates: bool,
}

/// Node types the field interpreter evaluates.
pub(super) fn handles(idname: &str) -> bool {
    idname.starts_with("FunctionNode")
        || idname.starts_with("ShaderNode")
        || matches!(
            idname,
            "GeometryNodeObjectInfo"
                | "GeometryNodeCameraInfo" | "GeometryNodeBoneInfo" | "GeometryNodeWarning" | "GeometryNodeIsViewport"
                | "GeometryNodeInputObject" | "GeometryNodeInputActiveCamera" | "GeometryNodeInputFont"
                | "GeometryNodeImportText"
        )
}

impl Op {
    fn evaluate(&self, values: &[Data<'_>], domain: Option<Shape>, translation: [f32; 2]) -> Result<FieldResult, String> {
        let shape = domain.unwrap_or(Shape { w: 1, h: 1 });
        let rows = shape.len();
        let columns: Vec<_> = values
            .iter()
            .zip(&self.spec.inputs)
            .map(|(data, (_, kind))| {
                if let Data::Constant(pixel) = data {
                    return FieldColumn::Single(*pixel);
                }
                if let Some((size, pixels)) = data.plane()
                    && size == shape && translation == [0.; 2]
                {
                    return FieldColumn::Pixels(Cow::Borrowed(pixels));
                }
                let sample = data.typed_sampler_in_domain(shape, translation, matches!(kind, ColumnKind::Color));
                FieldColumn::Pixels(Cow::Owned(
                    (0..rows).map(|i| sample(i % shape.w, i / shape.w)).collect(),
                ))
            })
            .collect();
        let positions = (self.coordinates && domain.is_some()).then(|| {
            let [w, h] = [shape.w as f32, shape.h as f32];
            (0..rows)
                .map(|i| {
                    let (x, y) = ((i % shape.w) as f32, (shape.h - 1 - i / shape.w) as f32);
                    [(2.0 * x + 1.0 - w) / w.max(h), (2.0 * y + 1.0 - h) / w.max(h), 0.0]
                })
                .collect()
        });
        evaluate_field_node(&self.file, &self.spec, &columns, positions, rows).map_err(|e| format!("{e:#}"))
    }

    pub(super) fn apply(&self, values: &[Data<'_>], frame: Shape) -> Result<Data<'static>, String> {
        let primary = values.iter().find(|d| d.shape().is_some());
        let domain = primary.and_then(Data::shape).or(self.coordinates.then_some(frame));
        let translation = primary.map_or([0.; 2], Data::translation);
        match self.evaluate(values, domain, translation)? {
            FieldResult::Pixels(pixels) => Ok(match domain {
                Some(shape) => Data::owned(shape, pixels).on_domain(shape, primary.and_then(Data::realized_domain)),
                None => Data::Constant(pixels[0]),
            }),
            FieldResult::Value(_) => Ok(Data::Constant([0.; 4])),
        }
    }
}

impl<'a> Compiler<'a> {
    pub(super) fn field_node(
        &mut self, scope: usize, node: Record<'a>, socket: Record<'a>,
    ) -> Result<usize, CommandError> {
        let mut inputs = Vec::new();
        let mut args = Vec::new();
        let mut constants = Vec::new();
        let mut unlinked_coordinates = false;
        for input in node.list("inputs") {
            if input.int("flag") & SOCKET_UNAVAILABLE != 0 {
                continue;
            }
            let source = self.source(scope, input)?;
            if let Some((step, _)) = source
                && let Step::Context(value) = &self.steps[step]
            {
                constants.push((input.old(), value.clone()));
                continue;
            }
            if source.is_none() {
                unlinked_coordinates |= matches!(input.string("identifier"), "Vector" | "W");
                continue;
            }
            let Some(kind) = ColumnKind::of_socket(input.int("type")) else { continue };
            args.push(self.input(scope, input, ValueType::from_socket(input))?);
            inputs.push((input.old(), kind));
        }
        let coordinates = node.string("idname").starts_with("ShaderNodeTex") && unlinked_coordinates;
        let tree = self.scopes[scope].tree.old();
        let op = Op {
            file: self.eng.document_arc(),
            spec: FieldNode { tree, node: node.old(), output: socket.old(), inputs, constants },
            coordinates,
        };
        let constants: Option<Vec<Data<'static>>> = args
            .iter()
            .map(|&i| match self.steps[i] {
                Step::Constant(v) => Some(Data::Constant(v)),
                _ => None,
            })
            .collect();
        if !coordinates && let Some(values) = constants {
            let out = op.evaluate(&values, None, [0.; 2]).map_err(|e| node_error(node, &e))?;
            return Ok(self.push(match out {
                FieldResult::Pixels(pixels) => Step::Constant(pixels[0]),
                FieldResult::Value(value) => Step::Context(value),
            }));
        }
        Ok(self.push(Step::Node {
            label: label(node),
            offset: Some(node.offset()),
            kind: Kernel::Fields(Box::new(op)),
            args,
        }))
    }
}
