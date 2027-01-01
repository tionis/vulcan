//! Runs upstream's portable rendering fixtures (`fixtures/render.json`,
//! pinned at [`super::REVIEWED_COMMIT`]) under the rules of upstream's
//! `compat/fixtures/README.md`: every case renders with the standard filters
//! and default options, and output, the ordered error codes, and the ordered
//! warning codes and filters must all match exactly.
//!
//! Every case either runs or appears in `fixtures/skips.toml` with a reason.
//! The harness reports passes, failures, and skips separately, and fails on a
//! case that is neither skipped nor passing, on a skip that names no case,
//! and on a skipped case that passes (a stale skip).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::{Engine, Value};

const RENDER_JSON: &str = include_str!("fixtures/render.json");
/// Vulcan's own cases in the same format, for semantics upstream's corpus
/// does not pin (identity, scoping, whitespace, parse errors). Their
/// expected results come from upstream's engine at the pin
/// (`fixtures/regenerate-vulcan.mts`), not from Vulcan.
const VULCAN_JSON: &str = include_str!("fixtures/vulcan.json");
const SKIPS_TOML: &str = include_str!("fixtures/skips.toml");

/// BLAKE3 of the vendored `render.json`, so a re-pin is a deliberate edit
/// here and in `fixtures/PROVENANCE.md`.
const RENDER_JSON_BLAKE3: &str = "0336dc71f634a9f025a71195e045e1aa4967fb77402ac1a5ebbb6556c0bf1c90";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    format_version: u64,
    preset: String,
    cases: Vec<Case>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    source: String,
    template: String,
    // Read into Knap's own value type, which keeps the file's key order
    // (upstream requires it) without `serde_json`'s `preserve_order`.
    variables: Value,
    expected: Outcome,
    /// Vulcan's extension for `vulcan.json`: the IANA zone the case renders
    /// in (upstream's `TZ`), UTC when absent.
    #[serde(default)]
    time_zone: Option<String>,
}

/// What a render produced, in the fields format 1 compares.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    output: String,
    errors: Vec<String>,
    warnings: Vec<Warning>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Warning {
    code: String,
    filter: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Skips {
    skip: BTreeMap<String, String>,
}

fn corpus() -> Corpus {
    serde_json::from_str(RENDER_JSON).expect("render.json parses as fixture format 1")
}

fn skips() -> BTreeMap<String, String> {
    toml::from_str::<Skips>(SKIPS_TOML)
        .expect("skips.toml parses")
        .skip
}

/// The harness's current time for the date filters.
const FIXED_NOW: &str = "2026-06-15T12:00:00Z";

/// Renders one case the way upstream's runner does: standard filters,
/// default options and limits, fresh variables. `None` when the variables
/// are not an object.
fn render_case(case: &Case) -> Option<Outcome> {
    let Value::Object(variables) = &case.variables else {
        return None;
    };
    // Date filters read local time; the corpus is computed in UTC unless a
    // case names its zone. The clock is fixed too, since `now` and strict
    // input formats without a year or month read it: no case may depend on
    // the day it runs.
    let zone = case.time_zone.as_deref().unwrap_or("UTC");
    let zone = crate::timefmt::time_zone(zone).expect("a known IANA zone");
    let now: jiff::Timestamp = FIXED_NOW.parse().expect("a timestamp");
    let result = Engine::default()
        .with_time_zone(zone)
        .with_now(now)
        .render(&case.template, variables);
    Some(Outcome {
        output: result.output,
        errors: result
            .errors
            .iter()
            .map(|error| error.code.as_str().to_owned())
            .collect(),
        warnings: result
            .warnings
            .iter()
            .map(|warning| Warning {
                code: warning.code.as_str().to_owned(),
                filter: warning.filter.clone(),
            })
            .collect(),
    })
}

#[derive(Debug, Default)]
struct Report {
    passed: Vec<String>,
    skipped: Vec<String>,
    failed: Vec<String>,
    stale_skips: Vec<String>,
}

fn run(corpus: &Corpus, skips: &BTreeMap<String, String>) -> Report {
    let mut report = Report::default();
    for case in &corpus.cases {
        let outcome = render_case(case);
        let passes = outcome.as_ref() == Some(&case.expected);
        match (skips.contains_key(&case.id), passes) {
            (true, true) => report.stale_skips.push(case.id.clone()),
            (true, false) => report.skipped.push(case.id.clone()),
            (false, true) => report.passed.push(case.id.clone()),
            (false, false) => report.failed.push(match outcome {
                None => format!("{}: not executed (variables are not an object)", case.id),
                Some(actual) => format!(
                    "{} ({}): expected {:?}, got {actual:?}",
                    case.id, case.source, case.expected
                ),
            }),
        }
    }
    report
}

#[test]
fn vendored_corpus_is_the_pinned_file() {
    assert_eq!(
        blake3::hash(RENDER_JSON.as_bytes()).to_hex().as_str(),
        RENDER_JSON_BLAKE3,
        "render.json changed: re-pin deliberately (fixtures/PROVENANCE.md)"
    );
}

#[test]
fn corpus_has_the_supported_format() {
    let corpus = corpus();
    assert_eq!(corpus.format_version, super::FIXTURE_FORMAT_VERSION);
    assert_eq!(corpus.preset, "standard");
    assert_eq!(corpus.cases.len(), 188);
    let mut ids = BTreeSet::new();
    for case in &corpus.cases {
        assert!(
            ids.insert(case.id.as_str()),
            "duplicate case ID {}",
            case.id
        );
        assert!(
            matches!(case.variables, Value::Object(_)),
            "{}: variables is not an object",
            case.id
        );
        assert!(!case.source.is_empty(), "{}: no source", case.id);
    }
}

#[test]
fn every_skip_names_a_case_and_gives_a_reason() {
    let corpus = corpus();
    let ids: BTreeSet<&str> = corpus.cases.iter().map(|case| case.id.as_str()).collect();
    for (id, reason) in skips() {
        assert!(ids.contains(id.as_str()), "skip names no case: {id}");
        assert!(!reason.trim().is_empty(), "skip without a reason: {id}");
    }
}

#[test]
fn portable_rendering_fixtures() {
    let report = run(&corpus(), &skips());
    eprintln!(
        "knap fixtures: {} passed, {} failed, {} skipped, {} stale skips",
        report.passed.len(),
        report.failed.len(),
        report.skipped.len(),
        report.stale_skips.len()
    );
    assert!(
        report.failed.is_empty(),
        "cases neither passing nor skipped:\n{}",
        report.failed.join("\n")
    );
    assert!(
        report.stale_skips.is_empty(),
        "skipped cases that pass; remove them from skips.toml:\n{}",
        report.stale_skips.join("\n")
    );
}

#[test]
fn vulcan_rendering_fixtures() {
    let corpus: Corpus = serde_json::from_str(VULCAN_JSON).expect("vulcan.json parses");
    assert_eq!(corpus.format_version, super::FIXTURE_FORMAT_VERSION);
    let mut ids = BTreeSet::new();
    for case in &corpus.cases {
        assert!(case.id.starts_with("vulcan/"), "{}", case.id);
        assert!(
            ids.insert(case.id.as_str()),
            "duplicate case ID {}",
            case.id
        );
    }
    let report = run(&corpus, &BTreeMap::new());
    assert!(
        report.failed.is_empty(),
        "Vulcan fixtures failing:\n{}",
        report.failed.join("\n")
    );
}

#[test]
fn harness_reports_failures_and_stale_skips() {
    let case = |id: &str, template: &str, output: &str| Case {
        id: id.to_owned(),
        source: "test".to_owned(),
        template: template.to_owned(),
        variables: Value::from_json(r#"{"title": "Hello"}"#).expect("json"),
        expected: Outcome {
            output: output.to_owned(),
            errors: Vec::new(),
            warnings: Vec::new(),
        },
        time_zone: None,
    };
    let corpus = Corpus {
        format_version: 1,
        preset: "standard".to_owned(),
        cases: vec![
            case(
                "example/missing-filter",
                "{{ title | no_such_filter }}",
                "HELLO",
            ),
            case("example/plain", "{{ title }}", "Hello"),
        ],
    };
    let unskipped = run(&corpus, &BTreeMap::new());
    assert_eq!(unskipped.passed, ["example/plain"]);
    assert_eq!(unskipped.failed.len(), 1);
    assert!(unskipped.failed[0].contains("UNKNOWN_FILTER"));

    let skipped = run(
        &corpus,
        &BTreeMap::from([
            ("example/missing-filter".to_owned(), "reason".to_owned()),
            ("example/plain".to_owned(), "reason".to_owned()),
        ]),
    );
    assert_eq!(skipped.skipped, ["example/missing-filter"]);
    assert_eq!(skipped.stale_skips, ["example/plain"]);
    assert!(skipped.failed.is_empty());
}
