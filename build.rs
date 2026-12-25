//! Resursele aplicației și traducerile din `data/po`, puse direct în program.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::path::Path;

#[allow(dead_code)] // testele au nevoie de mai mult
#[path = "src/po.rs"]
mod po;

fn main() {
    glib_build_tools::compile_resources(&["data"], "data/rimimail.gresource.xml", "rimimail.gresource");
    println!("cargo:rerun-if-changed=data/po");
    println!("cargo:rerun-if-changed=src/po.rs");
    println!("cargo:rerun-if-changed=build.rs");
    let folder = std::env::var_os("OUT_DIR").expect("cargo spune unde se scrie");
    std::fs::write(Path::new(&folder).join("catalogues.rs"), catalogues()).expect("traducerile nu s-au putut scrie");
}

/// Cheile sunt cele din `en.po`, în ordine; fiecare limbă are traducerile în aceeași ordine.
fn catalogues() -> String {
    let mut languages = BTreeMap::new();
    for file in std::fs::read_dir("data/po").expect("data/po lipsește") {
        let path = file.expect("data/po nu se poate citi").path();
        if path.extension().is_some_and(|e| e == "po") {
            println!("cargo:rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let entries = po::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let code = path.file_stem().and_then(|s| s.to_str()).expect("nume de limbă").to_owned();
            languages.insert(code, entries);
        }
    }
    let english = languages.get("en").expect("en.po lipsește");
    let mut keys: Vec<String> = english.iter().filter(|e| !e.id.is_empty()).map(po::Entry::key).collect();
    keys.sort_unstable();
    keys.dedup();
    let mut out = format!("static KEYS: Pack = {};\nstatic PACKS: &[(&str, Pack)] = &[\n", pack(keys.iter().map(String::as_str)));
    for (code, entries) in &languages {
        // Ce nu e tradus sigur rămâne gol, iar programul arată engleza.
        let done: HashMap<String, String> = entries.iter().filter(|e| e.done()).map(|e| (e.key(), e.forms.join("\0"))).collect();
        let texts = keys.iter().map(|key| done.get(key).map_or("", String::as_str));
        writeln!(out, "    ({code:?}, {}),", pack(texts)).expect("scriere în memorie");
    }
    out + "];\n"
}

fn pack<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    let mut all = String::new();
    let ends: Vec<usize> = texts
        .map(|text| {
            all.push_str(text);
            all.len()
        })
        .collect();
    format!("Pack {{ text: {all:?}, ends: &{ends:?} }}")
}
