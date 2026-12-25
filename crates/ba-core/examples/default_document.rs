use std::io::{self, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    io::stdout().write_all(&ba_core::dom::ResetSpec::default().encode()?)?;
    Ok(())
}
