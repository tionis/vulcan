//! Golden tests for `vulcan_core::interchange_props` against the
//! worldbuilding spec repository's interchange fixture (see
//! `tests/fixtures/wb_interchange/SOURCE.md`).

use std::fs;
use std::path::{Path, PathBuf};
use vulcan_core::interchange_props::{
    frontmatter_to_props, props_hash, props_to_frontmatter, InterchangeContext, InterchangeError,
    PropObject,
};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wb_interchange")
}

fn context() -> InterchangeContext {
    InterchangeContext::from_json(
        &fs::read_to_string(fixture_root().join("context.json")).expect("context.json"),
    )
    .expect("context.json parses")
}

fn cases() -> Vec<PathBuf> {
    let mut cases = fs::read_dir(fixture_root().join("cases"))
        .expect("cases directory")
        .map(|entry| entry.expect("case entry").path())
        .collect::<Vec<_>>();
    cases.sort();
    assert!(
        cases.len() >= 10,
        "expected the fixture's cases, found {cases:?}"
    );
    cases
}

fn read(case: &Path, file: &str) -> String {
    fs::read_to_string(case.join(file))
        .unwrap_or_else(|error| panic!("{}/{file}: {error}", case.display()))
}

#[test]
fn frontmatter_to_props_matches_props_json_and_hash() {
    let context = context();
    for case in cases() {
        if case.join("error.json").exists() {
            continue;
        }
        let props = frontmatter_to_props(&read(&case, "note.yaml"), &context)
            .unwrap_or_else(|error| panic!("{}: {error}", case.display()));
        assert_eq!(
            format!("{}\n", props.to_json_pretty()),
            read(&case, "props.json"),
            "{}: props.json",
            case.display()
        );
        assert_eq!(
            format!("{}\n", props_hash(&props)),
            read(&case, "props_hash.txt"),
            "{}: props_hash.txt",
            case.display()
        );
    }
}

#[test]
fn props_to_frontmatter_matches_canonical_yaml() {
    let context = context();
    for case in cases() {
        if case.join("error.json").exists() {
            continue;
        }
        // From props as rpg-engine sends them, not from our own conversion.
        let props: PropObject = serde_json::from_str(&read(&case, "props.json"))
            .unwrap_or_else(|error| panic!("{}: {error}", case.display()));
        assert_eq!(
            props_to_frontmatter(&props, &context)
                .unwrap_or_else(|error| panic!("{}: {error}", case.display())),
            read(&case, "canonical.yaml"),
            "{}: canonical.yaml",
            case.display()
        );
    }
}

#[test]
fn canonical_frontmatter_round_trips_to_the_same_props() {
    // IX-7: after a round trip the frontmatter is identical in canonical
    // layout, and converting it again gives the same props and hash.
    let context = context();
    for case in cases() {
        if case.join("error.json").exists() {
            continue;
        }
        let canonical = read(&case, "canonical.yaml");
        let props = frontmatter_to_props(&canonical, &context)
            .unwrap_or_else(|error| panic!("{}: {error}", case.display()));
        assert_eq!(
            format!("{}\n", props_hash(&props)),
            read(&case, "props_hash.txt"),
            "{}: hash after round trip",
            case.display()
        );
        assert_eq!(
            props_to_frontmatter(&props, &context).expect("frontmatter"),
            canonical,
            "{}: canonical layout is a fixed point",
            case.display()
        );
    }
}

#[test]
fn refusals_match_error_json() {
    let context = context();
    let mut checked = 0;
    for case in cases() {
        if !case.join("error.json").exists() {
            continue;
        }
        let expected: serde_json::Value =
            serde_json::from_str(&read(&case, "error.json")).expect("error.json parses");
        let error = frontmatter_to_props(&read(&case, "note.yaml"), &context)
            .expect_err("the note must be refused");
        assert_eq!(error.code(), expected["error"], "{}", case.display());
        let (InterchangeError::ProtoKey { keys }
        | InterchangeError::IntegerKey { keys }
        | InterchangeError::MixedReference { keys }) = error
        else {
            panic!("{}: unexpected error {error}", case.display());
        };
        assert_eq!(
            serde_json::json!(keys),
            expected["keys"],
            "{}",
            case.display()
        );
        checked += 1;
    }
    assert!(checked >= 4, "the fixture has refusal cases");
}

#[test]
fn deep_frontmatter_is_refused_before_anything_walks_it() {
    let context = context();
    let yaml = |levels: usize| {
        // `levels` maps, the outermost the frontmatter mapping.
        let mut text = String::from("type: npc\n");
        for level in 1..levels {
            text.push_str(&"  ".repeat(level - 1));
            text.push_str("a:\n");
        }
        text.push_str(&"  ".repeat(levels - 1));
        text.push_str("leaf: 1\n");
        text
    };
    assert!(frontmatter_to_props(&yaml(32), &context).is_ok());
    let error = frontmatter_to_props(&yaml(33), &context).expect_err("too deep");
    assert_eq!(error.code(), "props.tooDeep");
}

#[test]
fn props_with_a_mixed_reference_are_not_written_back() {
    let context = context();
    let props: vulcan_core::interchange_props::PropObject =
        serde_json::from_str(r#"{"type":"npc","target":{"$note":"Visible","secret":"hidden"}}"#)
            .expect("props");
    let error = props_to_frontmatter(&props, &context).expect_err("mixed");
    assert_eq!(error.code(), "props.mixedReference");
}
