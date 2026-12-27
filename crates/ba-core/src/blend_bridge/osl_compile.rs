use std::{io::Write, process::{Command, Stdio}};

const MAGIC: &[u8; 8] = b"BAOSC001";

pub(crate) enum Input<'a> {
    Source(&'a str),
    Bytecode(&'a str),
    Module,
}

#[derive(Clone, Copy)]
pub(crate) enum DefaultValue<'a> {
    None,
    Int(i32),
    Float(f32),
    Triple([f32; 3]),
    String(&'a str),
}

pub(crate) struct Parameter<'a> {
    pub kind: u32,
    pub output: bool,
    pub name: &'a str,
    pub label: &'a str,
    pub widget: &'a str,
    pub default: DefaultValue<'a>,
}

pub(crate) struct Compilation(Vec<u8>);

pub(crate) struct Reply<'a> {
    pub messages: &'a str,
    pub bytecode: &'a str,
    pub parameters: Vec<Parameter<'a>>,
}

fn write_text(mut to: impl Write, value: &str) -> std::io::Result<()> {
    let len = u32::try_from(value.len()).map_err(std::io::Error::other)?;
    to.write_all(&len.to_le_bytes())?;
    to.write_all(value.as_bytes())
}

pub(crate) fn compile(filename: &str, input: Input<'_>) -> Result<Compilation, String> {
    let worker = crate::cycles_live::discover_worker(&[])
        .map_err(|e| format!("OSL compilation requires an installed ba-cycles-worker: {e}"))?;
    let (kind, code) = match input {
        Input::Source(code) => (0u32, code),
        Input::Bytecode(code) => (1, code),
        Input::Module => (2, ""),
    };
    let mut child = Command::new(worker).arg("--osl-compile")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|e| format!("starting the Cycles OSL compiler: {e}"))?;
    let written = (|| -> std::io::Result<()> {
        let mut stdin = child.stdin.take().expect("configured piped worker input");
        stdin.write_all(MAGIC)?;
        stdin.write_all(&kind.to_le_bytes())?;
        write_text(&mut stdin, filename)?;
        write_text(&mut stdin, code)
    })();
    let output = child.wait_with_output().map_err(|e| format!("waiting for the Cycles OSL compiler: {e}"))?;
    if !output.status.success() || !output.stdout.starts_with(MAGIC) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ba-cycles-worker lacks a working --osl-compile capability (BAOSC001): {}", stderr.trim()));
    }
    written.map_err(|e| format!("sending OSL source to Cycles: {e}"))?;
    Ok(Compilation(output.stdout))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], String> {
        let (value, tail) = self.0.split_at_checked(count).ok_or("truncated Cycles OSL compiler response")?;
        self.0 = tail;
        Ok(value)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn text(&mut self) -> Result<&'a str, String> {
        let count = self.u32()? as usize;
        std::str::from_utf8(self.take(count)?).map_err(|e| format!("invalid text from Cycles OSL compiler: {e}"))
    }
}

impl Compilation {
    pub(crate) fn reply(&self) -> Result<Reply<'_>, String> {
        let mut r = Reader(&self.0[MAGIC.len()..]);
        let ok = r.u32()? != 0;
        let messages = r.text()?;
        if !ok {
            return Err(if messages.is_empty() { "OSL script compilation failed".into() } else { messages.into() });
        }
        let bytecode = r.text()?;
        let count = r.u32()?;
        let mut parameters = Vec::new();
        for _ in 0..count {
            let kind = r.u32()?;
            let output = r.u32()? != 0;
            let name = r.text()?;
            let label = r.text()?;
            let widget = r.text()?;
            let default = if r.u32()? == 0 { DefaultValue::None } else { match kind {
                2..=5 => DefaultValue::Triple([r.f32()?, r.f32()?, r.f32()?]),
                6 => DefaultValue::Int(r.u32()? as i32),
                7 => DefaultValue::Float(r.f32()?),
                8 => DefaultValue::String(r.text()?),
                _ => return Err("invalid default type from the Cycles OSL compiler".into()),
            }};
            parameters.push(Parameter { kind, output, name, label, widget, default });
        }
        if !r.0.is_empty() {
            return Err("unexpected data after the Cycles OSL compiler response".into());
        }
        Ok(Reply { messages, bytecode, parameters })
    }
}
