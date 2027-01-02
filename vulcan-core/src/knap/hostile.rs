//! Hostile input: templates and data that would overflow the stack or take
//! quadratic time if the parser or the budget let them. Each case asserts
//! its outcome, which for the budget's cases names the limit that counted
//! the work (operations or value length), so the assertion does not depend
//! on the machine. A generous time bound only catches a hang: the cases run
//! in well under a second in a debug build, at sizes where the quadratic
//! behaviour would take minutes.

use std::time::{Duration, Instant};

use super::*;

/// A hang, not a slow machine: ten times the slowest case in a debug
/// build, scaled further on slow runners.
fn hang_bound() -> Duration {
    vulcan_test_support::patient(Duration::from_secs(10))
}

fn timed(name: &str, run: impl FnOnce() -> RenderResult) -> RenderResult {
    let start = Instant::now();
    let result = run();
    let elapsed = start.elapsed();
    assert!(elapsed < hang_bound(), "{name} took {elapsed:?}");
    result
}

const MAX_OPERATIONS: &str = "Template exceeded maxOperations";
const MAX_VALUE_LENGTH: &str = "Template exceeded maxValueLength";

/// Renders `template` and asserts that the render ended with `code`, and
/// for a limit, that `limit` is the one that stopped it.
fn stops(name: &str, template: &str, vars: &Map, code: ErrorCode, limit: Option<&str>) {
    let result = timed(name, || render(template, vars));
    let last = result.errors.last();
    assert_eq!(
        last.map(|error| error.code),
        Some(code),
        "{name}: {:?}",
        result.errors
    );
    if let (Some(limit), Some(error)) = (limit, last) {
        assert_eq!(error.message, limit, "{name}");
    }
    assert_eq!(result.output, "", "{name}");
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
const LINKS: usize = 100_000;

fn fails_the_depth_limit_on_a_small_stack(name: &'static str, template: String) {
    let worker = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let result = timed(name, || render(&template, &Map::new()));
            assert_eq!(codes(&result), [ErrorCode::LimitExceeded], "{name}");
            assert_eq!(result.errors[0].message, "Template exceeded maxDepth");
            assert_eq!(result.output, "", "{name}");
        })
        .expect("spawn");
    worker.join().expect("no stack overflow");
}

macro_rules! depth_case {
    ($test:ident, $template:expr) => {
        #[test]
        fn $test() {
            fails_the_depth_limit_on_a_small_stack(stringify!($test), $template);
        }
    };
}

depth_case!(
    long_filter_chains_fail_the_depth_limit,
    format!("{{{{ a{} }}}}", " | f".repeat(LINKS))
);
depth_case!(
    long_dotted_tokens_fail_the_depth_limit,
    format!("{{{{ (a){} }}}}", ".b".repeat(LINKS))
);
depth_case!(
    long_member_chains_fail_the_depth_limit,
    format!("{{{{ (a){} }}}}", ".b ".repeat(LINKS))
);
depth_case!(
    long_bracket_chains_fail_the_depth_limit,
    format!("{{{{ a{} }}}}", "[0]".repeat(LINKS))
);
depth_case!(
    long_or_chains_fail_the_depth_limit,
    format!("{{{{ a{} }}}}", " or a".repeat(LINKS))
);
depth_case!(
    long_and_chains_fail_the_depth_limit,
    format!("{{{{ a{} }}}}", " and a".repeat(LINKS))
);
depth_case!(
    long_fallback_chains_fail_the_depth_limit,
    format!("{{{{ a{} }}}}", " ?? a".repeat(LINKS))
);
depth_case!(
    long_not_chains_fail_the_depth_limit,
    format!("{{{{ {}a }}}}", "not ".repeat(LINKS))
);
depth_case!(
    deep_parentheses_fail_the_depth_limit,
    format!("{{{{ {}a{} }}}}", "(".repeat(LINKS), ")".repeat(LINKS))
);
depth_case!(
    deeply_nested_ifs_fail_the_depth_limit,
    "{% if a %}".repeat(LINKS)
);
depth_case!(
    long_filter_chains_in_set_fail_the_depth_limit,
    format!("{{% set x = a{} %}}", " | f".repeat(LINKS))
);

#[test]
fn joined_identifier_names_parse_in_linear_time() {
    // 490 KB: a rewrite of the token array per tag would take minutes.
    let template = "{{a b}}".repeat(70_000);
    let vars = string_variable("a b", "x".to_owned());
    let result = timed("joined names", || roomy().render(&template, &vars));
    assert!(result.errors.is_empty(), "{:?}", result.errors.first());
    assert_eq!(result.output.len(), 70_000);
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

fn loops_over_a_large_string_run_out_of_operations(template: &str) {
    let vars = with_items(string_variable("s", "A".repeat(1_000_000)), 12_000);
    let result = timed(template, || render(template, &vars));
    assert_eq!(codes(&result), [ErrorCode::LimitExceeded], "{template}");
    assert_eq!(result.errors[0].message, MAX_OPERATIONS, "{template}");
}

#[test]
fn comparing_a_large_string_in_a_loop_runs_out_of_operations() {
    loops_over_a_large_string_run_out_of_operations(
        "{% for i in items %}{% if s == t %}{% endif %}{% endfor %}",
    );
}

#[test]
fn converting_a_large_string_in_a_loop_runs_out_of_operations() {
    loops_over_a_large_string_run_out_of_operations(
        "{% for i in items %}{% if s > 1 %}{% endif %}{% endfor %}",
    );
}

#[test]
fn measuring_a_large_string_in_a_loop_runs_out_of_operations() {
    loops_over_a_large_string_run_out_of_operations(
        "{% for i in items %}{% if s.length > 1 %}{% endif %}{% endfor %}",
    );
}

#[test]
fn comparing_a_large_collection_in_a_loop_runs_out_of_operations() {
    loops_over_a_large_string_run_out_of_operations(
        "{% for i in items %}{% if items == 1 %}{% endif %}{% endfor %}",
    );
}

#[test]
fn searching_a_large_collection_in_a_loop_runs_out_of_operations() {
    loops_over_a_large_string_run_out_of_operations(
        "{% for i in items %}{% if items contains 99999 %}{% endif %}{% endfor %}",
    );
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
/// as it grows, so a filter over a large value fails at a limit rather than
/// building far more than `max_value_length` or looping for minutes. One
/// test per case, each building only its own data.
fn vars(entries: Vec<(&str, Value)>) -> Map {
    let mut map = Map::new();
    for (name, value) in entries {
        map.insert(name.to_owned(), value);
    }
    with_items(map, 12_000)
}

fn megabyte() -> Value {
    Value::from("a".repeat(1_000_000))
}

fn many_items() -> Value {
    Value::array(
        (0..40_000)
            .map(|index| Value::from(format!("item {}", 40_000 - index)))
            .collect(),
    )
}

fn commas() -> Value {
    Value::from("a,".repeat(500_000))
}

/// 60,000 matches, each replaced by 100 characters: fewer matches than
/// operations, so the growth is what stops it.
#[test]
fn replace_growth_stops_at_the_value_length() {
    let hundred = "b".repeat(100);
    let vars = vars(vec![
        ("s", Value::from("a".repeat(60_000))),
        ("with", Value::from(format!("\"a\":\"{hundred}\""))),
        ("regex", Value::from(format!("\"/a/g\":\"$&{hundred}\""))),
    ]);
    stops(
        "replace",
        "{{ s | replace:with }}",
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_VALUE_LENGTH),
    );
    stops(
        "regex replace",
        "{{ s | replace:regex }}",
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_VALUE_LENGTH),
    );
}

/// A replacement per character of a large input costs a step each.
#[test]
fn replacing_every_character_runs_out_of_operations() {
    let vars = vars(vec![("s", megabyte())]);
    let template = r#"{{ s | replace:"a":"b" | length }}"#;
    stops(
        "replace",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_OPERATIONS),
    );
}

#[test]
fn indent_growth_stops_at_the_value_length() {
    let vars = vars(vec![("lines", Value::from("a\n".repeat(100_000)))]);
    let template = "{{ lines | indent:1000 }}";
    stops(
        "indent",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_VALUE_LENGTH),
    );
}

/// One wide cell pads every row of a pretty table to its width.
#[test]
fn table_padding_stops_at_the_value_length() {
    let mut wide: Vec<Value> = vec![Value::from("w".repeat(100_000))];
    wide.extend((0..20_000).map(|_| Value::from("x")));
    let vars = vars(vec![("wide", Value::array(wide))]);
    let template = "{{ wide | table_pretty }}";
    stops(
        "table",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_VALUE_LENGTH),
    );
}

/// 90 levels of arrays around 40,000 lines: each line gets a 180-byte
/// prefix.
#[test]
fn blockquote_nesting_stops_at_the_value_length() {
    let mut deep = Value::from("line\n".repeat(40_000));
    for _ in 0..90 {
        deep = Value::array(vec![deep]);
    }
    let vars = vars(vec![("deep", Value::array(vec![deep, Value::from(1.0)]))]);
    let template = "{{ deep | blockquote }}";
    stops(
        "blockquote",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_VALUE_LENGTH),
    );
}

/// Results with many entries exceed the step count; each part is charged
/// before it is allocated.
#[test]
fn split_entries_run_out_of_operations() {
    let vars = vars(vec![("commas", commas())]);
    for template in [
        r#"{{ commas | split:"," }}"#,
        "{{ commas | split }}",
        r#"{{ commas | split:"[,]" }}"#,
    ] {
        stops(
            template,
            template,
            &vars,
            ErrorCode::LimitExceeded,
            Some(MAX_OPERATIONS),
        );
    }
}

/// Repeated scans of a large input exceed the step count.
#[test]
fn scans_in_a_loop_run_out_of_operations() {
    let vars = vars(vec![("s", megabyte())]);
    for template in [
        r#"{% for i in items %}{{ s | replace:"zz":"y" | length }}{% endfor %}"#,
        "{% for i in items %}{{ s | kebab | length }}{% endfor %}",
    ] {
        stops(
            template,
            template,
            &vars,
            ErrorCode::LimitExceeded,
            Some(MAX_OPERATIONS),
        );
    }
}

#[test]
fn collection_filters_in_a_loop_run_out_of_operations() {
    let vars = vars(vec![("many", many_items())]);
    for template in [
        "{% for i in items %}{{ many | sort | length }}{% endfor %}",
        "{% for i in items %}{{ many | join | length }}{% endfor %}",
        "{% for i in items %}{{ many | map:x => \"${x}!\" | length }}{% endfor %}",
    ] {
        stops(
            template,
            template,
            &vars,
            ErrorCode::LimitExceeded,
            Some(MAX_OPERATIONS),
        );
    }
}

/// Each field of a strict input format searches the input again.
#[test]
fn strict_date_parsing_runs_out_of_operations() {
    let vars = vars(vec![
        ("digits", Value::from("1 ".repeat(200_000))),
        ("fields", Value::from("D ".repeat(200_000))),
    ]);
    let template = "{{ digits | date:(\"YYYY\", fields) }}";
    stops(
        "strict parse",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_OPERATIONS),
    );
}

/// Each token of a format is a match, charged a step.
#[test]
fn long_date_formats_run_out_of_operations() {
    let vars = vars(vec![
        ("day", Value::from("2024-12-01")),
        ("stamps", Value::from("x".repeat(500_000))),
    ]);
    let template = "{{ day | date:stamps }}";
    stops(
        "date format",
        template,
        &vars,
        ErrorCode::LimitExceeded,
        Some(MAX_OPERATIONS),
    );
}

/// A catastrophic pattern fails the filter instead of hanging.
#[test]
fn catastrophic_backtracking_fails_the_filter() {
    let vars = vars(vec![("short", Value::from("a".repeat(40)))]);
    let template = r#"{{ short | replace:"/(a+)+\\1b/":"x" }}"#;
    stops(
        "backtracking",
        template,
        &vars,
        ErrorCode::FilterError,
        None,
    );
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

/// fancy-regex does work at every start position that its backtracking
/// limit does not count, so a pattern that needs it (look-around of any
/// kind, backreferences) searches at most 32 KiB of text and refuses
/// anything larger.
const QUADRATIC_PATTERNS: [&str; 4] = [
    "(?<=x).*zebra",
    "(x)\\1.*zebra",
    "(?<=x)[^z]*zebra",
    "(?=x).*zebra",
];

/// `replace` and `split` with `pattern` over `length` x's, the patterns
/// passed in variables so no template escaping touches them.
fn backtracking_search(pattern: &str, length: usize, split: bool) -> RenderResult {
    let vars = vars(vec![
        ("x", Value::from("x".repeat(length))),
        ("pair", Value::from(format!("\"/{pattern}/g\":\"y\""))),
        ("pattern", Value::from(pattern)),
    ]);
    let template = if split {
        "{{ x | replace:pair | length }}|{{ x | split:pattern | length }}"
    } else {
        "{{ x | replace:pair | length }}"
    };
    timed(pattern, || render(template, &vars))
}

/// Small enough for an unoptimized build; the release-only test below runs
/// them at the limit.
#[test]
fn backtracking_patterns_run_on_small_texts() {
    for pattern in QUADRATIC_PATTERNS {
        let result = backtracking_search(pattern, 2 * 1024, true);
        assert!(result.errors.is_empty(), "{pattern}: {:?}", result.errors);
        assert_eq!(result.output, format!("{}|1", 2 * 1024), "{pattern}");
    }
}

/// A billion character visits each: about 0.7 s in a release build, but
/// 11–16 s unoptimized, past the hang bound, so this runs in release only:
///
/// `cargo test -p vulcan-core --release --lib knap::hostile`
///
/// (A release build does not ignore it, so no `--ignored` is needed; that
/// flag would select nothing there.)
#[test]
#[cfg_attr(debug_assertions, ignore = "quadratic by design; run with --release")]
fn backtracking_patterns_finish_on_32_kib() {
    for pattern in QUADRATIC_PATTERNS {
        let result = backtracking_search(pattern, 32 * 1024, false);
        assert!(result.errors.is_empty(), "{pattern}: {:?}", result.errors);
        assert_eq!(result.output, (32 * 1024).to_string(), "{pattern}");
    }
}

#[test]
fn backtracking_patterns_refuse_more_than_32_kib() {
    for pattern in QUADRATIC_PATTERNS {
        let result = backtracking_search(pattern, 32 * 1024 + 1, true);
        assert_eq!(
            codes(&result),
            [ErrorCode::FilterError, ErrorCode::FilterError],
            "{pattern}"
        );
        for error in &result.errors {
            assert!(
                error.message.ends_with(
                    "a pattern with look-around or backreferences runs on at most 32 KiB of text"
                ),
                "{pattern}: {}",
                error.message
            );
        }
    }
}

/// Each search is charged for the quadratic work it may do, so a loop of
/// them stops at the operation budget, and the error says why. An 8 KiB
/// search costs about 4,000 operations, most of a 5,000 budget, so the
/// second search is the one that exhausts it.
#[test]
fn backtracking_searches_in_a_loop_run_out_of_operations() {
    // Fifty iterations, not the shared helper's 12,000, whose entries
    // alone would use a small budget before the loop starts.
    let mut vars = with_items(Map::new(), 50);
    vars.insert("x".to_owned(), Value::from("x".repeat(8 * 1024)));
    vars.insert("pair".to_owned(), Value::from("\"/(?=x).*zebra/g\":\"y\""));
    let engine = Engine::default().with_limits(Limits {
        max_operations: 5_000,
        ..Limits::default()
    });
    let template = "{% for i in items %}{{ x | replace:pair | length }}{% endfor %}";
    let result = timed("loop", || engine.render(template, &vars));
    assert_eq!(codes(&result), [ErrorCode::LimitExceeded]);
    assert_eq!(
        result.errors[0].message,
        "a pattern with look-around or backreferences on 8 KiB of text used the operation \
         budget; raise [data_templates] max_operations or shorten the text"
    );
}

/// Look-ahead on ordinary notes works within the limit.
#[test]
fn look_ahead_on_ordinary_text_succeeds() {
    for length in [8 * 1024, 30 * 1024] {
        let prose: String = "The quick brown fox jumps over the lazy dog. "
            .repeat(length / 45 + 1)
            .chars()
            .take(length)
            .collect();
        let vars = vars(vec![("prose", Value::from(prose))]);
        let result = timed("look-ahead", || {
            render(
                r#"{{ prose | replace:"/ (?=\w*x)/g":"_" | length }}"#,
                &vars,
            )
        });
        assert!(result.errors.is_empty(), "{length}: {:?}", result.errors);
    }
}

/// The look-aheads that scan to the end of the text from every position
/// are refused on a large page.
#[test]
fn look_ahead_across_a_large_page_is_refused() {
    let prose = "The quick brown fox jumps over the lazy dog. ".repeat(23_000);
    let vars = vars(vec![
        ("prose", Value::from(prose)),
        ("a", Value::from("a".repeat(1_000_000))),
    ]);
    for template in [
        r#"{{ a | replace:"/(?=a*b)a/g":"x" }}"#,
        r#"{{ prose | replace:"/(?=.*zebra)the/g":"a" }}"#,
        r#"{{ prose | replace:"/zebra(?=s)/g":"a" }}"#,
    ] {
        let result = timed(template, || render(template, &vars));
        assert_eq!(codes(&result), [ErrorCode::FilterError], "{template}");
        assert!(
            result.errors[0].message.contains("at most 32 KiB"),
            "{template}"
        );
    }
}

/// The built-in patterns of `strip_md` and `hard_break` run on the linear
/// engine, so large texts are fine.
#[test]
fn built_in_patterns_are_not_limited_to_32_kib() {
    // 110 KB, well over the 32 KiB limit.
    let text = "**bold** _it_ ~sub~ line  \nnext line\n".repeat(3_000);
    let vars = vars(vec![("text", Value::from(text))]);
    let result = timed("built-ins", || {
        render(
            "{{ text | strip_md | length }}|{{ text | hard_break | length }}",
            &vars,
        )
    });
    assert!(result.errors.is_empty(), "{:?}", result.errors);
}
