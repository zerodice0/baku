//! Streaming evaluation of a native rig. Static mesh, shape and skin buffers
//! are uploaded once. Only palettes and shape coefficients change per sample.
use crate::{Armature, Buf, DeformProgram, Engine, Mat4, Mesh, Result, Topology, ensure};
use ba_anim::rig::{Frame, Rig, Skin};
use ba_scene_graph::MeshArray;

pub struct AnimatedRig {
    rig: Rig,
    programs: Vec<DeformProgram>,
    /// For skins whose weights follow their shape keys: the geometry the
    /// program was prepared from and the weights it holds.
    shaped: Vec<Option<(Mesh, Weights)>>,
    engine: Engine,
}

type Weights = ba_blend::mesh::DeformWeights;

fn prepare_program(engine: &Engine, rig: &Rig, skin: &Skin, mesh: &Mesh, weights: Weights) -> Result<DeformProgram> {
    let armature = Armature {
        bones: vec![Mat4::IDENTITY; rig.palette_rest().len()],
        weights,
        dual_quaternion: skin.dual_quaternion,
    };
    let mut program = armature.prepare_deform_masked(engine, mesh, &skin.deltas, skin.mask.as_ref())?;
    program.bind_rest(rig.palette_rest().iter().copied());
    Ok(program)
}

impl AnimatedRig {
    pub fn prepare(engine: &Engine, rig: Rig) -> Result<Self> {
        Self::prepare_meshes(engine, rig, false)
    }

    /// CPU coordinate samples for a consumer that owns polygon topology and shading normals.
    pub fn prepare_positions(engine: &Engine, rig: Rig) -> Result<Self> {
        ensure!(!engine.is_gpu(), "position-only rig requires CPU");
        Self::prepare_meshes(engine, rig, true)
    }

    fn prepare_meshes(engine: &Engine, mut rig: Rig, positions_only: bool) -> Result<Self> {
        let mut programs = Vec::with_capacity(rig.skins().len());
        let mut shaped = Vec::with_capacity(rig.skins().len());
        for index in 0..rig.skins().len() {
            let weights = if positions_only {
                rig.take_position_skin_weights(index)
            } else {
                rig.skins()[index].weights.clone()
            };
            let skin = &rig.skins()[index];
            let mesh = if positions_only {
                ensure!(skin.basis.iter().all(|p| p.is_finite()), "non-finite skin basis");
                Mesh::subdivision_cage(
                    engine, Buf::from_cpu(skin.basis.iter().map(|p| p.extend(1.)).collect()),
                    Topology::default(), Buf::from_cpu(Vec::new()), Buf::from_cpu(Vec::new()),
                )?
            } else {
                let topology = Topology {
                    indices: skin.indices.clone(),
                    face_offsets: skin.face_offsets.clone(),
                };
                Mesh::new(engine, &skin.basis, topology, &[])?
            };
            let held = rig.weights_follow_shapes(index).then(|| weights.clone());
            programs.push(prepare_program(engine, &rig, skin, &mesh, weights)?);
            shaped.push(held.map(|held| (mesh, held)));
        }
        if positions_only {
            rig.release_position_skin_inputs();
        }
        Ok(Self {
            rig,
            programs,
            shaped,
            engine: engine.clone(),
        })
    }

    pub fn rig(&self) -> &Rig {
        &self.rig
    }

    /// The prepared programs contain no saved-pose metadata.
    pub fn rig_mut(&mut self) -> &mut Rig {
        &mut self.rig
    }

    /// Position ranges changed by the last skin sample.
    pub fn changed_positions(&self, skin: usize) -> Option<&[std::ops::Range<usize>]> {
        self.programs.get(skin)?.changed_positions()
    }

    /// Enqueue evaluation. Output buffers are reused on the next call; consume
    /// them on the same queue before submitting the next sample.
    pub fn evaluate(&mut self, time: f32) -> Result<(Frame, Vec<Mesh>)> {
        self.deform(self.rig.evaluate(time)?)
    }

    /// Evaluate a sampled pose with this player's resident skin streams.
    pub fn deform(&mut self, frame: Frame) -> Result<(Frame, Vec<Mesh>)> {
        self.sample(frame, |program, engine, palette, coefficients, pre, post| {
            program.run_in_space(engine, palette, coefficients, pre, post).cloned()
        })
    }

    /// Write packed Float3 coordinates directly on the CPU. The caller owns topology and normals.
    pub fn deform_positions(&mut self, frame: Frame) -> Result<(Frame, Vec<MeshArray<[f32; 3]>>)> {
        self.sample(frame, |program, engine, palette, coefficients, pre, post| {
            program.run_positions_in_space(engine, palette, coefficients, pre, post).cloned()
        })
    }

    fn sample<T>(
        &mut self, frame: Frame,
        mut run: impl FnMut(&mut DeformProgram, &Engine, &[Mat4], &[f32], Mat4, Mat4) -> Result<T>,
    ) -> Result<(Frame, Vec<T>)> {
        let mut samples = Vec::with_capacity(self.programs.len());
        for (index, ((program, skin), shaped)) in
            self.programs.iter_mut().zip(&frame.skins).zip(&mut self.shaped).enumerate()
        {
            if let Some((mesh, held)) = shaped
                && let Some(weights) = self.rig.shaped_weights(index, &skin.coefficients)?
                && weights != *held
            {
                let source = &self.rig.skins()[index];
                *program = prepare_program(&self.engine, &self.rig, source, mesh, weights.clone())?;
                *held = weights;
            }
            samples.push(run(program, &self.engine, &skin.palette, &skin.coefficients, skin.to_armature, skin.to_mesh)?);
        }
        Ok((frame, samples))
    }
}
