use super::{extract::Quads, field::Field, integer::Grid};
use glam::DVec3;
use std::{fs::OpenOptions, io::{self, BufWriter, Write}, time::Instant};

pub(super) struct Trace {
    out: BufWriter<std::fs::File>,
    start: Instant,
}

impl Trace {
    pub(super) fn start(variable: &str) -> Option<Self> {
        let path = std::env::var_os(variable)?;
        let file = OpenOptions::new().create(true).append(true).open(path).ok()?;
        Some(Self { out: BufWriter::new(file), start: Instant::now() })
    }

    pub(super) fn fields(&mut self, name: &str, scale: f64, triangles: &[[usize; 3]],
        positions: &[DVec3], normals: &[DVec3], orientations: &[DVec3], origins: &[DVec3],
    ) -> io::Result<()> {
        let elapsed = self.start.elapsed().as_secs_f64();
        writeln!(self.out, "stage\t{name}\t{elapsed}")?;
        writeln!(self.out, "scale\t{scale}")?;
        for (i, [a, b, c]) in triangles.iter().enumerate() {
            writeln!(self.out, "F\t{i}\t{a}\t{b}\t{c}")?;
        }
        for (label, values) in [("V", positions), ("N", normals), ("Q", orientations), ("O", origins)] {
            for (i, &DVec3 { x, y, z }) in values.iter().enumerate() {
                writeln!(self.out, "{label}\t{i}\t{x}\t{y}\t{z}")?;
            }
        }
        Ok(())
    }

    pub(super) fn voxel(&mut self, name: &str, points: &[[f32; 3]], quads: &[[usize; 4]]) -> io::Result<()> {
        let elapsed = self.start.elapsed().as_secs_f64();
        writeln!(self.out, "stage\t{name}\t{elapsed}")?;
        for (i, [x, y, z]) in points.iter().enumerate() {
            writeln!(self.out, "P\t{i}\t{x}\t{y}\t{z}")?;
        }
        for (i, [a, b, c, d]) in quads.iter().enumerate() {
            writeln!(self.out, "D\t{i}\t{a}\t{b}\t{c}\t{d}")?;
        }
        Ok(())
    }

    pub(super) fn stage(&mut self, name: &str, field: &Field, grid: &Grid, quads: Option<&Quads>) -> io::Result<()> {
        self.fields(name, field.scale, &field.triangles, &field.p, &field.n, &field.q, &field.o)?;
        for (i, ([a, b], d)) in grid.ends.iter().zip(&grid.delta).enumerate() {
            writeln!(self.out, "E\t{i}\t{a}\t{b}\t{}\t{}", d.x, d.y)?;
        }
        for (i, ([a, b, c], [x, y, z])) in grid.ids.iter().zip(&grid.angle).enumerate() {
            writeln!(self.out, "R\t{i}\t{a}\t{x}\t{b}\t{y}\t{c}\t{z}")?;
        }
        if let Some(quads) = quads {
            for (i, &DVec3 { x, y, z }) in quads.positions.iter().enumerate() {
                writeln!(self.out, "P\t{i}\t{x}\t{y}\t{z}")?;
            }
            for (i, [a, b, c, d]) in quads.faces.iter().enumerate() {
                writeln!(self.out, "D\t{i}\t{a}\t{b}\t{c}\t{d}")?;
            }
        }
        Ok(())
    }
}
