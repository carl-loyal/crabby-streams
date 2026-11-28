use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

const OPENAPI_VARIABLE: &str = "CRABBY_JELLYFIN_OPENAPI";
const WEB_VARIABLE: &str = "CRABBY_JELLYFIN_WEB";
const GZIP_SUFFIX: &str = ".gz";
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const METHODS: [&str; 5] = ["get", "post", "delete", "head", "put"];

fn required(variable: &str) -> PathBuf {
    println!("cargo::rerun-if-env-changed={variable}");
    let path = std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("set {variable}; the Nix build and the Nix shell set it"));
    println!("cargo::rerun-if-changed={}", path.display());
    path
}

const MAX_DEPTH: usize = 4;
const EMPTY_GUID: &str = "00000000000000000000000000000000";
const EMPTY_DATE: &str = "0001-01-01T00:00:00.0000000Z";

fn reference(value: &Value) -> Option<&str> {
    value
        .get("$ref")
        .or_else(|| value.get("allOf")?.get(0)?.get("$ref"))
        .and_then(Value::as_str)?
        .strip_prefix("#/components/schemas/")
}

fn empty(document: &Value, value: &Value, seen: &mut Vec<String>) -> Value {
    if let Some(default) = value.get("default").filter(|_| value.get("enum").is_some()) {
        return default.clone();
    }
    if let Some(first) = value.get("enum").and_then(|values| values.get(0)) {
        return first.clone();
    }
    if let Some(name) = reference(value) {
        if seen.iter().any(|known| known == name) || seen.len() >= MAX_DEPTH {
            return Value::Null;
        }
        let target = &document["components"]["schemas"][name];
        seen.push(name.to_owned());
        let filled = empty(document, target, seen);
        seen.pop();
        return filled;
    }
    let nullable = value["nullable"].as_bool().unwrap_or(false);
    match (value["type"].as_str(), value["format"].as_str()) {
        (Some("array"), _) => Value::Array(Vec::new()),
        (Some("object") | None, _) => Value::Object(
            value["properties"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, property)| (name.clone(), empty(document, property, seen)))
                .collect(),
        ),
        _ if nullable => Value::Null,
        (Some("string"), Some("uuid")) => Value::from(EMPTY_GUID),
        (Some("string"), Some("date-time")) => Value::from(EMPTY_DATE),
        (Some("string"), _) => Value::from(""),
        (Some("boolean"), _) => Value::Bool(false),
        (Some("integer" | "number"), _) => Value::from(0),
        (Some(other), _) => panic!("the OpenAPI document has a value of the type {other}"),
    }
}

fn kind(document: &Value, operation: &Value) -> String {
    let no_content = "Kind::NoContent".to_owned();
    let Some(responses) = operation["responses"].as_object() else {
        return no_content;
    };
    let Some((_, success)) = responses.iter().find(|(code, _)| code.starts_with('2')) else {
        return no_content;
    };
    let Some((media, content)) = success["content"]
        .as_object()
        .and_then(|map| map.iter().next())
    else {
        return no_content;
    };
    if !media.contains("json") {
        return "Kind::File".to_owned();
    }
    let body = empty(document, &content["schema"], &mut Vec::new());
    format!("Kind::Json({:?})", body.to_string())
}

fn route(template: &str) -> String {
    let mut segments = Vec::new();
    for (index, segment) in template.split('/').enumerate() {
        segments.push(match segment.find('{') {
            None => segment.to_owned(),
            Some(start) => format!("{}{{s{index}}}", &segment[..start]),
        });
    }
    segments.join("/")
}

fn endpoints(path: &Path) -> String {
    let text = std::fs::read_to_string(path).expect("read the OpenAPI document");
    let document: Value = serde_json::from_str(&text).expect("parse the OpenAPI document");
    let version = document["info"]["version"]
        .as_str()
        .expect("the OpenAPI document has a version");
    let mut table = BTreeMap::new();
    for (template, item) in document["paths"]
        .as_object()
        .expect("the OpenAPI document has paths")
    {
        for method in METHODS {
            if let Some(operation) = item.get(method) {
                table.insert(
                    (route(template), method.to_ascii_uppercase()),
                    kind(&document, operation),
                );
            }
        }
    }
    let mut output = format!("pub const API_VERSION: &str = {version:?};\n");
    output.push_str("pub const ENDPOINTS: &[(&str, &str, Kind)] = &[\n");
    for ((path, method), kind) in table {
        writeln!(output, "    ({path:?}, {method:?}, {kind}),").expect("write to a string");
    }
    output.push_str("];\n");
    output
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("eot") => "application/vnd.ms-fontobject",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("mp3") => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |state, byte| {
        (state ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

fn collect(root: &Path, directory: &Path, files: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .expect("read the Jellyfin Web directory")
        .map(|entry| entry.expect("read a directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect(root, &path, files);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("a file in the root")
                .to_str()
                .expect("a file name in UTF-8")
                .to_owned();
            files.push((relative, path));
        }
    }
}

fn web(root: &Path) -> String {
    let mut files = Vec::new();
    collect(root, root, &mut files);
    let mut entries: Vec<_> = files
        .into_iter()
        .map(
            |(relative, path)| match relative.strip_suffix(GZIP_SUFFIX) {
                Some(name) => (name.to_owned(), true, path),
                None => (relative, false, path),
            },
        )
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    assert!(
        entries.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "Jellyfin Web has a file both with and without compression"
    );
    assert!(
        entries.iter().any(|(name, ..)| name == "index.html"),
        "Jellyfin Web has no index.html"
    );
    let mut output = String::from("pub const FILES: &[File] = &[\n");
    for (name, gzip, path) in entries {
        let bytes = std::fs::read(&path).expect("read a Jellyfin Web file");
        writeln!(
            output,
            "    File {{ name: {name:?}, kind: {:?}, gzip: {gzip}, tag: \"\\\"{:016x}\\\"\", bytes: include_bytes!({:?}) }},",
            content_type(&name),
            fingerprint(&bytes),
            path.display().to_string(),
        )
        .expect("write to a string");
    }
    output.push_str("];\n");
    output
}

fn main() {
    let output = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let openapi = required(OPENAPI_VARIABLE);
    std::fs::write(output.join("endpoints.rs"), endpoints(&openapi)).expect("write endpoints.rs");
    let web_root = required(WEB_VARIABLE);
    std::fs::write(output.join("web.rs"), web(&web_root)).expect("write web.rs");
}
