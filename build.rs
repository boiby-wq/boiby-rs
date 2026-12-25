// Embeds the icon + version and assets
use std::env;
use std::fs;
use std::path::PathBuf;

const NAMES: [&str; 9] = [
    "meow", "meow2", "meow3", "meow4", "meow5", "meow6", "meow7", "meow8", "meow9",
];
const EXTENSIONS: [&str; 4] = ["mp3", "wav", "ogg", "flac"];

fn main() {
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    embed_sounds();

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        let icon_path = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("assets/icon.ico")
            .to_string_lossy()
            .into_owned();
        res.set_icon(&icon_path)
            .set("ProductName", "Boiby")
            .set("FileDescription", "Boiby");
        res.compile().expect("failed to compile Windows resources");
    }
}

fn embed_sounds() {
    let assets = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let mut found: [Option<PathBuf>; NAMES.len()] = Default::default();

    if let Ok(entries) = fs::read_dir(&assets) {
        for entry in entries.flatten() {
            let path = entry.path();
            let (Some(stem), Some(ext)) = (path.file_stem(), path.extension()) else {
                continue;
            };
            let stem = stem.to_string_lossy().to_lowercase();
            let ext = ext.to_string_lossy().to_lowercase();
            if !path.is_file() || !EXTENSIONS.contains(&ext.as_str()) {
                continue;
            }
            if let Some(i) = NAMES.iter().position(|n| *n == stem) {
                found[i].get_or_insert(path);
            }
        }
    }

    let mut src = format!("pub static EMBEDDED: [Option<&[u8]>; {}] = [\n", NAMES.len());
    for path in &found {
        match path {
            Some(p) => src.push_str(&format!(
                "    Some(include_bytes!({:?})),\n",
                p.to_string_lossy()
            )),
            None => src.push_str("    None,\n"),
        }
    }
    src.push_str("];\n");
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("embedded_sounds.rs"),
        src,
    )
    .unwrap();
}
