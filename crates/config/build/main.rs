mod check;
mod emit;
mod schema;
#[path = "../src/values.rs"]
mod values;

use std::path::PathBuf;
use std::{env, fs, process};

const SETTINGS_VARIABLE: &str = "CRABBY_SETTINGS";
const GUIDES_VARIABLE: &str = "CRABBY_TRASH_GUIDES";
const DEFAULT_SETTINGS: &str = "../../settings.toml";
const GENERATED_FILE: &str = "settings.rs";

fn main() {
    println!("cargo::rerun-if-env-changed={SETTINGS_VARIABLE}");
    println!("cargo::rerun-if-env-changed={GUIDES_VARIABLE}");
    let guides = env::var_os(GUIDES_VARIABLE).map(PathBuf::from);
    let path = env::var_os(SETTINGS_VARIABLE)
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_directory().join(DEFAULT_SETTINGS));
    println!("cargo::rerun-if-changed={}", path.display());

    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| fail(&[format!("cannot read {}: {error}", path.display())]));
    let settings: schema::Settings = toml::from_str(&text)
        .unwrap_or_else(|error| fail(&[format!("{}: {error}", path.display())]));

    let problems = check::check(&settings, guides.as_deref());
    if !problems.is_empty() {
        fail(&problems);
    }

    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(output.join(GENERATED_FILE), emit::emit(&settings))
        .unwrap_or_else(|error| fail(&[format!("cannot write the settings: {error}")]));
}

fn manifest_directory() -> PathBuf {
    PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"))
}

fn fail(problems: &[String]) -> ! {
    for problem in problems {
        eprintln!("invalid build setting: {problem}");
    }
    process::exit(1)
}
