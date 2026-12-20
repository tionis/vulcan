//! Differential cases for the Obsidian frontmatter writer.
//!
//! `fixtures/obsidian_yaml_cases.json` holds random frontmatter-like values
//! and the output of eemeli/yaml 2.9.1 with the options Obsidian passes to
//! `stringify` (`nullStr: ""`, `lineWidth: 0`, `aliasDuplicateObjects: false`).
//! Regenerate it with `node fixtures/obsidian_yaml_cases.gen.js` after
//! `npm install yaml@2`.

use serde::Deserialize;
use vulcan_core::frontmatter_yaml;

#[derive(Deserialize)]
struct Case {
    json: String,
    yaml: String,
}

#[test]
fn matches_obsidians_yaml_stringify_on_generated_cases() {
    let cases: Vec<Case> = serde_json::from_str(include_str!("fixtures/obsidian_yaml_cases.json"))
        .expect("cases should parse");
    let mut failures = Vec::new();
    for case in &cases {
        // JSON is YAML, and yaml_serde keeps the key order of the input.
        let value: yaml_serde::Value =
            yaml_serde::from_str(&case.json).expect("case JSON should parse as YAML");
        let output = frontmatter_yaml::to_string_value(&value).expect("case should serialize");
        if output != case.yaml {
            failures.push(format!(
                "input:    {}\nexpected: {:?}\nactual:   {:?}",
                case.json, case.yaml, output
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} cases differ:\n\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n\n")
    );
}

// Raw before/after samples from Obsidian 1.16.1, recorded by the saga session
// (hub post 01MA8SERSQKQ6PG7R4AJF3ZNWD). Obsidian re-serializes the whole
// frontmatter on link rewrites and `processFrontMatter`.

const SAMPLE_A_BEFORE: &str = r#"---
type: probe
# Kommentar: bleibt dieser Kommentar nach dem Umbenennen erhalten?
top_scalar: "[[Karte A]]"
top_alias: "[[Karte A|die Karte]]"
top_path: "[[link-run/Maps/Karte A]]"
top_heading: "[[Karte A#Legende]]"
top_mdlink: "[Karte](link-run/Maps/Karte%20A.md)"
top_single_quoted: '[[Karte A]]'
list_block:
  - "[[Karte A]]"
  - "[[Ort B]]"
list_flow: ["[[Karte A]]", "[[Ort B]]"]
placements:
  - map: "[[Karte A]]"
    coords: [1, 2]
    era: ERA-60
  - map: "[[link-run/Orte/Ort B]]"
    coords: [3, 4]
relations:
  - target: "[[Ort B]]"
    kind: ally
    nested:
      deeper: "[[Karte A]]"
"dotted.key": "[[Karte A]]"
prose_mixed: "siehe [[Karte A]] im Norden"
unquoted_as_yaml: [[Karte A]]
plain_name: Karte A
id_like: ERA-60
---
Body: [[Karte A]] and [[Ort B]].
"#;

const SAMPLE_A_AFTER: &str = r#"---
type: probe
top_scalar: "[[Karte Neu]]"
top_alias: "[[Karte Neu|die Karte]]"
top_path: "[[Karte Neu]]"
top_heading: "[[Karte Neu#Legende]]"
top_mdlink: "[Karte](Karte%20Neu.md)"
top_single_quoted: "[[Karte Neu]]"
list_block:
  - "[[Karte Neu]]"
  - "[[Ort B]]"
list_flow:
  - "[[Karte Neu]]"
  - "[[Ort B]]"
placements:
  - map: "[[Karte Neu]]"
    coords:
      - 1
      - 2
    era: ERA-60
  - map: "[[Ort B]]"
    coords:
      - 3
      - 4
relations:
  - target: "[[Ort B]]"
    kind: ally
    nested:
      deeper: "[[Karte Neu]]"
dotted.key: "[[Karte A]]"
prose_mixed: siehe [[Karte A]] im Norden
unquoted_as_yaml:
  - - Karte A
plain_name: Karte A
id_like: ERA-60
---
Body: [[Karte Neu]] and [[Ort B]].
"#;

const SAMPLE_B_BEFORE: &str = r#"---
type: npc
# Kommentar im Frontmatter
name: "Baalthasar"
map: "[[Karte Ygg]]"
coords: [12.5, 40]
placements:
  - map: "[[Karte Ygg]]"
    coords: [12.5, 40]
    era: ERA-20
zeit: {kind: approx, year: 280}
id: 0193e0a2-7c1e-7b3a-9f00-123456789abc
---
Body.
"#;

const SAMPLE_B_AFTER: &str = r#"---
type: npc
name: Baalthasar
map: "[[Karte Ygg]]"
coords:
  - 12.5
  - 40
placements:
  - map: "[[Karte Ygg]]"
    coords:
      - 12.5
      - 40
    era: ERA-20
  - map: "[[Karte Laselion]]"
    coords:
      - 50
      - 50
    era: ERA-60
    from:
      kind: approx
      year: 950
zeit:
  kind: approx
  year: 280
id: 0193e0a2-7c1e-7b3a-9f00-123456789abc
relations:
  - target: "[[Ein Platz]]"
    kind: ally
---
Body.
"#;

/// Splits a note into its frontmatter YAML and the rest after the closing
/// fence, as Obsidian's `processFrontMatter` does.
fn split_frontmatter(note: &str) -> (&str, &str) {
    let rest = note.strip_prefix("---\n").expect("note has frontmatter");
    let end = rest.find("\n---\n").expect("frontmatter is closed") + 1;
    (&rest[..end], &rest[end..])
}

/// `processFrontMatter`: parse, let `edit` change the data, write it back.
fn process_frontmatter(note: &str, edit: impl FnOnce(&mut yaml_serde::Mapping)) -> String {
    let (yaml, rest) = split_frontmatter(note);
    let mut data: yaml_serde::Mapping = yaml_serde::from_str(yaml).expect("frontmatter parses");
    edit(&mut data);
    let yaml = frontmatter_yaml::to_string_value(&yaml_serde::Value::Mapping(data))
        .expect("frontmatter serializes");
    format!("---\n{yaml}{rest}")
}

fn set(data: &mut yaml_serde::Mapping, path: &[&str], value: &str) {
    let mut node = data
        .get_mut(path[0])
        .unwrap_or_else(|| panic!("{} exists", path[0]));
    for segment in &path[1..] {
        node = match segment.parse::<usize>() {
            Ok(index) => &mut node.as_sequence_mut().expect("a list")[index],
            Err(_) => node
                .as_mapping_mut()
                .expect("a map")
                .get_mut(*segment)
                .unwrap_or_else(|| panic!("{segment} exists")),
        };
    }
    *node = yaml_serde::Value::String(value.to_string());
}

#[test]
fn sample_a_link_rewrite_is_byte_identical_to_obsidian() {
    let after = process_frontmatter(SAMPLE_A_BEFORE, |data| {
        // The rewrites Obsidian made for `Karte A` -> `Karte Neu` and the
        // move of `Ort B`; `dotted.key`, `prose_mixed` and the nested list
        // were left alone.
        set(data, &["top_scalar"], "[[Karte Neu]]");
        set(data, &["top_alias"], "[[Karte Neu|die Karte]]");
        set(data, &["top_path"], "[[Karte Neu]]");
        set(data, &["top_heading"], "[[Karte Neu#Legende]]");
        set(data, &["top_mdlink"], "[Karte](Karte%20Neu.md)");
        set(data, &["top_single_quoted"], "[[Karte Neu]]");
        set(data, &["list_block", "0"], "[[Karte Neu]]");
        set(data, &["list_flow", "0"], "[[Karte Neu]]");
        set(data, &["placements", "0", "map"], "[[Karte Neu]]");
        set(data, &["placements", "1", "map"], "[[Ort B]]");
        set(
            data,
            &["relations", "0", "nested", "deeper"],
            "[[Karte Neu]]",
        );
    });
    let body_rewritten = after.replace(
        "Body: [[Karte A]] and [[Ort B]].",
        "Body: [[Karte Neu]] and [[Ort B]].",
    );
    assert_eq!(body_rewritten, SAMPLE_A_AFTER);
}

#[test]
fn sample_b_process_frontmatter_is_byte_identical_to_obsidian() {
    let after = process_frontmatter(SAMPLE_B_BEFORE, |data| {
        // The probe's callback added a placement and a `relations` key.
        let added: yaml_serde::Value = yaml_serde::from_str(
            "map: \"[[Karte Laselion]]\"\ncoords: [50, 50]\nera: ERA-60\nfrom: {kind: approx, year: 950}\n",
        )
        .unwrap();
        data.get_mut("placements")
            .and_then(yaml_serde::Value::as_sequence_mut)
            .expect("placements is a list")
            .push(added);
        data.insert(
            "relations".into(),
            yaml_serde::from_str("[{target: \"[[Ein Platz]]\", kind: ally}]").unwrap(),
        );
    });
    assert_eq!(after, SAMPLE_B_AFTER);
}

#[test]
fn obsidian_output_is_a_fixed_point() {
    for sample in [SAMPLE_A_AFTER, SAMPLE_B_AFTER] {
        assert_eq!(process_frontmatter(sample, |_| {}), sample);
    }
}

#[test]
fn property_edits_on_obsidian_output_keep_obsidians_bytes() {
    // Without `relations` and with the second placement still missing,
    // Vulcan's property writes must produce exactly what Obsidian wrote.
    let (yaml, rest) = split_frontmatter(SAMPLE_B_AFTER);
    let mut data: yaml_serde::Mapping = yaml_serde::from_str(yaml).unwrap();
    let relations = data.remove("relations").unwrap();
    let placements = data.get("placements").unwrap().clone();
    let mut fewer = placements.clone();
    fewer.as_sequence_mut().unwrap().pop();
    data.insert("placements".into(), fewer);
    let start = format!(
        "---\n{}{rest}",
        frontmatter_yaml::to_string_value(&yaml_serde::Value::Mapping(data)).unwrap()
    );
    let patched = vulcan_core::refactor::patch_frontmatter_source(
        &start,
        "processfrontmatter.md",
        &[
            ("placements".to_string(), Some(placements)),
            ("relations".to_string(), Some(relations)),
        ],
    )
    .expect("patch applies");
    assert_eq!(patched, SAMPLE_B_AFTER);
}
