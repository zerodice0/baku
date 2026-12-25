use std::{env, fs, ops::Range, path::PathBuf};

// The existing Blender generators emit JSON. Index their fixed object keys and leave
// validation and decoding of the individual declarations to serde in the consumer.
fn object(source: &str, range: Range<usize>) -> Vec<(&str, Range<usize>)> {
    let bytes = source.as_bytes();
    let mut pos = range.start;
    let mut fields = Vec::new();
    let whitespace = |pos: &mut usize| {
        while bytes[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
    };
    whitespace(&mut pos);
    assert_eq!(bytes[pos], b'{');
    pos += 1;
    loop {
        whitespace(&mut pos);
        if bytes[pos] == b'}' {
            break;
        }
        assert_eq!(bytes[pos], b'"');
        let start = pos + 1;
        pos = start + source[start..range.end].find('"').expect("generated RNA key");
        let key = &source[start..pos];
        assert!(!key.contains('\\'), "generated RNA key must not be escaped");
        pos += 1;
        whitespace(&mut pos);
        assert_eq!(bytes[pos], b':');
        pos += 1;
        whitespace(&mut pos);
        let start = pos;
        let mut depth = 0usize;
        let mut quoted = false;
        while pos < range.end {
            match (quoted, bytes[pos]) {
                (true, b'\\') => pos += 1,
                (_, b'"') => quoted = !quoted,
                (false, b',' | b'}') if depth == 0 => break,
                (false, b'{' | b'[') => depth += 1,
                (false, b'}' | b']') => depth -= 1,
                _ => {}
            }
            pos += 1;
        }
        fields.push((key, start..pos));
        if bytes[pos] == b'}' {
            break;
        }
        assert_eq!(bytes[pos], b',');
        pos += 1;
    }
    fields.sort_unstable_by_key(|(name, _)| *name);
    assert!(fields.windows(2).all(|pair| pair[0].0 != pair[1].0));
    fields
}

fn rows(out: &mut String, rows: Vec<(&str, Range<usize>)>) {
    use std::fmt::Write;
    for (name, span) in rows {
        writeln!(out, "    Row::new({name:?}, {}, {}),", span.start, span.end).unwrap();
    }
}

fn input(path: &str) -> String {
    println!("cargo:rerun-if-changed={path}");
    fs::read_to_string(path).unwrap()
}

fn main() {
    const SRC: &str = "vendor/curve_fit_nd";
    println!("cargo:rerun-if-changed={SRC}");
    let mut fitter = cc::Build::new();
    fitter
        .include(SRC)
        .warnings(false)
        .define("NDEBUG", None)
        .flag_if_supported("-std=gnu99");
    for name in ["curve_fit_corners_detect", "curve_fit_cubic", "curve_fit_cubic_refit", "generic_heap"] {
        fitter.file(format!("{SRC}/intern/{name}.c"));
    }
    fitter.compile("ba_grease_pencil_curve_fit");

    write_rna_index();
}

fn write_rna_index() {
    use std::fmt::Write;
    let properties = input("src/dom/nested/rna53.json");
    let nodes = input("src/dom/nested/node_rna53.json");
    let mut out = String::new();
    let properties = object(&properties, 0..properties.len());
    writeln!(out, "static TABLE: [Row<Properties>; {}] = [", properties.len()).unwrap();
    rows(&mut out, properties);
    out.push_str("];\n");
    let trees = object(&nodes, 0..nodes.len());
    for (i, (_, span)) in trees.iter().enumerate() {
        let rows_in_tree = object(&nodes, span.clone());
        writeln!(out, "static TREE_{i}: [Row<NodeSchema>; {}] = [", rows_in_tree.len()).unwrap();
        rows(&mut out, rows_in_tree);
        out.push_str("];\n");
    }
    out.push_str("static NODES: &[(&str, &[Row<NodeSchema>])] = &[\n");
    for (i, (name, _)) in trees.iter().enumerate() {
        writeln!(out, "    ({name:?}, &TREE_{i}),").unwrap();
    }
    out.push_str("];\n");
    let dest = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(dest.join("generated_rna_index.rs"), out).unwrap();
}
