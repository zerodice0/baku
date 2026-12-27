use rayon::prelude::*;

use super::{Evaluated, Kernel, Step, point};
use super::pixels::{Data, Pixel, ValueType, rgb_map};

#[derive(Clone, Copy)]
enum Operand {
    Input(usize),
    Register(usize),
}

struct Instruction {
    step: usize,
    args: Vec<Operand>,
}

pub(super) struct Group {
    code: Vec<Instruction>,
    pub inputs: Vec<usize>,
}

pub(super) struct Schedule {
    pub groups: Vec<Option<Group>>,
    pub absorbed: Vec<bool>,
}

impl Schedule {
    pub fn compile(steps: &[Step], uses: &[usize], checkpoint: Option<usize>) -> Self {
        let mut groups: Vec<_> = (0..steps.len()).map(|_| None).collect();
        let mut absorbed = vec![false; steps.len()];
        let fusible = |i: usize| match &steps[i] {
            Step::Cast(..) => true,
            Step::Node { kind: Kernel::Point(op), .. } => op.can_fuse(),
            _ => false,
        };
        for (end, &uses_here) in uses.iter().enumerate().rev() {
            if uses_here == 0 || absorbed[end] || !fusible(end) { continue; }
            let mut members = vec![end];
            let mut n = 0;
            while let Some(&i) = members.get(n) {
                for &input in steps[i].dependencies() {
                    if Some(input) != checkpoint && uses[input] == 1 && fusible(input) {
                        absorbed[input] = true;
                        members.push(input);
                    }
                }
                n += 1;
            }
            if members.len() == 1 { continue; }
            members.sort_unstable();
            let mut inputs = Vec::new();
            let code = members.iter().map(|&step| {
                let args = steps[step].dependencies().iter().map(|&i| match members.binary_search(&i) {
                    Ok(register) => Operand::Register(register),
                    Err(_) => {
                        let input = inputs.len();
                        inputs.push(i);
                        Operand::Input(input)
                    }
                }).collect();
                Instruction { step, args }
            }).collect();
            groups[end] = Some(Group { code, inputs });
        }
        Self { groups, absorbed }
    }
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Constant(Pixel),
    Plane(&'a [Pixel]),
    Register(usize),
}

enum Operation<'a> {
    Point(&'a point::Op, point::Uniforms<'a>),
    Exposure(f32),
    Cast(ValueType, ValueType),
}

struct TileInstruction<'a> {
    op: Operation<'a>,
    args: Vec<Source<'a>>,
    raster: bool,
}

fn pixel(code: &[TileInstruction<'_>], registers: &mut [Pixel], index: usize) -> Pixel {
    for (i, instruction) in code.iter().enumerate() {
        let get = |j: usize| match instruction.args[j] {
            Source::Constant(p) => p,
            Source::Plane(p) => p[index],
            Source::Register(r) => registers[r],
        };
        registers[i] = match &instruction.op {
            Operation::Point(op, uniforms) => op.eval_pixel(instruction.args.len(), uniforms, &get),
            Operation::Exposure(gain) => rgb_map(get(0), |v| v * gain),
            Operation::Cast(from, to) => from.convert(*to, get(0)),
        };
    }
    registers[code.len() - 1]
}

const TILE: usize = 2048;

fn apply_exposures(output: &mut [Pixel], gains: &[f32]) {
    for &gain in gains {
        for [r, g, b, _] in &mut *output {
            *r *= gain;
            *g *= gain;
            *b *= gain;
        }
    }
}

impl Group {
    fn exposure_chain(&self, steps: &[Step], inputs: &[Data<'_>]) -> Option<(usize, Vec<f32>)> {
        let Operand::Input(source) = *self.code.first()?.args.first()? else { return None; };
        inputs[source].plane()?;
        let gain = |(i, instruction): (usize, &Instruction)| {
            if !matches!(&steps[instruction.step], Step::Node { kind: Kernel::Point(point::Op::Exposure), .. })
                || i != 0 && !matches!(instruction.args[0], Operand::Register(j) if j + 1 == i)
            {
                return None;
            }
            let Operand::Input(constant) = instruction.args[1] else { return None; };
            Some(inputs[constant].constant("Exposure").ok()?[0].exp2())
        };
        let gains = self.code.iter().enumerate().map(gain).collect::<Option<Vec<_>>>()?;
        Some((source, gains))
    }

    pub fn apply<'a>(&self, steps: &[Step], mut inputs: Vec<Data<'a>>) -> Evaluated<'a> {
        let mut domain = None;
        for data in &inputs {
            match data {
                Data::Constant(_) => (),
                Data::Transformed(..) => return self.separate(steps, inputs),
                Data::Owned(shape, _) | Data::Borrowed(shape, _) => {
                    if domain.is_some_and(|d| d != *shape) { return self.separate(steps, inputs); }
                    domain = Some(*shape);
                }
            }
        }
        if let Some(shape) = domain && let Some((source, gains)) = self.exposure_chain(steps, &inputs) {
            let source = match inputs.swap_remove(source) {
                Data::Owned(shape, pixels) => match std::sync::Arc::try_unwrap(pixels) {
                    Ok(mut pixels) => {
                        if pixels.len() < 65_536 { apply_exposures(&mut pixels, &gains); }
                        else { pixels.par_chunks_mut(TILE).for_each(|tile| apply_exposures(tile, &gains)); }
                        return Ok(Data::owned(shape, pixels));
                    }
                    Err(pixels) => Data::Owned(shape, pixels),
                },
                source => source,
            };
            let (_, plane) = source.plane().expect("exposure input plane");
            let mut output = Vec::<Pixel>::with_capacity(shape.len());
            let dst = &mut output.spare_capacity_mut()[..shape.len()];
            let write = |(source, block): (&[Pixel], &mut [std::mem::MaybeUninit<Pixel>])| {
                for (&pixel, out) in source.iter().zip(block.iter_mut()) {
                    out.write(rgb_map(pixel, |v| v * gains[0]));
                }
                // This entire tile is initialized above.
                let out = unsafe { std::slice::from_raw_parts_mut(block.as_mut_ptr().cast::<Pixel>(), block.len()) };
                apply_exposures(out, &gains[1..]);
            };
            if dst.len() < 65_536 { write((plane, dst)); }
            else { plane.par_chunks(TILE).zip(dst.par_chunks_mut(TILE)).for_each(write); }
            // Every output belongs to exactly one completed tile.
            unsafe { output.set_len(shape.len()); }
            return Ok(Data::owned(shape, output));
        }
        let mut code: Vec<TileInstruction<'_>> = Vec::with_capacity(self.code.len());
        for instruction in &self.code {
            let args: Vec<_> = instruction.args.iter().map(|arg| match *arg {
                Operand::Register(r) => Source::Register(r),
                Operand::Input(i) => match &inputs[i] {
                    Data::Constant(p) => Source::Constant(*p),
                    d => Source::Plane(d.plane().expect("fused plane").1),
                },
            }).collect();
            let raster = args.iter().any(|arg| match *arg {
                Source::Constant(_) => false,
                Source::Plane(_) => true,
                Source::Register(r) => code[r].raster,
            });
            let constant = |i| match args[i] { Source::Constant(p) => Some(p), _ => None };
            let op = match &steps[instruction.step] {
                Step::Cast(_, from, to) => Operation::Cast(*from, *to),
                Step::Node { kind: Kernel::Point(point::Op::Exposure), .. } if constant(1).is_some() => {
                    Operation::Exposure(constant(1).unwrap()[0].exp2())
                }
                Step::Node { kind: Kernel::Point(op), .. } => Operation::Point(op, op.pixel_uniforms(raster, constant)),
                _ => unreachable!(),
            };
            code.push(TileInstruction { op, args, raster });
        }
        let registers = || vec![[0.; 4]; code.len()];
        let Some(shape) = domain else { return Ok(Data::Constant(pixel(&code, &mut registers(), 0))); };
        let mut output = Vec::<Pixel>::with_capacity(shape.len());
        let dst = &mut output.spare_capacity_mut()[..shape.len()];
        if dst.len() < 65_536 {
            let mut registers = registers();
            for (n, out) in dst.iter_mut().enumerate() { out.write(pixel(&code, &mut registers, n)); }
        } else {
            dst.par_chunks_mut(TILE).enumerate().for_each_init(registers, |registers, (tile, block)| {
                for (n, out) in block.iter_mut().enumerate() { out.write(pixel(&code, registers, tile * TILE + n)); }
            });
        }
        // Every output belongs to exactly one completed tile.
        unsafe { output.set_len(shape.len()) };
        Ok(Data::owned(shape, output))
    }

    fn separate<'a>(&self, steps: &[Step], inputs: Vec<Data<'a>>) -> Evaluated<'a> {
        let mut inputs: Vec<_> = inputs.into_iter().map(Some).collect();
        let mut registers: Vec<Option<Data<'a>>> = Vec::with_capacity(self.code.len());
        for instruction in &self.code {
            let mut take = |arg| match arg {
                Operand::Input(i) => inputs[i].take().expect("compiled input"),
                Operand::Register(i) => registers[i].take().expect("compiled register"),
            };
            let data = match &steps[instruction.step] {
                Step::Cast(_, from, to) => take(instruction.args[0]).map_domain(|p| from.convert(*to, p)),
                Step::Node { kind: Kernel::Point(op), label, .. } => op.apply_owned(instruction.args.iter().copied().map(take).collect())
                    .map_err(|err| format!("{label}: {err}"))?,
                _ => unreachable!(),
            };
            registers.push(Some(data));
        }
        Ok(registers.pop().flatten().expect("fused output"))
    }
}
