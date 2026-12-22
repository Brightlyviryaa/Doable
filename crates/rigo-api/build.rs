//! Lists the files of the templates, which become part of the program.

use std::{env, error::Error, fs, path::Path};

const TEMPLATES: &str = "../../services/api/templates";

fn add(folder: &Path, root: &Path, list: &mut Vec<String>) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            add(&path, root, list)?;
        } else {
            list.push(format!("({:?}, include_str!({path:?})),\n", path.strip_prefix(root)?));
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed={TEMPLATES}");
    println!("cargo::rerun-if-changed=build.rs");
    let root = fs::canonicalize(TEMPLATES)?;
    let mut list = Vec::new();
    add(&root, &root, &mut list)?;
    list.sort();
    fs::write(Path::new(&env::var("OUT_DIR")?).join("templates.rs"), format!("&[\n{}]", list.concat()))?;
    Ok(())
}
