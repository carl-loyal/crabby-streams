mod check;
mod emit;
mod schema;
#[path = "../src/values.rs"]
mod values;

use std::path::{Path, PathBuf};
use std::{env, fs, process};

const SETTINGS_VARIABLE: &str = "CRABBY_SETTINGS";
const GUIDES_VARIABLE: &str = "CRABBY_TRASH_GUIDES";
const DEFAULT_SETTINGS: &str = "../../settings.toml";
const GENERATED_FILE: &str = "settings.rs";
const CERTIFICATE_BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const CERTIFICATE_END: &str = "-----END CERTIFICATE-----";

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

    let mut problems = check::check(&settings, guides.as_deref());
    let base = path.parent().unwrap_or(Path::new("."));
    let roots = extra_roots(&settings.tls.extra_roots, base, &mut problems);
    if !problems.is_empty() {
        fail(&problems);
    }

    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    fs::write(output.join(GENERATED_FILE), emit::emit(&settings, &roots))
        .unwrap_or_else(|error| fail(&[format!("cannot write the settings: {error}")]));
}

fn extra_roots(entries: &[String], base: &Path, problems: &mut Vec<String>) -> Vec<String> {
    let mut roots = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = base.join(entry);
        println!("cargo::rerun-if-changed={}", path.display());
        match fs::read_to_string(&path).map(|text| certificates(&text)) {
            Ok(Some(found)) => roots.extend(found),
            Ok(None) => problems.push(format!(
                "tls.extra-roots: {} has no valid PEM certificate",
                path.display()
            )),
            Err(error) => problems.push(format!(
                "tls.extra-roots: cannot read {}: {error}",
                path.display()
            )),
        }
    }
    roots
}

fn certificates(text: &str) -> Option<Vec<String>> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(CERTIFICATE_BEGIN) {
        let block = &rest[start..];
        let end = block.find(CERTIFICATE_END)? + CERTIFICATE_END.len();
        let body = &block[CERTIFICATE_BEGIN.len()..end - CERTIFICATE_END.len()];
        let encoded = body.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character.is_ascii_whitespace()
                || matches!(character, '+' | '/' | '=')
        });
        if !encoded || body.trim().is_empty() {
            return None;
        }
        found.push(format!("{}\n", &block[..end]));
        rest = &block[end..];
    }
    (!found.is_empty()).then_some(found)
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
