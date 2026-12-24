//! Lists the files of the web interface so they can be compiled into the
//! binary. Building without them is allowed, because the server and its tests
//! do not need the interface. Text is compressed, for people far away from
//! their server.

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use flate2::{Compression, write::GzEncoder};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=web/dist");

    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("web/dist");
    let mut files = Vec::new();
    if root.is_dir() {
        collect(&root, &mut files)?;
    }
    let mut entries: Vec<(String, PathBuf)> = files
        .into_iter()
        .map(|file| {
            let name = file
                .strip_prefix(&root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            (name, file)
        })
        .collect();
    entries.sort();

    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut list = String::new();
    for (number, (name, file)) in entries.iter().enumerate() {
        let compressed = [".js", ".css", ".svg"]
            .iter()
            .any(|end| name.ends_with(end));
        let mut file = file.clone();
        if compressed {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
            encoder.write_all(&fs::read(&file)?)?;
            file = out.join(format!("{number}.gz"));
            fs::write(&file, encoder.finish()?)?;
        }
        list += &format!("    ({name:?}, {compressed}, include_bytes!({file:?})),\n");
    }
    fs::write(
        out.join("assets.rs"),
        format!("static ASSETS: &[(&str, bool, &[u8])] = &[\n{list}];\n"),
    )
}

fn collect(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else {
            files.push(path);
        }
    }
    Ok(())
}
