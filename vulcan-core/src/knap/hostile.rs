//! Hostile input: templates and data that would overflow the stack or take
//! quadratic time if the parser or the budget let them. Each case asserts
//! its outcome and that it finishes well within a generous time bound, at a
//! size where the quadratic behaviour would take many seconds.

use std::time::{Duration, Instant};

use super::*;

/// Far above the linear cost of any case in a debug build.
const FAST: Duration = Duration::from_secs(3);

fn timed(name: &str, run: impl FnOnce() -> RenderResult) -> RenderResult {
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed();
    assert!(elapsed < FAST, "{name} took {elapsed:?}");
    result
}

/// Default limits but enough operations for tens of thousands of tags, so
/// the cases measure the parser and the output check, not the budget.
fn roomy() -> Engine {
    Engine::default().with_limits(Limits {
        max_operations: 10_000_000,
        ..Limits::default()
    })
}

fn codes(result: &RenderResult) -> Vec<ErrorCode> {
    result.errors.iter().map(|error| error.code).collect()
}

fn string_variable(name: &str, value: String) -> Map {
    let mut map = Map::new();
    map.insert(name.to_owned(), Value::from(value));
    map
}

fn with_items(mut map: Map, count: usize) -> Map {
    let items = (0..count).map(value::count).collect();
    map.insert("items".to_owned(), Value::array(items));
    map
}

/// Left-deep chains nest without recursing in the parser; at 100,000 links
/// they must stop at the depth limit instead of building a tree whose
/// recursive drop would overflow a 2 MiB stack (tokio's blocking threads).
#[test]
fn long_chains_fail_the_depth_limit_on_a_small_stack() {
    const LINKS: usize = 100_000;
    let templates = [
        ("filters", format!("{{{{ a{} }}}}", " | f".repeat(LINKS))),
        (
            "dotted token",
            format!("{{{{ (a){} }}}}", ".b".repeat(LINKS)),
        ),
        (
            "dot members",
            format!("{{{{ (a){} }}}}", ".b ".repeat(LINKS)),
        ),
        ("brackets", format!("{{{{ a{} }}}}", "[0]".repeat(LINKS))),
        ("or", format!("{{{{ a{} }}}}", " or a".repeat(LINKS))),
        ("and", format!("{{{{ a{} }}}}", " and a".repeat(LINKS))),
        ("fallbacks", format!("{{{{ a{} }}}}", " ?? a".repeat(LINKS))),
        ("not", format!("{{{{ {}a }}}}", "not ".repeat(LINKS))),
        (
            "parentheses",
            format!("{{{{ {}a{} }}}}", "(".repeat(LINKS), ")".repeat(LINKS)),
        ),
        ("nested if", "{% if a %}".repeat(LINKS)),
        (
            "filter in set",
            format!("{{% set x = a{} %}}", " | f".repeat(LINKS)),
        ),
    ];
    let worker = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            for (name, template) in templates {
                let result = timed(name, || render(&template, &Map::new()));
                assert_eq!(codes(&result), [ErrorCode::LimitExceeded], "{name}");
                assert_eq!(result.errors[0].message, "Template exceeded maxDepth");
                assert_eq!(result.output, "", "{name}");
            }
        })
        .expect("spawn");
    worker.join().expect("no stack overflow");
}

#[test]
fn joined_identifier_names_parse_in_linear_time() {
    // 980 KB, within max_template_length.
    let template = "{{a b}}".repeat(140_000);
    let vars = string_variable("a b", "x".to_owned());
    let result = timed("joined names", || roomy().render(&template, &vars));
    assert!(result.errors.is_empty(), "{:?}", result.errors.first());
    assert_eq!(result.output.len(), 140_000);
}

#[test]
fn output_length_is_tracked_not_recounted() {
    // Over 5 MB of UTF-8 but under 5,000,000 UTF-16 code units, so every
    // check falls back from bytes to code units.
    let mut vars = string_variable("s", "中".repeat(1_700_000));
    vars.insert("x".to_owned(), Value::from("a"));
    let template = format!("{{{{s}}}}{}", "{{x}}".repeat(30_000));
    let result = timed("large non-ASCII output", || {
        roomy().render(&template, &vars)
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(utf16_len(&result.output), 1_730_000);
}

#[test]
fn searching_a_large_string_in_a_loop_runs_out_of_operations() {
    let vars = with_items(string_variable("s", "A".repeat(1_000_000)), 12_000);
    let template = r#"{% for i in items %}{% if s contains "zz" %}x{% endif %}{% endfor %}"#;
    let result = timed("contains in a loop", || render(template, &vars));
    assert_eq!(codes(&result), [ErrorCode::LimitExceeded]);
    assert_eq!(result.errors[0].message, "Template exceeded maxOperations");
}

#[test]
fn reading_and_comparing_large_strings_in_a_loop_runs_out_of_operations() {
    let vars = with_items(string_variable("s", "A".repeat(1_000_000)), 12_000);
    let templates = [
        "{% for i in items %}{% if s == t %}{% endif %}{% endfor %}",
        "{% for i in items %}{% if s > 1 %}{% endif %}{% endfor %}",
        "{% for i in items %}{% if s.length > 1 %}{% endif %}{% endfor %}",
        "{% for i in items %}{% if items == 1 %}{% endif %}{% endfor %}",
        "{% for i in items %}{% if items contains 99999 %}{% endif %}{% endfor %}",
    ];
    for template in templates {
        let result = timed(template, || render(template, &vars));
        assert_eq!(codes(&result), [ErrorCode::LimitExceeded], "{template}");
    }
}

/// Strings are shared, so reading one is free however large it is: a page
/// read many times renders as upstream renders it, and loops that only read
/// large strings stay within the step count.
#[test]
fn reading_large_strings_costs_no_operations() {
    let content = "A".repeat(1_000_000);
    let vars = string_variable("content", content.clone());
    let template =
        "{{ content }}".repeat(4) + &"{% if content %}{% set c = content %}{% endif %}".repeat(25);
    let result = timed("repeated reads", || render(&template, &vars));
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.output, content.repeat(4));

    let mut vars = with_items(Map::new(), 300);
    vars.insert(
        "big".to_owned(),
        Value::array(vec![Value::from("A".repeat(4_400_000))]),
    );
    let template = "{% for x in big %}{% for i in items %}{% for y in big %}\
                    {% set z = y %}{% if x %}{% endif %}{% endfor %}{% endfor %}{% endfor %}";
    let result = timed("nested loops over a large string", || {
        render(template, &vars)
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
}

#[test]
fn a_large_string_iterable_is_charged_before_each_parse() {
    // Reads as an array until the end, where it is not one.
    let vars = with_items(string_variable("s", "[1,".repeat(300_000)), 12_000);
    let template = "{% for i in items %}{% for y in s %}{% endfor %}{% endfor %}";
    let result = timed("string iterable", || render(template, &vars));
    assert_eq!(codes(&result).last(), Some(&ErrorCode::LimitExceeded));
    assert!(result.errors.len() < 1_000, "{}", result.errors.len());
}

/// Filters charge the work they do on their input and check what they build
/// as it grows, so a filter over a large value fails fast rather than
/// building far more than `max_value_length` or looping for minutes.
#[test]
#[allow(clippy::too_many_lines)]
fn filters_over_large_values_fail_fast() {
    let lines = "a\n".repeat(100_000);
    let commas = "a,".repeat(500_000);
    let items: Vec<Value> = (0..40_000)
        .map(|index| Value::from(format!("item {}", 40_000 - index)))
        .collect();
    let mut vars = string_variable("s", "a".repeat(1_000_000));
    vars.insert("lines".to_owned(), Value::from(lines));
    vars.insert("commas".to_owned(), Value::from(commas));
    vars.insert("many".to_owned(), Value::array(items));
    vars.insert("short".to_owned(), Value::from("a".repeat(40)));
    vars.insert("digits".to_owned(), Value::from("1 ".repeat(200_000)));
    vars.insert("fields".to_owned(), Value::from("D ".repeat(200_000)));
    vars.insert("day".to_owned(), Value::from("2024-12-01"));
    vars.insert("stamps".to_owned(), Value::from("x".repeat(500_000)));
    let mut wide: Vec<Value> = vec![Value::from("w".repeat(100_000))];
    wide.extend((0..20_000).map(|_| Value::from("x")));
    vars.insert("wide".to_owned(), Value::array(wide));
    // 90 levels of arrays around 40,000 lines: each line gets a 180-byte
    // prefix.
    let mut deep = Value::from("line\n".repeat(40_000));
    for _ in 0..90 {
        deep = Value::array(vec![deep]);
    }
    vars.insert(
        "deep".to_owned(),
        Value::array(vec![deep, Value::from(1.0)]),
    );
    let cases = [
        // Growth past max_value_length stops while building.
        (
            "replace growth",
            r#"{{ s | replace:"a":"bbbbbbbbbb" }}"#,
            ErrorCode::LimitExceeded,
        ),
        (
            "regex growth",
            r#"{{ s | replace:"/a/g":"$&$&$&$&$&$&" }}"#,
            ErrorCode::LimitExceeded,
        ),
        (
            "indent growth",
            "{{ lines | indent:1000 }}",
            ErrorCode::LimitExceeded,
        ),
        // One wide cell pads every row of a pretty table to its width.
        (
            "table padding",
            "{{ wide | table_pretty }}",
            ErrorCode::LimitExceeded,
        ),
        (
            "blockquote nesting",
            "{{ deep | blockquote }}",
            ErrorCode::LimitExceeded,
        ),
        // Results with many entries exceed the step count.
        (
            "split entries",
            r#"{{ commas | split:"," }}"#,
            ErrorCode::LimitExceeded,
        ),
        // Each part is charged before it is allocated.
        (
            "split characters",
            "{{ commas | split }}",
            ErrorCode::LimitExceeded,
        ),
        (
            "regex split entries",
            r#"{{ commas | split:"[,]" }}"#,
            ErrorCode::LimitExceeded,
        ),
        // Repeated scans of a large input exceed the step count.
        (
            "replace in a loop",
            r#"{% for i in items %}{{ s | replace:"zz":"y" }}{% endfor %}"#,
            ErrorCode::LimitExceeded,
        ),
        (
            "case conversion in a loop",
            "{% for i in items %}{{ s | kebab | length }}{% endfor %}",
            ErrorCode::LimitExceeded,
        ),
        (
            "sort in a loop",
            "{% for i in items %}{{ many | sort | length }}{% endfor %}",
            ErrorCode::LimitExceeded,
        ),
        (
            "join in a loop",
            "{% for i in items %}{{ many | join | length }}{% endfor %}",
            ErrorCode::LimitExceeded,
        ),
        (
            "map in a loop",
            "{% for i in items %}{{ many | map:x => \"${x}!\" | length }}{% endfor %}",
            ErrorCode::LimitExceeded,
        ),
        // Each field of a strict input format searches the input again.
        (
            "strict parse fields",
            "{{ digits | date:(\"YYYY\", fields) }}",
            ErrorCode::LimitExceeded,
        ),
        // Thirteen characters for each `x` of the format.
        (
            "date format growth",
            "{{ day | date:stamps }}",
            ErrorCode::LimitExceeded,
        ),
        // A catastrophic pattern fails the filter instead of hanging.
        (
            "backtracking",
            r#"{{ short | replace:"/(a+)+\\1b/":"x" }}"#,
            ErrorCode::FilterError,
        ),
    ];
    let vars = with_items(vars, 12_000);
    for (name, template, code) in cases {
        let result = timed(name, || render(template, &vars));
        assert_eq!(
            codes(&result).last(),
            Some(&code),
            "{name}: {:?}",
            result.errors
        );
    }
}

/// Regular expressions stay linear where JavaScript's are: a word boundary
/// keeps a pattern on the linear engine, so a search of a large page
/// without a match succeeds, and look-behind of variable length, whose work
/// the backtracking engine's limit does not count, is refused at once.
#[test]
fn regular_expressions_do_not_go_quadratic() {
    let prose = "The quick brown fox jumps over the lazy dog. ".repeat(23_000);
    let mut vars = string_variable("prose", prose.clone());
    vars.insert("a".to_owned(), Value::from("a".repeat(100_000)));
    let result = timed("word boundaries", || {
        roomy().render(r#"{{ prose | replace:"/\\bzebra\\b/g":"cat" }}"#, &vars)
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(result.output, prose);
    let result = timed("look-ahead", || {
        roomy().render(
            r#"{{ prose | replace:"/zebra(?=s)/g":"cat" | length }}"#,
            &vars,
        )
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    let result = timed("variable look-behind", || {
        render(r#"{{ a | replace:"/(?<=a+)b/":"x" }}"#, &vars)
    });
    assert_eq!(codes(&result), [ErrorCode::FilterError]);
    assert!(
        result.errors[0].message.contains("look-behind"),
        "{}",
        result.errors[0].message
    );
}
