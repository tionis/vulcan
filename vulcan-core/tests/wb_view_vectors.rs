//! The spec repository's `view` vectors (`fixtures/vectors/view.json`, see
//! `tests/fixtures/wb_vectors/SOURCE.md`): the ops for one note over a whole
//! collection under a view, and the closure an op reads (C62–C64).
//!
//! The cases' notes are keyed by name; each becomes `<name>.md` in a
//! collection with the type pack of `tests/fixtures/wb_pack`.

use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use vulcan_core::interchange_props::{props_to_frontmatter, InterchangeContext, PropObject};
use vulcan_core::mdbase::{load_mdbase_collection, load_mdbase_records, load_mdbase_type_registry};
use vulcan_core::worldbuilding::check::{
    wb_closure, wb_view_answer, WbCheckInput, WbPack, WbView, WbViewOp,
};
use vulcan_core::worldbuilding::explain::Query;
use vulcan_core::worldbuilding::overlay::Audience;

const MDBASE_YAML: &str =
    "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n";

fn manifest() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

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

/// Answers over a collection of `notes` (name → frontmatter, `$note`
/// dropped).
fn with_collection<T>(
    notes: &Map<String, Value>,
    keep: impl Fn(&str) -> bool,
    run: impl FnOnce(&WbCheckInput<'_>) -> T,
) -> T {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(
            &manifest().join("tests/fixtures/wb_pack").join(folder),
            &root.join(folder),
        );
    }
    let mut listing = Vec::new();
    for (name, note) in notes.iter().filter(|(name, _)| keep(name)) {
        let mut frontmatter = note.as_object().expect("note").clone();
        frontmatter.remove("$note");
        // A JSON object is a YAML mapping, and keeps its key order.
        let text = format!(
            "---\n{}\n---\n",
            serde_json::to_string(&Value::Object(frontmatter)).expect("json")
        );
        let path = format!("v/{name}.md");
        fs::create_dir_all(root.join("v")).expect("dir");
        fs::write(root.join(&path), text).expect("write");
        listing.push(path);
    }
    fs::write(root.join("mdbase.yaml"), MDBASE_YAML).expect("mdbase.yaml");
    let collection = load_mdbase_collection(root)
        .expect("collection")
        .expect("mdbase.yaml");
    let types = load_mdbase_type_registry(&collection).expect("types");
    let records = load_mdbase_records(&collection, &types, false).expect("records");
    let pack = WbPack::load(root).expect("pack");
    run(&WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root,
        files: &listing,
    })
}

fn view_of(case: &Value) -> WbView {
    let view = &case["view"];
    WbView {
        audience: serde_json::from_value(view["audience"].clone()).expect("audience"),
        readable: view["readable"].as_array().map(|names| {
            names
                .iter()
                .map(|name| name.as_str().expect("name").to_string())
                .collect()
        }),
    }
}

fn op_of(case: &Value, op: &str) -> WbViewOp {
    let at = || serde_json::from_value(case["at"].clone()).expect("at");
    match op {
        "assemble" => WbViewOp::Assemble,
        "position" => WbViewOp::Position {
            at: at(),
            branch: case["branch"].as_str().map(str::to_string),
            frame: case["frame"].as_str().map(str::to_string),
        },
        "shape" => WbViewOp::Shape {
            at: at(),
            branch: case["branch"].as_str().map(str::to_string),
            frame: case["frame"].as_str().expect("frame").to_string(),
        },
        "valueAt" => WbViewOp::ValueAt {
            at: at(),
            field: case["field"].as_str().expect("field").to_string(),
            branch: case["branch"].as_str().map(str::to_string),
        },
        "explain" => {
            let query = &case["query"];
            WbViewOp::Explain(Query {
                op: query["op"].as_str().expect("op").to_string(),
                at: serde_json::from_value(query["at"].clone()).expect("at"),
                field: query["field"].as_str().map(str::to_string),
                branch: query["branch"].as_str().map(str::to_string),
                frame: query["frame"].as_str().map(str::to_string),
            })
        }
        other => panic!("unknown op {other}"),
    }
}

/// Equal JSON, numbers compared as binary64 and field order ignored.
fn same(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && b.iter()
                    .all(|(key, b)| a.get(key).is_some_and(|a| same(a, b)))
        }
        (a, b) => a == b,
    }
}

/// Runs `cases` over `notes`; the failures, one text each.
fn run_cases(notes: &Map<String, Value>, cases: &[Value]) -> Vec<String> {
    let mut failures = Vec::new();
    let mut fail = |name: &str, what: &str, actual: &Value, expected: &Value| {
        failures.push(format!(
            "{name} ({what}):\n  got      {actual}\n  expected {expected}"
        ));
    };
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let subject = case["subject"].as_str().expect("subject");
        let view = view_of(case);
        let op = case["op"].as_str().expect("op");
        if op != "closure" {
            let op = op_of(case, op);
            let actual = with_collection(
                notes,
                |_| true,
                |input| wb_view_answer(input, subject, &view, &op),
            );
            if !same(&actual, &case["expect"]) {
                fail(name, "answer", &actual, &case["expect"]);
            }
            continue;
        }
        let op = op_of(case, case["of"].as_str().expect("of"));
        let expected_answer = &case["answer"];
        let (closure, whole) = with_collection(
            notes,
            |_| true,
            |input| {
                (
                    wb_closure(input, subject, &view, &op),
                    wb_view_answer(input, subject, &view, &op),
                )
            },
        );
        let closure_value = Value::from(closure.clone());
        if !same(&closure_value, &case["expect"]) {
            fail(name, "closure", &closure_value, &case["expect"]);
        }
        if !same(&whole, expected_answer) {
            fail(name, "answer over the collection", &whole, expected_answer);
        }
        if !closure.is_empty() {
            let reached: BTreeSet<&str> = closure.iter().map(String::as_str).collect();
            let alone = with_collection(
                notes,
                |note| reached.contains(note),
                |input| wb_view_answer(input, subject, &view, &op),
            );
            if !same(&alone, expected_answer) {
                fail(
                    name,
                    "answer over the closure alone",
                    &alone,
                    expected_answer,
                );
            }
        }
        if let Some(readable) = &view.readable {
            let projection = WbView {
                audience: view.audience,
                readable: None,
            };
            let projected = with_collection(
                notes,
                |note| readable.contains(note),
                |input| wb_view_answer(input, subject, &projection, &op),
            );
            if !same(&projected, expected_answer) {
                fail(
                    name,
                    "answer over the projection",
                    &projected,
                    expected_answer,
                );
            }
        }
    }
    failures
}

#[test]
fn view_vectors() {
    let file: Value = serde_json::from_str(
        &fs::read_to_string(manifest().join("tests/fixtures/wb_vectors/view.json"))
            .expect("view vectors"),
    )
    .expect("json");
    let notes = file["notes"].as_object().expect("notes");
    let cases = file["cases"].as_array().expect("cases");
    let failures = run_cases(notes, cases);
    let _ = Audience::Gm;
    assert!(
        failures.is_empty(),
        "{} of {} view cases failed:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

/// `notes` in an interchange form (`{"$id"}` references) as the frontmatter
/// Vulcan writes for them, through [`props_to_frontmatter`].
fn from_interchange(notes: &Map<String, Value>, ids: &Map<String, Value>) -> Map<String, Value> {
    let mut context = InterchangeContext::new();
    for (name, id) in ids {
        context.add_note(name.clone(), id.as_str().expect("id"));
    }
    notes
        .iter()
        .map(|(name, note)| {
            let mut props = note.as_object().expect("note").clone();
            props.remove("$note");
            let props: PropObject = serde_json::from_value(Value::Object(props)).expect("props");
            let yaml = props_to_frontmatter(&props, &context).expect("frontmatter");
            let frontmatter: Value = yaml_serde::from_str(&yaml).expect("yaml");
            (name.clone(), frontmatter)
        })
        .collect()
}

#[test]
fn reference_form_vectors() {
    // The view ops over one collection written in each reference form
    // (refs.json): every form answers as bare names do.
    let file: Value = serde_json::from_str(
        &fs::read_to_string(manifest().join("tests/fixtures/wb_vectors/refs.json"))
            .expect("refs vectors"),
    )
    .expect("json");
    let ids = file["ids"].as_object().expect("ids");
    let cases = file["cases"].as_array().expect("cases");
    let mut failures = Vec::new();
    for (form, notes) in file["forms"].as_object().expect("forms") {
        let notes = notes.as_object().expect("notes");
        let notes = if form.starts_with("interchange") {
            from_interchange(notes, ids)
        } else {
            notes.clone()
        };
        let of_form: Vec<Value> = cases
            .iter()
            .filter(|case| case["form"] == form.as_str())
            .cloned()
            .collect();
        assert!(!of_form.is_empty(), "no cases for {form}");
        failures.extend(run_cases(&notes, &of_form));
    }
    assert!(
        failures.is_empty(),
        "{} of {} reference-form cases failed:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}
