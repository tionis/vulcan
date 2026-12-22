//! The spec repository's shared rule-layer conformance set
//! (`tests/conformance`, see `tests/fixtures/wb_conformance/SOURCE.md`):
//! every note's diagnostics, as a multiset of (code, severity, at), equal
//! `expect.yaml` exactly.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use vulcan_core::mdbase::{load_mdbase_collection, load_mdbase_records, load_mdbase_type_registry};
use vulcan_core::worldbuilding::check::{check, WbCheckInput, WbPack};

const MDBASE_YAML: &str =
    "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n";

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn files(root: &Path, at: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(root.join(at)).expect("read dir") {
        let entry = entry.expect("entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if at.is_empty() {
            name.clone()
        } else {
            format!("{at}/{name}")
        };
        if entry.file_type().expect("file type").is_dir() {
            files(root, &relative, out);
        } else {
            out.push(relative);
        }
    }
}

fn line(code: &str, severity: &str, at: &str) -> String {
    if at.is_empty() {
        format!("{code} {severity}")
    } else {
        format!("{code} {severity} at {at}")
    }
}

#[test]
fn the_rule_layer_matches_the_conformance_set() {
    let fixture = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/wb_conformance"
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(&fixture.join("pack").join(folder), &root.join(folder));
    }
    copy_tree(&fixture.join("notes"), root);
    let mut listing = Vec::new();
    files(&fixture.join("notes"), "", &mut listing);
    listing.sort();
    fs::write(root.join("mdbase.yaml"), MDBASE_YAML).expect("mdbase.yaml");
    let collection = load_mdbase_collection(root)
        .expect("collection")
        .expect("mdbase.yaml");
    let types = load_mdbase_type_registry(&collection).expect("types");
    let records = load_mdbase_records(&collection, &types, false).expect("records");
    let pack = WbPack::load(root).expect("pack");
    let diagnostics = check(&WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root,
        files: &listing,
    });

    let expect: BTreeMap<String, Vec<BTreeMap<String, String>>> = yaml_serde::from_str(
        &fs::read_to_string(fixture.join("expect.yaml")).expect("expect.yaml"),
    )
    .expect("expect.yaml parses");
    let mut got: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for diagnostic in &diagnostics {
        let severity = serde_json::to_value(diagnostic.severity).expect("severity");
        got.entry(diagnostic.path.clone()).or_default().push(line(
            &diagnostic.code,
            severity.as_str().unwrap_or_default(),
            &diagnostic.at,
        ));
    }
    let mut problems = Vec::new();
    for file in listing.iter().filter(|file| {
        Path::new(file)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    }) {
        let Some(wanted) = expect.get(file) else {
            problems.push(format!("{file}: no entry in expect.yaml"));
            continue;
        };
        let mut missing: Vec<String> = wanted
            .iter()
            .map(|entry| {
                line(
                    &entry["code"],
                    &entry["severity"],
                    entry.get("at").map_or("", String::as_str),
                )
            })
            .collect();
        for have in got.remove(file).unwrap_or_default() {
            if let Some(index) = missing.iter().position(|want| *want == have) {
                missing.remove(index);
            } else {
                problems.push(format!("{file}: unexpected {have}"));
            }
        }
        problems.extend(
            missing
                .into_iter()
                .map(|want| format!("{file}: missing {want}")),
        );
    }
    for file in got.keys() {
        problems.push(format!("{file}: diagnostics for a file outside the set"));
    }
    assert!(
        problems.is_empty(),
        "{} mismatches:\n{}",
        problems.len(),
        problems.join("\n")
    );
}
