//! The stage an export builds: prims and properties with typed values, written
//! either as a crate (USDC) or as text (USDA).
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq)]
pub(in super::super) enum Value<'a> {
    Bool(bool),
    Int(i32),
    Float(f32),
    Double(f64),
    Token(Cow<'a, str>),
    String(Cow<'a, str>),
    Asset(Cow<'a, str>),
    Float2([f32; 2]),
    Float3([f32; 3]),
    Float4([f32; 4]),
    Double2([f64; 2]),
    Double3([f64; 3]),
    Double4([f64; 4]),
    Int2([i32; 2]),
    Int3([i32; 3]),
    Int4([i32; 4]),
    /// w, x, y, z.
    Quatf([f32; 4]),
    /// Row-major with row vectors, as `GfMatrix4d` stores it.
    Matrix(Box<[f64; 16]>),
    Bools(Cow<'a, [bool]>),
    Ints(Cow<'a, [i32]>),
    Int64s(Cow<'a, [i64]>),
    Floats(Cow<'a, [f32]>),
    Doubles(Cow<'a, [f64]>),
    Float2s(Cow<'a, [[f32; 2]]>),
    Float3s(Cow<'a, [[f32; 3]]>),
    Float4s(Cow<'a, [[f32; 4]]>),
    /// Each w, x, y, z.
    Quatfs(Vec<[f32; 4]>),
    Half3s(Vec<[f32; 3]>),
    Matrices(Vec<[f64; 16]>),
    Tokens(Vec<String>),
    Strings(Vec<String>),
}

#[derive(Debug, Clone, Default)]
pub(in super::super) struct Attribute<'a> {
    pub type_name: &'static str,
    pub uniform: bool,
    pub custom: bool,
    pub value: Option<Value<'a>>,
    pub samples: Vec<(f64, Value<'a>)>,
    pub connect: Option<String>,
    pub interpolation: Option<&'static str>,
    pub element_size: Option<i32>,
    /// `colorSpace` metadata of an asset-valued attribute.
    pub color_space: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub(in super::super) enum Property<'a> {
    Attribute(Attribute<'a>),
    Relationship { targets: Vec<String>, prepend: bool },
}

#[derive(Debug, Clone, Default)]
pub(in super::super) struct Prim<'a> {
    pub name: String,
    /// Empty for an untyped `def`.
    pub type_name: &'static str,
    pub apis: Vec<&'static str>,
    pub active: Option<bool>,
    pub instanceable: bool,
    /// Prepended references to prims of this layer.
    pub references: Vec<String>,
    /// `customData = { dictionary Blender = { bool generated = 1 } }`.
    pub generated: bool,
    pub display_name: Option<String>,
    pub props: Vec<(String, Property<'a>)>,
    pub children: Vec<Prim<'a>>,
}

impl<'a> Prim<'a> {
    pub fn new(name: impl Into<String>, type_name: &'static str) -> Self {
        Self { name: name.into(), type_name, ..Default::default() }
    }

    pub fn api(&mut self, schema: &'static str) {
        if !self.apis.contains(&schema) {
            self.apis.push(schema);
        }
    }

    pub fn property_mut(&mut self, name: &str) -> Option<&mut Property<'a>> {
        self.props.iter_mut().find(|(n, _)| n == name).map(|(_, p)| p)
    }

    pub fn has(&self, name: &str) -> bool {
        self.props.iter().any(|(n, _)| n == name)
    }

    /// Add or replace a property.
    pub fn set_property(&mut self, name: impl Into<String>, property: Property<'a>) {
        let name = name.into();
        match self.props.iter_mut().find(|(n, _)| *n == name) {
            Some(slot) => slot.1 = property,
            None => self.props.push((name, property)),
        }
    }

    /// The attribute called `name`, created empty when new.
    pub fn attribute(&mut self, name: &str, type_name: &'static str) -> &mut Attribute<'a> {
        let index = match self.props.iter().position(|(n, _)| n == name) {
            Some(index) => index,
            None => {
                self.props.push((
                    name.to_owned(),
                    Property::Attribute(Attribute { type_name, ..Default::default() }),
                ));
                self.props.len() - 1
            }
        };
        if !matches!(self.props[index].1, Property::Attribute(_)) {
            self.props[index].1 = Property::Attribute(Attribute { type_name, ..Default::default() });
        }
        match &mut self.props[index].1 {
            Property::Attribute(attribute) => attribute,
            Property::Relationship { .. } => unreachable!("replaced by an attribute above"),
        }
    }

    pub fn set(&mut self, name: &str, type_name: &'static str, value: Value<'a>) -> &mut Attribute<'a> {
        let attribute = self.attribute(name, type_name);
        attribute.value = Some(value);
        attribute
    }

    pub fn uniform(&mut self, name: &str, type_name: &'static str, value: Value<'a>) {
        self.set(name, type_name, value).uniform = true;
    }

    pub fn custom(&mut self, name: &str, type_name: &'static str, value: Value<'a>) {
        self.set(name, type_name, value).custom = true;
    }

    pub fn token(&mut self, name: &str, value: &'static str) {
        self.set(name, "token", Value::Token(Cow::Borrowed(value)));
    }

    pub fn declare(&mut self, name: &str, type_name: &'static str) {
        self.attribute(name, type_name);
    }

    pub fn connect(&mut self, name: &str, type_name: &'static str, source: String) {
        self.attribute(name, type_name).connect = Some(source);
    }

    pub fn relate(&mut self, name: &str, targets: Vec<String>) {
        self.set_property(name, Property::Relationship { targets, prepend: false });
    }

    pub fn child(&mut self, name: &str) -> Option<&mut Prim<'a>> {
        self.children.iter_mut().find(|p| p.name == name)
    }
}

#[derive(Debug, Clone, Default)]
pub(in super::super) struct Layer<'a> {
    pub default_prim: String,
    pub documentation: String,
    pub meters_per_unit: f64,
    pub up_axis: &'static str,
    /// Frames per second and first and last time code of an animated stage.
    pub timing: Option<(f64, f64, f64)>,
    pub prims: Vec<Prim<'a>>,
}

impl<'a> Layer<'a> {
    /// The prim at an absolute path such as `/root/Cube`.
    pub fn prim_mut(&mut self, path: &str) -> Option<&mut Prim<'a>> {
        let mut parts = path.split('/').filter(|p| !p.is_empty());
        let first = parts.next()?;
        let mut prim = self.prims.iter_mut().find(|p| p.name == first)?;
        for part in parts {
            prim = prim.child(part)?;
        }
        Some(prim)
    }
}

/// `UsdUtilsSparseValueWriter`: consecutive equal values are written once, and
/// a held value is written again right before it changes.
#[derive(Debug, Clone, Default)]
pub(in super::super) struct Track<'a> {
    pub default: Option<Value<'a>>,
    pub samples: Vec<(f64, Value<'a>)>,
    /// The schema fallback: equal values before the first change are unwritten.
    pub fallback: Option<Value<'a>>,
    held: Option<f64>,
}

impl<'a> Track<'a> {
    pub fn with_default(value: Value<'a>) -> Self {
        Self { default: Some(value), ..Default::default() }
    }

    pub fn with_fallback(value: Value<'a>) -> Self {
        Self { fallback: Some(value), ..Default::default() }
    }

    pub fn push(&mut self, time: f64, value: Value<'a>) {
        let last = self.samples.last().map(|(_, v)| v).or(self.default.as_ref()).or(self.fallback.as_ref());
        if last == Some(&value) {
            self.held = Some(time);
            return;
        }
        if let (Some(held), Some(last)) = (self.held.take(), last) {
            let last = last.clone();
            if self.samples.last().is_none_or(|&(t, _)| t < held) {
                self.samples.push((held, last));
            }
        }
        self.samples.push((time, value));
    }

    pub fn is_empty(&self) -> bool {
        self.default.is_none() && self.samples.is_empty()
    }

    /// Move into a property of `prim`; an empty track writes nothing.
    pub fn into_attribute<'p>(self, prim: &'p mut Prim<'a>, name: &str, type_name: &'static str) -> Option<&'p mut Attribute<'a>> {
        if self.is_empty() {
            return None;
        }
        let attribute = prim.attribute(name, type_name);
        attribute.value = self.default;
        attribute.samples = self.samples;
        Some(attribute)
    }
}
