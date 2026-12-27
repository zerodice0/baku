//! The layer as USD text.
use super::layer::{Attribute, Layer, Prim, Property, Value};
use std::io::{self, Write};

fn quote(out: &mut impl Write, text: &str) -> io::Result<()> {
    out.write_all(b"\"")?;
    for c in text.chars() {
        match c {
            '"' => out.write_all(b"\\\"")?,
            '\\' => out.write_all(b"\\\\")?,
            '\n' => out.write_all(b"\\n")?,
            '\r' => out.write_all(b"\\r")?,
            '\t' => out.write_all(b"\\t")?,
            c => write!(out, "{c}")?,
        }
    }
    out.write_all(b"\"")
}

fn row<W: Write, T: std::fmt::Display>(out: &mut W, values: &[T]) -> io::Result<()> {
    out.write_all(b"(")?;
    for (i, v) in values.iter().enumerate() {
        if i != 0 {
            out.write_all(b", ")?;
        }
        write!(out, "{v}")?;
    }
    out.write_all(b")")
}

fn list<W: Write, T>(out: &mut W, values: impl IntoIterator<Item = T>, mut item: impl FnMut(&mut W, T) -> io::Result<()>) -> io::Result<()> {
    out.write_all(b"[")?;
    for (i, v) in values.into_iter().enumerate() {
        if i != 0 {
            out.write_all(b", ")?;
        }
        item(out, v)?;
    }
    out.write_all(b"]")
}

fn matrix(out: &mut impl Write, m: &[f64; 16]) -> io::Result<()> {
    out.write_all(b"( ")?;
    for (i, r) in m.chunks_exact(4).enumerate() {
        if i != 0 {
            out.write_all(b", ")?;
        }
        row(out, r)?;
    }
    out.write_all(b" )")
}

fn value(out: &mut impl Write, v: &Value<'_>) -> io::Result<()> {
    match v {
        Value::Bool(v) => write!(out, "{}", u8::from(*v)),
        Value::Int(v) => write!(out, "{v}"),
        Value::Float(v) => write!(out, "{v}"),
        Value::Double(v) => write!(out, "{v}"),
        Value::Token(v) | Value::String(v) => quote(out, v),
        Value::Asset(v) => write!(out, "@{v}@"),
        Value::Float2(v) => row(out, v),
        Value::Float3(v) => row(out, v),
        Value::Float4(v) => row(out, v),
        Value::Double2(v) => row(out, v),
        Value::Double3(v) => row(out, v),
        Value::Double4(v) => row(out, v),
        Value::Int2(v) => row(out, v),
        Value::Int3(v) => row(out, v),
        Value::Int4(v) => row(out, v),
        Value::Quatf(v) => row(out, v),
        Value::Matrix(m) => matrix(out, m),
        Value::Bools(v) => list(out, v.iter(), |o, &b| write!(o, "{}", u8::from(b))),
        Value::Ints(v) => list(out, v.iter(), |o, x| write!(o, "{x}")),
        Value::Int64s(v) => list(out, v.iter(), |o, x| write!(o, "{x}")),
        Value::Floats(v) => list(out, v.iter(), |o, x| write!(o, "{x}")),
        Value::Doubles(v) => list(out, v.iter(), |o, x| write!(o, "{x}")),
        Value::Float2s(v) => list(out, v.iter(), |o, x| row(o, x)),
        Value::Float3s(v) => list(out, v.iter(), |o, x| row(o, x)),
        Value::Float4s(v) => list(out, v.iter(), |o, x| row(o, x)),
        Value::Quatfs(v) => list(out, v.iter(), |o, x| row(o, x)),
        Value::Half3s(v) => list(out, v.iter(), |o, x| row(o, x)),
        Value::Matrices(v) => list(out, v.iter(), |o, m| matrix(o, m)),
        Value::Tokens(v) | Value::Strings(v) => list(out, v.iter(), |o, s| quote(o, s)),
    }
}

fn indent(out: &mut impl Write, depth: usize) -> io::Result<()> {
    for _ in 0..depth {
        out.write_all(b"    ")?;
    }
    Ok(())
}

fn attribute(out: &mut impl Write, depth: usize, name: &str, a: &Attribute<'_>) -> io::Result<()> {
    let head = |out: &mut dyn Write| -> io::Result<()> {
        if a.custom {
            out.write_all(b"custom ")?;
        }
        if a.uniform {
            out.write_all(b"uniform ")?;
        }
        write!(out, "{} {name}", a.type_name)
    };
    let metadata = |out: &mut dyn Write| -> io::Result<()> {
        if a.interpolation.is_none() && a.element_size.is_none() && a.color_space.is_none() {
            return Ok(());
        }
        out.write_all(b" (")?;
        if let Some(space) = a.color_space {
            write!(out, "\ncolorSpace = \"{space}\"")?;
        }
        if let Some(size) = a.element_size {
            write!(out, "\nelementSize = {size}")?;
        }
        if let Some(mode) = a.interpolation {
            write!(out, "\ninterpolation = \"{mode}\"")?;
        }
        out.write_all(b"\n)")
    };
    if let Some(v) = &a.value {
        indent(out, depth)?;
        head(out)?;
        out.write_all(b" = ")?;
        value(out, v)?;
        metadata(out)?;
        out.write_all(b"\n")?;
    } else if a.samples.is_empty() && a.connect.is_none() {
        indent(out, depth)?;
        head(out)?;
        metadata(out)?;
        out.write_all(b"\n")?;
    }
    if !a.samples.is_empty() {
        indent(out, depth)?;
        head(out)?;
        out.write_all(b".timeSamples = {\n")?;
        for (time, v) in &a.samples {
            indent(out, depth + 1)?;
            write!(out, "{time}: ")?;
            value(out, v)?;
            out.write_all(b",\n")?;
        }
        indent(out, depth)?;
        out.write_all(b"}\n")?;
    }
    if let Some(source) = &a.connect {
        indent(out, depth)?;
        head(out)?;
        writeln!(out, ".connect = <{source}>")?;
    }
    Ok(())
}

fn prim(out: &mut impl Write, depth: usize, p: &Prim<'_>) -> io::Result<()> {
    out.write_all(b"\n")?;
    indent(out, depth)?;
    out.write_all(b"def ")?;
    if !p.type_name.is_empty() {
        write!(out, "{} ", p.type_name)?;
    }
    quote(out, &p.name)?;
    if p.active.is_some()
        || p.instanceable
        || !p.apis.is_empty()
        || !p.references.is_empty()
        || p.generated
        || p.display_name.is_some()
    {
        out.write_all(b" (\n")?;
        if let Some(name) = &p.display_name {
            indent(out, depth + 1)?;
            out.write_all(b"displayName = ")?;
            quote(out, name)?;
            out.write_all(b"\n")?;
        }
        if let Some(active) = p.active {
            indent(out, depth + 1)?;
            writeln!(out, "active = {active}")?;
        }
        if !p.apis.is_empty() {
            indent(out, depth + 1)?;
            out.write_all(b"prepend apiSchemas = ")?;
            list(out, p.apis.iter(), |o, a| quote(o, a))?;
            out.write_all(b"\n")?;
        }
        if p.generated {
            indent(out, depth + 1)?;
            out.write_all(b"customData = { dictionary Blender = { bool generated = 1 } }\n")?;
        }
        if p.instanceable {
            indent(out, depth + 1)?;
            out.write_all(b"instanceable = true\n")?;
        }
        if !p.references.is_empty() {
            indent(out, depth + 1)?;
            out.write_all(b"prepend references = ")?;
            list(out, p.references.iter(), |o, t| write!(o, "<{t}>"))?;
            out.write_all(b"\n")?;
        }
        indent(out, depth)?;
        out.write_all(b")")?;
    }
    out.write_all(b"\n")?;
    indent(out, depth)?;
    out.write_all(b"{\n")?;
    for (name, property) in &p.props {
        match property {
            Property::Attribute(a) => attribute(out, depth + 1, name, a)?,
            Property::Relationship { targets, prepend } => {
                indent(out, depth + 1)?;
                if *prepend {
                    out.write_all(b"prepend ")?;
                }
                write!(out, "rel {name} = ")?;
                if let [target] = targets.as_slice() {
                    write!(out, "<{target}>")?;
                } else {
                    list(out, targets.iter(), |o, t| write!(o, "<{t}>"))?;
                }
                out.write_all(b"\n")?;
            }
        }
    }
    for child in &p.children {
        prim(out, depth + 1, child)?;
    }
    indent(out, depth)?;
    out.write_all(b"}\n")
}

pub(in super::super) fn write(layer: &Layer<'_>, out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"#usda 1.0\n(\n")?;
    if !layer.default_prim.is_empty() {
        out.write_all(b"    defaultPrim = ")?;
        quote(out, &layer.default_prim)?;
        out.write_all(b"\n")?;
    }
    if !layer.documentation.is_empty() {
        out.write_all(b"    doc = ")?;
        quote(out, &layer.documentation)?;
        out.write_all(b"\n")?;
    }
    if let Some((_, start, end)) = layer.timing {
        writeln!(out, "    startTimeCode = {start}\n    endTimeCode = {end}")?;
    }
    writeln!(out, "    metersPerUnit = {}", layer.meters_per_unit)?;
    if let Some((rate, ..)) = layer.timing {
        writeln!(out, "    timeCodesPerSecond = {rate}\n    framesPerSecond = {rate}")?;
    }
    writeln!(out, "    upAxis = \"{}\"\n)", layer.up_axis)?;
    for p in &layer.prims {
        prim(out, 0, p)?;
    }
    Ok(())
}
