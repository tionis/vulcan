//! Golden vectors of the worldbuilding algorithms (spec repository
//! `fixtures/vectors`, see `tests/fixtures/wb_vectors/SOURCE.md`). Numbers
//! must match bit for bit, except sphere distances (relative 1e-12, or
//! absolute 1e-9 when the expected distance is 0).

use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use vulcan_core::worldbuilding::correlate::{Correlation, TimeWorld};
use vulcan_core::worldbuilding::distance::{Frame, FrameKind, Point};
use vulcan_core::worldbuilding::explain::Query;
use vulcan_core::worldbuilding::overlay::{Assembly, Audience, Note, OverlayRules, View};
use vulcan_core::worldbuilding::position::PositionContext;
use vulcan_core::worldbuilding::space::{PathParams, SpaceContext, Unit};
use vulcan_core::worldbuilding::time::{
    Calendar, Entity, Era, Recur, TimeContext, TimeValue, Timeline,
};

fn load(file: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/wb_vectors")
        .join(file);
    serde_json::from_str(&fs::read_to_string(&path).expect("vector file")).expect("vector JSON")
}

fn field<T: for<'de> Deserialize<'de> + Default>(file: &Value, key: &str) -> T {
    file.get(key).map_or_else(T::default, |value| {
        serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{key}: {error}"))
    })
}

fn cases(file: &Value) -> &Vec<Value> {
    file["cases"].as_array().expect("cases")
}

fn parse<T: for<'de> Deserialize<'de>>(value: &Value, what: &str) -> T {
    serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{what}: {error}"))
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) if text == "Infinity" => Some(f64::INFINITY),
        Value::String(text) if text == "-Infinity" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

/// Compares an answer with its expectation; numbers bit for bit (±0 equal)
/// unless `tolerance` gives a relative and an absolute-at-zero bound.
fn same(actual: &Value, expected: &Value, tolerance: Option<(f64, f64)>) -> bool {
    match (number(actual), number(expected)) {
        (Some(actual), Some(expected)) => {
            // Bit for bit, with +0 and -0 equal (JSON writes -0 as 0).
            #[allow(clippy::float_cmp)]
            if actual.to_bits() == expected.to_bits() || actual == expected {
                return true;
            }
            match tolerance {
                Some((_, absolute)) if expected == 0.0 => (actual - expected).abs() <= absolute,
                Some((relative, _)) => ((actual - expected) / expected).abs() <= relative,
                None => false,
            }
        }
        _ => match (actual, expected) {
            (Value::Array(actual), Value::Array(expected)) => {
                actual.len() == expected.len()
                    && actual
                        .iter()
                        .zip(expected)
                        .all(|(a, e)| same(a, e, tolerance))
            }
            (Value::Object(actual), Value::Object(expected)) => {
                actual.len() == expected.len()
                    && expected
                        .iter()
                        .all(|(key, e)| actual.get(key).is_some_and(|a| same(a, e, tolerance)))
            }
            _ => actual == expected,
        },
    }
}

fn check(
    group: &str,
    case: &Value,
    actual: &Value,
    tolerance: Option<(f64, f64)>,
) -> Option<String> {
    let expected = &case["expect"];
    (!same(actual, expected, tolerance)).then(|| {
        format!(
            "{group}: {}\n  expected {expected}\n  actual   {actual}",
            case["name"]
        )
    })
}

fn assert_all(failures: &[String], count: usize) {
    assert!(count > 0, "no cases ran");
    assert!(
        failures.is_empty(),
        "{} of {count} cases differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn calendar_vectors() {
    let file = load("calendar.json");
    let calendars: BTreeMap<String, Calendar> = field(&file, "calendars");
    let mut failures = Vec::new();
    for case in cases(&file) {
        let calendar = &calendars[case["calendar"].as_str().expect("calendar name")];
        let actual = match case["op"].as_str() {
            Some("parse") => match calendar.parse(case["display"].as_str().expect("display")) {
                Ok(value) => serde_json::to_value(value).expect("serialize"),
                Err(error) => serde_json::json!({ "error": error.code() }),
            },
            Some("format") => {
                serde_json::json!(calendar.format(&parse::<TimeValue>(&case["value"], "value")))
            }
            other => panic!("unknown op {other:?}"),
        };
        failures.extend(check("calendar", case, &actual, None));
    }
    assert_all(&failures, cases(&file).len());
}

/// The shared context of the resolve and compare files.
struct Contexts {
    timelines: BTreeMap<String, Timeline>,
    calendars: BTreeMap<String, Calendar>,
    eras: BTreeMap<String, BTreeMap<String, Era>>,
    entities: BTreeMap<String, Entity>,
}

impl Contexts {
    /// The timelines of the file without correlations, for every audience.
    fn world(&self) -> TimeWorld<'_> {
        self.world_with(&[], None)
    }

    fn world_with<'a>(
        &'a self,
        correlations: &'a [Correlation],
        audience: Option<Audience>,
    ) -> TimeWorld<'a> {
        TimeWorld {
            timelines: &self.timelines,
            calendars: &self.calendars,
            eras: &self.eras,
            correlations,
            entities: &self.entities,
            audience,
        }
    }

    fn new(file: &Value) -> Self {
        Self {
            timelines: field(file, "timelines"),
            calendars: field(file, "calendars"),
            eras: field(file, "eras"),
            entities: field(file, "entities"),
        }
    }

    fn get(&self, timeline: &str) -> TimeContext<'_> {
        static NONE: BTreeMap<String, Era> = BTreeMap::new();
        let (code, rules) = self.timelines.get_key_value(timeline).expect("timeline");
        TimeContext {
            timeline: rules,
            code,
            calendars: &self.calendars,
            eras: self.eras.get(timeline).unwrap_or(&NONE),
            entities: &self.entities,
        }
    }
}

/// The resolve, before and holds cases of one file.
fn time_vectors(name: &str) {
    let file = load(name);
    let contexts = Contexts::new(&file);
    let mut failures = Vec::new();
    for case in cases(&file) {
        let context = contexts.get(case["timeline"].as_str().expect("timeline"));
        let value = |key: &str| -> Option<TimeValue> {
            (!case[key].is_null()).then(|| parse(&case[key], key))
        };
        let actual = match case["op"].as_str() {
            None | Some("resolve") => {
                serde_json::to_value(context.resolve(&value("value").expect("value")))
            }
            Some("before") => serde_json::to_value(
                context.before(&value("a").expect("a"), &value("b").expect("b")),
            ),
            Some("holds") => {
                let (from, to, at) = (value("from"), value("to"), value("at").expect("at"));
                let answer = if case["recur"].is_null() {
                    context.holds(from.as_ref(), to.as_ref(), &at)
                } else {
                    let recur: Recur = parse(&case["recur"], "recur");
                    context.holds_recurring(from.as_ref(), to.as_ref(), &at, &recur)
                };
                serde_json::to_value(answer)
            }
            Some("position") => {
                let frames: BTreeMap<String, Frame> = field(&file, "frames");
                let position = PositionContext {
                    time: context,
                    frames: &frames,
                    world: contexts.world(),
                    default_timeline: None,
                };
                serde_json::to_value(position.position(
                    case["entity"].as_str().expect("entity"),
                    &value("at").expect("at"),
                    case["branch"].as_str(),
                ))
            }
            Some("exists") => {
                let entity = &contexts.entities[case["entity"].as_str().expect("entity")];
                serde_json::to_value(context.exists(
                    &entity.span,
                    &value("at").expect("at"),
                    case["branch"].as_str(),
                ))
            }
            other => panic!("unknown op {other:?}"),
        }
        .expect("serialize");
        failures.extend(check(name, case, &actual, None));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn resolve_vectors() {
    time_vectors("resolve.json");
}

#[test]
fn compare_vectors() {
    time_vectors("compare.json");
}

#[test]
fn relative_vectors() {
    time_vectors("relative.json");
}

#[test]
fn position_vectors() {
    time_vectors("position.json");
}

#[test]
fn branch_vectors() {
    time_vectors("branch.json");
}

#[test]
fn correlate_vectors() {
    let file = load("correlate.json");
    let contexts = Contexts::new(&file);
    let correlations: Vec<Correlation> = field(&file, "correlations");
    let mut failures = Vec::new();
    for case in cases(&file) {
        // Cases with an audience use only the correlations it may read.
        let world = contexts.world_with(
            &correlations,
            case.get("audience")
                .map(|audience| parse::<Audience>(audience, "audience")),
        );
        let (from, to) = (
            case["from"].as_str().expect("from"),
            case["to"].as_str().expect("to"),
        );
        let actual = match case["op"].as_str() {
            Some("convert") => {
                serde_json::to_value(world.convert(&parse(&case["value"], "value"), from, to))
            }
            Some("duration") => serde_json::to_value(world.duration(
                case["duration"].as_f64().expect("duration"),
                &parse(&case["at"], "at"),
                from,
                to,
            )),
            other => panic!("unknown op {other:?}"),
        }
        .expect("serialize");
        failures.extend(check("correlate", case, &actual, None));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn distance_vectors() {
    let file = load("distance.json");
    let frames: BTreeMap<String, Frame> = field(&file, "frames");
    let mut failures = Vec::new();
    for case in cases(&file) {
        let frame = &frames[case["frame"].as_str().expect("frame")];
        let answer = frame.distance(
            &parse::<Point>(&case["p"], "p"),
            &parse::<Point>(&case["q"], "q"),
        );
        let tolerance = (frame.frame_kind == FrameKind::Sphere).then_some((1e-12, 1e-9));
        failures.extend(check(
            "distance",
            case,
            &serde_json::to_value(answer).expect("serialize"),
            tolerance,
        ));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn overlay_vectors() {
    #[derive(Deserialize)]
    struct Overlay {
        merge: BTreeMap<String, String>,
        temporal: Vec<String>,
        notes: BTreeMap<String, Note>,
    }
    let name = "overlay.json";
    let file = load(name);
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/wb_vectors")
            .join(name),
    )
    .expect("overlay vectors");
    // The notes keep their key order: suggestions follow it.
    let overlay: Overlay = serde_json::from_str(&text).expect("overlay");
    let frames: BTreeMap<String, Frame> = field(&file, "frames");
    let mut contexts = Contexts::new(&file);
    let rules = OverlayRules {
        merge: &overlay.merge,
        temporal: &overlay.temporal,
    };
    let mut failures = Vec::new();
    for case in cases(&file) {
        let subject_name = case["subject"].as_str().expect("subject");
        let subject = &overlay.notes[subject_name];
        let sls: Vec<&Note> = case["sls"]
            .as_array()
            .expect("sls")
            .iter()
            .map(|sl| &overlay.notes[sl.as_str().expect("sl")])
            .collect();
        let view: View = parse(&case["view"], "view");
        let timeline = case["timeline"].as_str().expect("timeline");
        let assembly = contexts.get(timeline).assemble(subject, &sls, &view, rules);
        let actual = match case["op"].as_str() {
            Some("assemble") => serde_json::to_value(&assembly).expect("serialize"),
            op => {
                // Slots are read from the assembled entity; other entities
                // (containers) are their plain notes.
                let mut entities: BTreeMap<String, Entity> = overlay
                    .notes
                    .iter()
                    .map(|(name, note)| (name.clone(), parse(&note.to_value(), name)))
                    .collect();
                let assembled = match &assembly {
                    Assembly::Visible { entity, .. } => {
                        entities.insert(
                            subject_name.to_string(),
                            parse(&entity.to_value(), "entity"),
                        );
                        Some(entity)
                    }
                    Assembly::Hidden(_) => {
                        entities.remove(subject_name);
                        None
                    }
                };
                contexts.entities = entities;
                let context = contexts.get(timeline);
                let at: TimeValue = parse(&case["at"], "at");
                if op == Some("position") {
                    let position = PositionContext {
                        time: context,
                        frames: &frames,
                        world: contexts.world(),
                        default_timeline: None,
                    };
                    serde_json::to_value(position.position(subject_name, &at, None))
                } else {
                    let field = case["field"].as_str().expect("field");
                    match assembled {
                        Some(entity) => serde_json::to_value(context.value_at(
                            entity,
                            field,
                            &at,
                            case["branch"].as_str(),
                        )),
                        None => Ok(serde_json::json!({"status": "unknown", "why": "missing"})),
                    }
                }
                .expect("serialize")
            }
        };
        failures.extend(check(name, case, &actual, None));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn space_vectors() {
    let name = "space.json";
    let file = load(name);
    let mut contexts = Contexts::new(&file);
    let raw_frames: BTreeMap<String, Value> = field(&file, "frames");
    let raw_entities: BTreeMap<String, Value> = field(&file, "entities");
    let units: BTreeMap<String, Unit> = field(&file, "units");
    // Maps that only name their frame have no kind: position() needs none.
    let frames: BTreeMap<String, Frame> = raw_frames
        .iter()
        .filter_map(|(name, frame)| {
            serde_json::from_value(frame.clone())
                .ok()
                .map(|frame| (name.clone(), frame))
        })
        .collect();
    contexts.entities = raw_entities
        .iter()
        .map(|(name, entity)| (name.clone(), parse(entity, name)))
        .collect();
    let strict = std::env::var("WB_STRICT").is_ok();
    let tolerance = (!strict).then(|| {
        (
            number(&file["tolerance"]["relative"]).expect("relative"),
            number(&file["tolerance"]["absolute"]).expect("absolute"),
        )
    });
    let mut failures = Vec::new();
    for case in cases(&file) {
        let space = SpaceContext {
            place: PositionContext {
                time: contexts.get(case["timeline"].as_str().expect("timeline")),
                frames: &frames,
                world: contexts.world(),
                default_timeline: None,
            },
            frames: &raw_frames,
            entities: &raw_entities,
            units: &units,
        };
        let at: TimeValue = parse(&case["at"], "at");
        let text = |key: &str| case[key].as_str().expect(key);
        let actual = match case["op"].as_str() {
            Some("convert") => {
                let tracks = space.position_in(text("entity"), &at, None, text("frame"));
                let map: serde_json::Map<String, Value> = tracks
                    .into_iter()
                    .map(|(track, answer)| {
                        (track, serde_json::to_value(answer).expect("serialize"))
                    })
                    .collect();
                Value::Object(map)
            }
            Some("shape") => {
                let tracks =
                    space.shape_at(text("entity"), &at, text("frame"), case["branch"].as_str());
                let map: serde_json::Map<String, Value> = tracks
                    .into_iter()
                    .map(|(track, answer)| {
                        (track, serde_json::to_value(answer).expect("serialize"))
                    })
                    .collect();
                Value::Object(map)
            }
            Some("measure") => {
                serde_json::to_value(space.measure(text("a"), text("b"), &at)).expect("serialize")
            }
            Some("path") => {
                let params: PathParams = parse(&case["params"], "params");
                serde_json::to_value(space.path_cost(text("a"), text("b"), &at, &params))
                    .expect("serialize")
            }
            other => panic!("unknown op {other:?}"),
        };
        failures.extend(check(name, case, &actual, tolerance));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn explain_vectors() {
    #[derive(Deserialize)]
    struct Explain {
        merge: BTreeMap<String, String>,
        temporal: Vec<String>,
        notes: BTreeMap<String, Note>,
        default_timeline: Option<String>,
    }
    let name = "explain.json";
    let file = load(name);
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/wb_vectors")
            .join(name),
    )
    .expect("explain vectors");
    // The notes keep their key order: suggestions follow it.
    let source: Explain = serde_json::from_str(&text).expect("explain");
    let frames: BTreeMap<String, Frame> = field(&file, "frames");
    let raw_frames: BTreeMap<String, Value> = field(&file, "frames");
    let contexts = Contexts::new(&file);
    let correlations: Vec<Correlation> = field(&file, "correlations");
    let rules = OverlayRules {
        merge: &source.merge,
        temporal: &source.temporal,
    };
    let mut failures = Vec::new();
    for case in cases(&file) {
        let subject = &source.notes[case["subject"].as_str().expect("subject")];
        let sls: Vec<&Note> = case["sls"]
            .as_array()
            .expect("sls")
            .iter()
            .map(|sl| &source.notes[sl.as_str().expect("sl")])
            .collect();
        let view: View = parse(&case["view"], "view");
        let query: Query = parse(&case["query"], "query");
        let position = PositionContext {
            time: contexts.get("welt"),
            frames: &frames,
            world: contexts.world_with(&correlations, None),
            default_timeline: source.default_timeline.as_deref(),
        };
        let actual = position.explain_in(&query, subject, &sls, &view, rules, &raw_frames);
        failures.extend(check(name, case, &actual, None));
    }
    assert_all(&failures, cases(&file).len());
}

#[test]
fn order_vectors() {
    // Vector set 3: order chains through notes (A.3.4, C65, C66).
    time_vectors("order.json");
}
