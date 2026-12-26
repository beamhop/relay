//! Embeds the admin panel (`ui/dist`), compressed ahead of time.
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

fn walk(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { walk(&p, out) } else { out.push(p) }
    }
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("ui/dist");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed=ui/dist");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();
    let mut code = String::from("pub static FILES: &[(&str, bool, &[u8])] = &[\n");
    for (i, f) in files.iter().enumerate() {
        println!("cargo:rerun-if-changed={}", f.display());
        let raw = std::fs::read(f).unwrap();
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&raw).unwrap();
        let z = z.finish().unwrap();
        let smaller = z.len() + 64 < raw.len();
        let to = out.join(format!("ui{i}"));
        std::fs::write(&to, if smaller { z } else { raw }).unwrap();
        let name = f.strip_prefix(&root).unwrap().to_str().unwrap().replace('\\', "/");
        writeln!(code, "({name:?}, {smaller}, include_bytes!({:?})),", to).unwrap();
    }
    code.push_str("];\n");
    std::fs::write(out.join("ui.rs"), code).unwrap();
}
