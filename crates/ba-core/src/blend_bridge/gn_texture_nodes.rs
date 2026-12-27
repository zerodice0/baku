use super::*;
use rayon::prelude::*;

#[path = "gn_gabor.rs"]
mod gabor;
#[path = "gn_radial.rs"]
pub(crate) mod radial;

pub(in crate::blend_bridge::eval) enum Texture {
    Wave { vector: Rc<Field>, params: [Rc<Field>; 6], mode: [i32; 4], color: bool },
    Voronoi { vector: Rc<Field>, params: [Rc<Field>; 8], default: gn_textures::VoronoiParams, output: VoronoiOutput },
    Gabor { vector: Rc<Field>, params: [Rc<Field>; 4], three: bool, output: gabor::Output },
    Radial { vector: Rc<Field>, sides: Rc<Field>, roundness: Rc<Field>, normalize: bool, output: radial::Output },
    ColorMix { a: Rc<Field>, b: Rc<Field>, factor: Rc<Field>, blend: i32, clamp_factor: bool, clamp_result: bool },
}

#[derive(Clone, Copy)]
pub(in crate::blend_bridge::eval) enum VoronoiOutput { Distance, Radius, W, Position, Color }

impl Texture {
    pub(super) fn kind(&self) -> Kind {
        match self {
            Self::Wave { color: true, .. } | Self::ColorMix { .. }
            | Self::Radial { output: radial::Output::Coordinates, .. }
            | Self::Voronoi { output: VoronoiOutput::Position | VoronoiOutput::Color, .. } => Kind::Vector,
            _ => Kind::Float,
        }
    }

    pub(super) fn children(&self) -> Vec<&Rc<Field>> {
        match self {
            Self::Wave { vector, params, .. } => std::iter::once(vector).chain(params).collect(),
            Self::Voronoi { vector, params, .. } => std::iter::once(vector).chain(params).collect(),
            Self::Gabor { vector, params, .. } => std::iter::once(vector).chain(params).collect(),
            Self::Radial { vector, sides, roundness, .. } => vec![vector, sides, roundness],
            Self::ColorMix { a, b, factor, .. } => vec![a, b, factor],
        }
    }
}

fn parallel<T: Send>(n: usize, operation: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    if n >= 512 { (0..n).into_par_iter().map(operation).collect() }
    else { (0..n).map(operation).collect() }
}

impl FieldEval<'_> {
    pub(super) fn texture(&mut self, texture: &Texture) -> Result<Data> {
        let count = self.geo.domain_size(self.domain);
        Ok(match texture {
            Texture::Wave { vector, params, mode, color } => {
                let vector = self.eval(vector)?;
                let vector = vectors(&vector)?;
                let values = params.iter().map(|value| self.eval(value)).collect::<Result<Vec<_>>>()?;
                let params = values.iter().map(|v| floats(v)).collect::<Result<Vec<_>>>()?;
                let [wave, bands, rings, profile] = *mode;
                let at = |i| gn_textures::eval_wave(vector[i], params[0][i], params[1][i], params[2][i], params[3][i], params[4][i], params[5][i], wave, bands, rings, profile);
                if *color { Data::Vector(parallel(count, |i| [at(i); 3])) }
                else { Data::Float(parallel(count, at)) }
            }
            Texture::Voronoi { vector, params, default, output } => {
                let vector = self.eval(vector)?;
                let vector = vectors(&vector)?;
                let values = params.iter().map(|value| self.eval(value)).collect::<Result<Vec<_>>>()?;
                let params = values.iter().map(|v| floats(v)).collect::<Result<Vec<_>>>()?;
                let neighbors = if default.feature == 2 { 5usize } else { 3 };
                self.hold(count.saturating_mul(neighbors.pow(default.dim as u32)))?;
                let at = |i: usize| {
                    let [x,y,z] = vector[i];
                    let w = params[0][i];
                    let p = if default.dim == 1 { [w, 0., 0., 0.] } else { [x,y,z,w] };
                    gn_textures::eval_voronoi(p, params[1][i], params[2][i], params[3][i], params[4][i], gn_textures::VoronoiParams {
                        smoothness: params[5][i], exponent: params[6][i], randomness: params[7][i], ..*default
                    })
                };
                match output {
                    VoronoiOutput::Color => Data::Vector(parallel(count, |i| { let [r,g,b,_] = at(i).color; [r,g,b] })),
                    VoronoiOutput::Position => Data::Vector(parallel(count, |i| { let [x,y,z,_] = at(i).position; [x,y,z] })),
                    VoronoiOutput::Distance => Data::Float(parallel(count, |i| at(i).distance)),
                    VoronoiOutput::Radius => Data::Float(parallel(count, |i| at(i).radius)),
                    VoronoiOutput::W => Data::Float(parallel(count, |i| at(i).position[if default.dim == 1 { 0 } else { 3 }])),
                }
            }
            Texture::Gabor { vector, params: [scale, frequency, anisotropy, orientation], three, output } => {
                self.hold(count.saturating_mul(if *three { 216 } else { 72 }))?;
                let (vector, scale, frequency, anisotropy, orientation) = (
                    self.eval(vector)?, self.eval(scale)?, self.eval(frequency)?, self.eval(anisotropy)?, self.eval(orientation)?,
                );
                let (vector, scale, frequency, anisotropy) = (vectors(&vector)?, floats(&scale)?, floats(&frequency)?, floats(&anisotropy)?);
                if *three {
                    let direction = vectors(&orientation)?;
                    Data::Float(parallel(count, |i| gabor::noise_3d(
                        Vec3::from_array(vector[i]) * scale[i], frequency[i], anisotropy[i],
                        Vec3::from_array(direction[i]), *output,
                    )))
                } else {
                    let angle = floats(&orientation)?;
                    Data::Float(parallel(count, |i| gabor::noise_2d(
                        glam::Vec2::new(vector[i][0], vector[i][1]) * scale[i],
                        frequency[i], anisotropy[i], angle[i], *output,
                    )))
                }
            }
            Texture::Radial { vector, sides, roundness, normalize, output } => {
                let (vector, sides) = (self.eval(vector)?, self.eval(sides)?);
                let (vector, sides) = (vectors(&vector)?, floats(&sides)?);
                if matches!(output, radial::Output::Id) {
                    Data::Float(parallel(count, |i| radial::id(vector[i], sides[i])))
                } else {
                    let roundness = self.eval(roundness)?;
                    let roundness = floats(&roundness)?;
                    let at = |i| radial::evaluate(vector[i], sides[i], roundness[i], *normalize);
                    match output {
                        radial::Output::Coordinates => Data::Vector(parallel(count, |i| { let [x, y, ..] = at(i); [x, y, 0.] })),
                        radial::Output::Width => Data::Float(parallel(count, |i| at(i)[2])),
                        radial::Output::Rotation => Data::Float(parallel(count, |i| at(i)[3])),
                        radial::Output::Id => unreachable!(),
                    }
                }
            }
            Texture::ColorMix { a, b, factor, blend, clamp_factor, clamp_result } => {
                let a = self.eval(a)?;
                let b = self.eval(b)?;
                let factor = self.eval(factor)?;
                let (a,b,factor) = (vectors(&a)?,vectors(&b)?,floats(&factor)?);
                Data::Vector(parallel(count, |i| {
                    let [ar,ag,ab] = a[i];
                    let [br,bg,bb] = b[i];
                    let [r,g,b,_] = gn_textures::mix_color(*blend, factor[i], [ar,ag,ab,1.0], [br,bg,bb,1.0], *clamp_factor, *clamp_result);
                    [r,g,b]
                }))
            }
        })
    }
}

impl Interp<'_, '_> {
    pub(super) fn procedural_texture(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let scalar = |this: &mut Self, name: &str, default: f32| {
            if node.input(name).is_some() { this.field(frame, index, &[name]) }
            else { Ok(Rc::new(Field::Const(Scalar::Float(default)))) }
        };
        let texture = match node.idname.as_str() {
            "ShaderNodeTexWave" => {
                let raw = |name| self.storage_int(node, "NodeTexWave", name).map(|v| v as i32);
                let mode = [raw("wave_type")?, raw("bands_direction")?, raw("rings_direction")?, raw("wave_profile")?];
                Texture::Wave { vector: self.field_or(frame,index,"Vector",Field::Position)?, mode, color: named(out,"Color"),
                    params: [scalar(self,"Scale",5.)?, scalar(self,"Distortion",0.)?, scalar(self,"Detail",2.)?,
                             scalar(self,"Detail Scale",1.)?, scalar(self,"Detail Roughness",0.5)?, scalar(self,"Phase Offset",0.)?] }
            }
            "ShaderNodeTexVoronoi" => {
                let raw = |name| self.storage_int(node, "NodeTexVoronoi", name).map(|v| v as i32);
                let dim = raw("dimensions")?.clamp(1,4) as usize;
                let default = gn_textures::VoronoiParams { dim, feature: raw("feature")?, metric: raw("distance")?, normalize: raw("normalize")? != 0,
                    exponent: 0.5, smoothness: 1.0, randomness: 1.0 };
                let output = if named(out,"Color") { VoronoiOutput::Color }
                    else if named(out,"Position") { VoronoiOutput::Position }
                    else if named(out,"W") { VoronoiOutput::W }
                    else if named(out,"Radius") { VoronoiOutput::Radius }
                    else { VoronoiOutput::Distance };
                Texture::Voronoi {
                    vector: if dim == 1 { Rc::new(Field::Const(Scalar::Vector([0.;3]))) } else { self.field_or(frame,index,"Vector",Field::Position)? },
                    default, output,
                    params: [scalar(self,"W",0.)?, scalar(self,"Scale",5.)?, scalar(self,"Detail",0.)?,
                             scalar(self,"Roughness",0.5)?, scalar(self,"Lacunarity",2.)?, scalar(self,"Smoothness",1.)?,
                             scalar(self,"Exponent",0.5)?, scalar(self,"Randomness",1.)?],
                }
            }
            "ShaderNodeTexGabor" => {
                let three = self.storage_int(node, "NodeTexGabor", "type")? == 1;
                let output = if named(out, "Phase") { gabor::Output::Phase }
                    else if named(out, "Intensity") { gabor::Output::Intensity }
                    else { gabor::Output::Value };
                let orientation = if three {
                    self.field(frame, index, &["Orientation 3D"])?
                } else {
                    scalar(self, "Orientation 2D", std::f32::consts::FRAC_PI_4)?
                };
                Texture::Gabor {
                    vector: self.field_or(frame, index, "Vector", Field::Position)?,
                    params: [scalar(self, "Scale", 5.)?, scalar(self, "Frequency", 2.)?,
                             scalar(self, "Anisotropy", 1.)?, orientation],
                    three, output,
                }
            }
            "ShaderNodeRadialTiling" => Texture::Radial {
                vector: self.field(frame, index, &["Vector"])?,
                sides: scalar(self, "Sides", 5.)?,
                roundness: scalar(self, "Roundness", 0.)?,
                normalize: self.storage_int(node, "NodeRadialTiling", "normalize")? != 0,
                output: if named(out, "Segment Coordinates") { radial::Output::Coordinates }
                    else if named(out, "Segment ID") { radial::Output::Id }
                    else if named(out, "Segment Width") { radial::Output::Width }
                    else { radial::Output::Rotation },
            },
            _ => unreachable!("procedural texture dispatch"),
        };
        let colored = matches!(texture, Texture::Wave { color: true, .. } | Texture::Voronoi { output: VoronoiOutput::Color, .. });
        let texture = Field::Texture(texture);
        Ok(Value::Field(Rc::new(if colored { Field::Color(Rc::new(texture), Rc::new(Field::Const(Scalar::Float(1.0)))) } else { texture })))
    }

    pub(super) fn color_mix_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let ty = "NodeShaderMix";
        let blend = self.storage_int(node,ty,"blend_type")? as i32;
        let clamp_factor = self.storage_int(node,ty,"clamp_factor")? != 0;
        let clamp_result = self.storage_int(node,ty,"clamp_result")? != 0;
        let factor = self.field(frame,index,&["Factor_Float","Factor"])?;
        let input = |this: &mut Self, id| {
            let socket = find_input(node,&[id])?;
            match this.input(frame,index,socket)? {
                Value::Color([r,g,b,a]) => Ok((Rc::new(Field::Const(Scalar::Vector([r,g,b]))), Rc::new(Field::Const(Scalar::Float(a))))),
                Value::Field(field) => match &*field {
                    Field::Color(rgb, alpha) => Ok((rgb.clone(), alpha.clone())),
                    _ => Ok((field, Rc::new(Field::Const(Scalar::Float(1.0))))),
                },
                _ => bail!("expected a color"),
            }
        };
        let (a, alpha) = input(self, "A_Color")?;
        let (b, alpha_b) = input(self, "B_Color")?;
        let alpha = if blend == 0 {
            Rc::new(Field::Mix {
                kind: Kind::Float, factor: factor.clone(), a: alpha, b: alpha_b,
                clamp_factor, clamp_result: false,
            })
        } else { alpha };
        let alpha = if clamp_result {
            Rc::new(Field::Clamp(false, [alpha, Rc::new(Field::Const(Scalar::Float(0.0))), Rc::new(Field::Const(Scalar::Float(1.0)))]))
        } else { alpha };
        let rgb = Rc::new(Field::Texture(Texture::ColorMix { a, b, factor, blend, clamp_factor, clamp_result }));
        Ok(Value::Field(Rc::new(Field::Color(rgb,alpha))))
    }
}
