use super::*;
use crate::expression::eval::{evaluate, is_truthy, EvalContext};
use crate::expression::parse::Parser;
use crate::properties::NoteRecord;
use serde_json::json;
use std::collections::BTreeMap;

fn note(properties: Value, path: &str, name: &str, ext: &str) -> NoteRecord {
    NoteRecord {
        bindings: Vec::new(),
        relationships: Vec::new(),
        derived: crate::properties::NoteDerived::default(),
        document_id: "id".to_string(),
        document_path: path.to_string(),
        file_name: name.to_string(),
        file_ext: ext.to_string(),
        file_mtime: 0,
        file_ctime: 0,
        file_size: 0,
        properties,
        tags: Vec::new(),
        links: Vec::new(),
        body_links: Vec::new(),
        starred: false,
        inlinks: Vec::new(),
        aliases: Vec::new(),
        frontmatter: json!({}),
        periodic_type: None,
        periodic_date: None,
        list_items: Vec::new(),
        tasks: Vec::new(),
        raw_inline_expressions: Vec::new(),
        inline_expressions: Vec::new(),
        property_order: Vec::new(),
    }
}

/// The evaluator's verdict, or `None` when evaluation fails (the frontend
/// then reports a diagnostic; such rows must never be decided).
fn evaluator(source: &str, note: &NoteRecord) -> Option<bool> {
    let expr = Parser::new(source).unwrap().parse().unwrap();
    let formulas = BTreeMap::new();
    evaluate(&expr, &EvalContext::new(note, &formulas))
        .ok()
        .map(|value| is_truthy(&value))
}

fn sql_possible(predicate: &Predicate, note: &NoteRecord) -> bool {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE TABLE record(properties TEXT, path TEXT, name TEXT, ext TEXT)")
        .unwrap();
    connection
        .execute(
            "INSERT INTO record VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![
                note.properties.to_string(),
                note.document_path,
                note.file_name,
                note.file_ext
            ],
        )
        .unwrap();
    let mut params = Vec::new();
    let clause = predicate.render_possible_match(
        Dialect::Dataview,
        &SqlColumns {
            properties: "properties",
            path: "path",
            name: "name",
            ext: "ext",
        },
        &mut params,
    );
    connection
        .query_row(
            &format!("SELECT {clause} FROM record"),
            rusqlite::params_from_iter(params),
            |row| row.get::<_, Option<bool>>(0),
        )
        .unwrap()
        .unwrap_or_else(|| panic!("NULL decision for {predicate:?} on {}", note.properties))
}

/// Every decided record agrees with the evaluator, and SQL excludes exactly
/// the records the in-memory decider decides as non-matches.
fn check(source: &str, note: &NoteRecord) -> Decision {
    let expr = Parser::new(source).unwrap().parse().unwrap();
    let predicate = Predicate::lower_dataview(&expr);
    let decision = predicate.decide(
        Dialect::Dataview,
        &RecordValues {
            properties: &note.properties,
            path: &note.document_path,
            name: &note.file_name,
            ext: &note.file_ext,
        },
    );
    // A total predicate leaves nothing to the evaluator.
    if predicate.is_total() {
        assert_ne!(
            decision,
            Decision::Undecided,
            "total {source} on {}",
            note.properties
        );
    }
    let truth = evaluator(source, note);
    match decision {
        Decision::Match => assert_eq!(truth, Some(true), "{source} on {}", note.properties),
        Decision::NoMatch => assert_eq!(truth, Some(false), "{source} on {}", note.properties),
        Decision::Undecided => {}
    }
    // SQL only narrows: it may keep decided non-matches (it reads exact keys
    // and leaves strings compared with numbers to the evaluator), but never
    // excludes anything else.
    if !sql_possible(&predicate, note) {
        assert_eq!(
            decision,
            Decision::NoMatch,
            "{source} on {}",
            note.properties
        );
        SQL_EXCLUDED.with(|count| count.set(count.get() + 1));
    }
    decision
}

thread_local! {
    static SQL_EXCLUDED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn values() -> Vec<Option<Value>> {
    let mut values = vec![None];
    values.extend(
        [
            json!(null),
            json!(true),
            json!(false),
            json!(0),
            json!(1),
            json!(2.5),
            json!(-3),
            json!(9_007_199_254_740_993_u64),
            json!(i64::MAX),
            json!("a"),
            json!("b"),
            json!(""),
            json!("A"),
            json!("é"),
            json!("5"),
            json!("2026-01-01"),
            json!("1 day"),
            json!("[[a]]"),
            json!([]),
            json!(["a"]),
            json!({}),
        ]
        .into_iter()
        .map(Some),
    );
    values
}

fn literals() -> Vec<&'static str> {
    vec![
        "null",
        "true",
        "false",
        "0",
        "1",
        "2.5",
        "-3",
        "9007199254740993",
        "100000000000000000000000",
        "\"a\"",
        "\"b\"",
        "\"\"",
        "\"A\"",
        "\"é\"",
        "\"5\"",
        "\"2026-01-01\"",
        "\"1 day\"",
    ]
}

const OPERATORS: [&str; 6] = ["=", "!=", "<", "<=", ">", ">="];

#[test]
fn dataview_property_atoms_agree_with_the_evaluator_and_sql() {
    let mut decided = 0;
    for value in values() {
        let properties = value.map_or_else(|| json!({}), |value| json!({ "k": value }));
        let note = note(properties, "folder/n.md", "n", "md");
        for literal in literals() {
            for operator in OPERATORS {
                for source in [
                    format!("k {operator} {literal}"),
                    format!("{literal} {operator} k"),
                ] {
                    if check(&source, &note) != Decision::Undecided {
                        decided += 1;
                    }
                }
            }
        }
    }
    // The matrix must exercise decisions, not just undecided atoms, and SQL
    // must exclude most decided non-matches.
    assert!(decided > 2_000, "{decided}");
    let excluded = SQL_EXCLUDED.with(std::cell::Cell::get);
    assert!(excluded >= 1_782, "{excluded}");
}

#[test]
fn dataview_file_field_atoms_agree_with_the_evaluator_and_sql() {
    for (path, name, ext) in [
        ("folder/n.md", "n", "md"),
        ("Daily/2026-01-01.md", "2026-01-01", "md"),
        ("é/b.canvas", "b", "canvas"),
        ("Top.md", "Top", "md"),
        ("folder/sub/x.md", "x", "md"),
    ] {
        let note = note(json!({}), path, name, ext);
        for field in [
            "file.path",
            "file.name",
            "file.basename",
            "file.ext",
            "file.folder",
        ] {
            for literal in literals() {
                for operator in OPERATORS {
                    check(&format!("{field} {operator} {literal}"), &note);
                }
            }
        }
        assert_eq!(
            check(&format!("file.path = \"{path}\""), &note),
            Decision::Match,
            "{path}"
        );
        assert_eq!(check("file.name = \"other\"", &note), Decision::NoMatch);
        for folder in ["", "folder", "folder/sub", "é", "fold"] {
            for operator in OPERATORS {
                assert_ne!(
                    check(&format!("file.folder {operator} \"{folder}\""), &note),
                    Decision::Undecided,
                    "{path} {operator} {folder}"
                );
            }
            check(&format!("startswith(file.folder, \"{folder}\")"), &note);
        }
    }
}

#[test]
fn unlowered_parts_bound_what_combinations_decide() {
    let note = note(json!({"k": "a", "n": 2}), "folder/n.md", "n", "md");
    for (source, expected) in [
        // Lowered conjunctions and disjunctions.
        ("k = \"a\" && n > 1", Decision::Match),
        ("k = \"b\" && n > 1", Decision::NoMatch),
        ("k = \"b\" || n > 1", Decision::Match),
        ("k = \"b\" || n > 5", Decision::NoMatch),
        // An unlowered conjunct may report a diagnostic, so nothing after it
        // can exclude the record; before it, a non-match short-circuits.
        ("k = \"b\" && length(k) > 0", Decision::NoMatch),
        ("length(k) > 0 && k = \"b\"", Decision::Undecided),
        ("k = \"a\" && length(k) > 0", Decision::Undecided),
        // A disjunction with an unlowered part never excludes.
        ("k = \"b\" || length(k) > 5", Decision::Undecided),
        ("k = \"a\" || length(k) > 5", Decision::Match),
        // Nested groups follow the same rules.
        ("(k = \"b\" || n = 3) && length(k) > 0", Decision::NoMatch),
        // A missing property is null.
        ("missing = \"a\" && k = \"b\"", Decision::NoMatch),
        ("missing = \"a\" && k = \"a\"", Decision::NoMatch),
        ("missing != \"a\" && k = \"a\"", Decision::Match),
        ("missing = null", Decision::Match),
        // The evaluator also finds keys by normalized name.
        ("K = \"a\"", Decision::Match),
        ("startswith(K, \"a\")", Decision::Match),
    ] {
        assert_eq!(check(source, &note), expected, "{source}");
    }
}

#[test]
fn only_plain_strings_and_finite_numbers_lower() {
    for source in [
        "k = \"2026-01-01\"",
        "k = \"1 day\"",
        "k = date(\"2026-01-01\")",
        "this.k = \"a\"",
        "note.k = \"a\"",
        "file.size = 1",
        "k.length = 1",
        "k = n",
        "!(k = \"a\")",
        // Links compare by the note they resolve to, which needs the lookup.
        "k = [[a]]",
        "k != [[folder/a|A]]",
        "contains(k, [[a]])",
        "startswith(k, [[a]])",
    ] {
        let expr = Parser::new(source).unwrap().parse().unwrap();
        assert!(!Predicate::lower_dataview(&expr).is_useful(), "{source}");
    }
}

#[test]
fn json_paths_select_exact_keys_with_any_spelling() {
    let note = note(
        json!({"due date": "a", "quo\"te": "b", "back\\slash": "c", "a.b": "d"}),
        "n.md",
        "n",
        "md",
    );
    for (source, expected) in [
        (r#"note["due date"] = "a""#, Decision::Match),
        (r#"note["quo\"te"] = "b""#, Decision::Match),
        (r#"note["back\\slash"] != "c""#, Decision::NoMatch),
        (r#"note["a.b"] = "x""#, Decision::NoMatch),
        (r#"startswith(note["due date"], "a")"#, Decision::Match),
    ] {
        let expr = Parser::new(source).unwrap().parse().unwrap();
        assert!(Predicate::lower_dataview(&expr).is_useful(), "{source}");
        assert_eq!(check(source, &note), expected, "{source}");
    }
    for (key, literal) in [("quo\"te", "b"), ("back\\slash", "c"), ("a.b", "d")] {
        let predicate = Predicate::Atom(Atom {
            field: Field::Property(key.to_string()),
            comparison: Comparison::Equal,
            literal: Literal::Text(literal.to_string()),
        });
        assert!(sql_possible(&predicate, &note), "{key}");
        let mismatch = Predicate::Atom(Atom {
            field: Field::Property(key.to_string()),
            comparison: Comparison::Equal,
            literal: Literal::Text("other".to_string()),
        });
        assert!(!sql_possible(&mismatch, &note), "{key}");
    }
}

#[test]
fn dialects_combine_conjunctions_by_their_own_rules() {
    let atom = |key: &str, literal: Literal| {
        Predicate::Atom(Atom {
            field: Field::Property(key.to_string()),
            comparison: Comparison::Equal,
            literal,
        })
    };
    // `a` decides a non-match in both dialects; `b` is undecided in both.
    let predicate = Predicate::All(vec![
        atom("a", Literal::Text("x".to_string())),
        atom("b", Literal::Text("x".to_string())),
    ]);
    let properties = json!({"a": "y"});
    let record = RecordValues {
        properties: &properties,
        path: "n.md",
        name: "n",
        ext: "md",
    };
    // Dataview short-circuits on the decided non-match; CEL leaves every
    // conjunction with an undecided atom to CEL.
    assert_eq!(
        predicate.decide(Dialect::Dataview, &record),
        Decision::NoMatch
    );
    assert_eq!(predicate.decide(Dialect::Cel, &record), Decision::Undecided);
    // CEL decides only exact types: an integer literal against a number with
    // a fraction, or a string with NUL, stays undecided.
    let properties = json!({"n": 2.5, "s": "a\u{0}b", "i": 3});
    let record = RecordValues {
        properties: &properties,
        path: "n.md",
        name: "n",
        ext: "md",
    };
    assert_eq!(
        atom("n", Literal::Integer(2)).decide(Dialect::Cel, &record),
        Decision::Undecided
    );
    assert_eq!(
        atom("s", Literal::Text("a".to_string())).decide(Dialect::Cel, &record),
        Decision::Undecided
    );
    assert_eq!(
        atom("i", Literal::Integer(3)).decide(Dialect::Cel, &record),
        Decision::Match
    );
    // Dataview does not lower CEL integers.
    assert_eq!(
        atom("i", Literal::Integer(3)).decide(Dialect::Dataview, &record),
        Decision::Undecided
    );
}

#[test]
fn dataview_prefix_atoms_agree_with_the_evaluator_and_sql() {
    let prefixes = ["", "a", "é", "2026", "[[", "%", "_", "A"];
    for value in values() {
        let properties = value.map_or_else(|| json!({}), |value| json!({ "k": value }));
        let note = note(properties, "folder/%_é.md", "%_é", "md");
        for prefix in prefixes {
            check(&format!("startswith(k, \"{prefix}\")"), &note);
        }
    }
    for (path, name, ext) in [("folder/n.md", "n", "md"), ("Folder%/a_b.md", "a_b", "md")] {
        let note = note(json!({}), path, name, ext);
        for field in ["file.path", "file.name", "file.ext"] {
            for prefix in [
                "", "folder/", "Folder", "folder%", "Folder%/", "a_", "a%", "m",
            ] {
                check(&format!("startswith({field}, \"{prefix}\")"), &note);
            }
        }
    }
    let note = note(json!({"k": "abc"}), "folder/n.md", "n", "md");
    assert_eq!(check("startswith(k, \"ab\")", &note), Decision::Match);
    assert_eq!(check("startswith(k, \"AB\")", &note), Decision::NoMatch);
    // LIKE wildcards are literal characters.
    assert_eq!(
        check("startswith(file.path, \"f%\")", &note),
        Decision::NoMatch
    );
}

#[test]
fn dataview_contains_atoms_agree_with_the_evaluator_and_sql() {
    let mut decided = 0;
    let mut extra = values();
    extra.extend(
        [
            json!(["task", "other"]),
            json!(["tasks"]),
            json!([["nested task"]]),
            json!({"task": 1}),
            json!("my task list"),
            json!([1, "task"]),
        ]
        .into_iter()
        .map(Some),
    );
    for value in extra {
        let properties = value.map_or_else(|| json!({}), |value| json!({ "k": value }));
        let note = note(properties, "folder/n.md", "n", "md");
        for needle in ["task", "", "a", "1", "é", "2026-01-01"] {
            for source in [
                format!("contains(k, \"{needle}\")"),
                format!("contains(K, \"{needle}\")"),
                format!("!contains(k, \"{needle}\")"),
                format!("contains(k, \"{needle}\") && k != null"),
            ] {
                if check(&source, &note) != Decision::Undecided {
                    decided += 1;
                }
            }
        }
    }
    assert!(decided > 300, "{decided}");
    let note = note(json!({"tags": ["task", "x"]}), "n.md", "n", "md");
    assert_eq!(check("contains(tags, \"task\")", &note), Decision::Match);
    assert_eq!(check("contains(tags, \"nope\")", &note), Decision::NoMatch);
    assert_eq!(
        check("contains(missing, \"task\")", &note),
        Decision::NoMatch
    );
    // File fields and non-literal needles stay with the evaluator.
    assert_eq!(
        check("contains(file.path, \"n\")", &note),
        Decision::Undecided
    );
    assert_eq!(check("contains(tags, tags)", &note), Decision::Undecided);
}

#[test]
fn total_predicates_are_the_ones_that_decide_every_object() {
    let total = |source: &str| {
        Predicate::lower_dataview(&Parser::new(source).unwrap().parse().unwrap()).is_total()
    };
    for source in [
        "type = \"task\" && status = \"open\"",
        "k != null || k = true",
        "contains(tags, \"x\")",
        "startswith(file.path, \"a/\")",
        "file.folder = \"a\"",
    ] {
        assert!(total(source), "{source}");
    }
    for source in [
        // Numbers meet date-like strings; lists have no prefix.
        "priority > 2",
        "startswith(k, \"a\")",
        "contains(file.path, \"a\")",
        "length(k) > 2",
        "type = \"task\" && length(k) > 2",
    ] {
        assert!(!total(source), "{source}");
    }
}
