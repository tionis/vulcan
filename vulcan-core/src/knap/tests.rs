//! Engine-level tests: custom filters, diagnostics with positions, and
//! limits. Expected results were checked against upstream's engine at the
//! pin with equivalent filters.

use super::*;

fn variables(json: &str) -> Map {
    match Value::from_json(json).expect("valid JSON") {
        Value::Object(map) => (*map).clone(),
        _ => panic!("variables must be an object"),
    }
}

/// Echoes what a filter receives as JSON.
#[allow(clippy::unnecessary_wraps)]
fn echo(
    input: &FilterInput<'_>,
    param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    let mut map = Map::new();
    map.insert("value".to_owned(), input.text_value());
    map.insert("param".to_owned(), param.map_or(Value::Null, Value::from));
    map.insert("raw".to_owned(), input.value.clone());
    map.insert(
        "args".to_owned(),
        Value::array(context.raw_arguments.to_vec()),
    );
    Ok(Value::from(Value::object(map).to_json()))
}

#[allow(clippy::unnecessary_wraps)]
fn strict(
    input: &FilterInput<'_>,
    _param: Option<&str>,
    _context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    Ok(input.text_value())
}

fn needs_ok(param: Option<&str>) -> Result<(), String> {
    if param == Some("ok") {
        Ok(())
    } else {
        Err("needs ok".to_owned())
    }
}

fn boom(
    _input: &FilterInput<'_>,
    _param: Option<&str>,
    _context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    Err(FilterFailure::failed("bad input"))
}

#[allow(clippy::unnecessary_wraps)]
fn warn(
    input: &FilterInput<'_>,
    _param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    context.warn(WarningCode::FilterWarning, "fallback");
    context.warn(WarningCode::FilterWarning, "fallback");
    Ok(input.text_value())
}

/// Returns its input repeated, checking the size against the limits.
fn grow(
    input: &FilterInput<'_>,
    _param: Option<&str>,
    context: &mut FilterContext<'_>,
) -> Result<Value, FilterFailure> {
    let grown = Value::from(input.text.repeat(4));
    context.check_value(&grown)?;
    Ok(grown)
}

fn engine() -> Engine {
    let mut filters = FilterRegistry::default();
    let plain = |apply: FilterFn| Filter {
        apply,
        validate: None,
    };
    filters.insert("echo", plain(echo));
    filters.insert("boom", plain(boom));
    filters.insert("warn", plain(warn));
    filters.insert("grow", plain(grow));
    filters.insert(
        "strict",
        Filter {
            apply: strict,
            validate: Some(needs_ok),
        },
    );
    Engine::new(filters)
}

fn codes(result: &RenderResult) -> Vec<&'static str> {
    result
        .errors
        .iter()
        .map(|error| error.code.as_str())
        .collect()
}

#[test]
fn filters_receive_upstreams_parameter_string_and_raw_arguments() {
    let result = engine().render(
        r#"{{ x | echo:fmt,"a, b",2,true,null,YYYY-MM-DD,"q\"t" }}"#,
        &variables(r#"{"x": [1], "fmt": "F"}"#),
    );
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert_eq!(
        result.output,
        r#"{"value":"1","param":"F,\"a, b\",2,true,null,YYYY-MM-DD,\"q\"t\"","raw":[1],"args":["F","a, b",2,true,null,"YYYY-MM-DD","q\"t"]}"#
    );
}

#[test]
fn chained_filters_pass_typed_values_and_string_pairs() {
    let result = engine().render(
        r#"{{ x | echo:("a":"b", 3) }}|{{ obj | echo }}"#,
        &variables(r#"{"x": "v", "obj": {"a": 1}}"#),
    );
    assert_eq!(
        result.output,
        r#"{"value":"v","param":"\"a\":\"b\",3","raw":"v","args":["\"a\":\"b\"",3]}|{"value":"{\"a\":1}","param":null,"raw":{"a":1},"args":[]}"#
    );
}

#[test]
fn literal_arguments_fail_validation_and_resolved_ones_fail_at_render() {
    let result = engine().render(
        "{{ x | strict:bad }}{{ x | strict:ok }}{{ x | strict:v }}",
        &variables(r#"{"x": "v", "v": "nope"}"#),
    );
    assert_eq!(result.output, "v");
    let found: Vec<_> = result
        .errors
        .iter()
        .map(|error| (error.code, error.message.as_str(), error.line, error.column))
        .collect();
    assert_eq!(
        found,
        [
            (
                ErrorCode::InvalidFilterArguments,
                "Filter \"strict\" needs ok",
                1,
                8
            ),
            (
                ErrorCode::InvalidFilterArguments,
                "Filter \"strict\" needs ok",
                1,
                47
            ),
        ]
    );
    // An identifier argument may name a variable, so only render checks it.
    assert!(engine().validate("{{ x | strict:bad }}").is_empty());
    assert_eq!(engine().validate(r#"{{ x | strict:"bad" }}"#).len(), 1);
}

#[test]
fn failing_filters_report_at_the_filter_name_and_rendering_continues() {
    let result = engine().render("a\n  {{ x | boom }}b", &variables(r#"{"x": 1}"#));
    assert_eq!(result.output, "a\n  b");
    assert_eq!(
        result.errors,
        [TemplateError {
            code: ErrorCode::FilterError,
            message: "Filter \"boom\" failed: bad input".to_owned(),
            line: 2,
            column: 10,
        }]
    );
}

#[test]
fn warnings_are_deduplicated_per_position() {
    let result = engine().render(
        "{{ x | warn }}{{ x | warn }}\n{{ x | warn }}",
        &variables(r#"{"x": 1}"#),
    );
    assert_eq!(result.output, "11\n1");
    let positions: Vec<_> = result
        .warnings
        .iter()
        .map(|warning| (warning.filter.as_str(), warning.line, warning.column))
        .collect();
    assert_eq!(positions, [("warn", 1, 8), ("warn", 1, 22), ("warn", 2, 8)]);
}

#[test]
fn columns_count_utf16_code_units() {
    let result = engine().render("ééé{{ a | nope }}", &Map::new());
    assert_eq!(result.output, "ééé");
    assert_eq!((result.errors[0].line, result.errors[0].column), (1, 11));
    assert_eq!(result.errors[0].message, "Unknown filter \"nope\"");
    let suggestion = engine().validate("{{ a | ech }}");
    assert_eq!(
        suggestion[0].message,
        "Unknown filter \"ech\". Did you mean \"echo\"?"
    );
}

#[test]
fn output_length_is_bounded() {
    let limits = Limits {
        max_output_length: 30,
        ..Limits::default()
    };
    let result = engine().with_limits(limits).render(
        "{% for i in items %}xxxxxxxxxx{% endfor %}",
        &variables(r#"{"items": [1, 2, 3, 4, 5]}"#),
    );
    assert_eq!(result.output, "");
    assert_eq!(codes(&result), ["LIMIT_EXCEEDED"]);
    assert_eq!(
        result.errors[0].message,
        "Template exceeded maxOutputLength"
    );
    let within = engine().with_limits(limits).render(
        "{% for i in items %}xxxxxxxxx{% endfor %}",
        &variables(r#"{"items": [1, 2, 3]}"#),
    );
    assert!(within.errors.is_empty());
}

#[test]
fn operations_bound_loop_iterations_after_collected_errors() {
    let limits = Limits {
        max_operations: 20,
        ..Limits::default()
    };
    let template = "{{ a | nope }}{% for i in items %}{{ i }}{% endfor %}";
    let result = engine()
        .with_limits(limits)
        .render(template, &variables(r#"{"items": [1, 2, 3, 4, 5]}"#));
    assert_eq!(result.output, "");
    assert_eq!(codes(&result), ["UNKNOWN_FILTER", "LIMIT_EXCEEDED"]);
    assert_eq!(result.errors[1].message, "Template exceeded maxOperations");
    let generous = engine()
        .with_limits(Limits {
            max_operations: 200,
            ..Limits::default()
        })
        .render(template, &variables(r#"{"items": [1, 2, 3, 4, 5]}"#));
    assert_eq!(generous.output, "1\n2\n3\n4\n5");
}

#[test]
fn operations_are_counted_as_upstream_counts_them() {
    // The smallest `maxOperations` upstream renders each template with.
    let cases = [
        ("{{ a | nope }}{% for i in items %}{{ i }}{% endfor %}", 42),
        (
            "{% set x = obj %}{% if x.a == 1 and not b %}{{ x | grow }}{% endif %}",
            41,
        ),
    ];
    let vars = variables(r#"{"items": [1, 2, 3, 4, 5], "obj": {"a": 1, "b": [1, 2]}, "b": false}"#);
    for (template, needed) in cases {
        let exceeded = |max_operations| {
            engine()
                .with_limits(Limits {
                    max_operations,
                    ..Limits::default()
                })
                .render(template, &vars)
                .errors
                .iter()
                .any(|error| error.code == ErrorCode::LimitExceeded)
        };
        assert!(exceeded(needed - 1), "{template} within {}", needed - 1);
        assert!(!exceeded(needed), "{template} exceeds {needed}");
    }
}

#[test]
fn value_size_is_bounded_for_variables_and_filter_results() {
    let limits = Limits {
        max_value_length: 10,
        ..Limits::default()
    };
    let large = engine()
        .with_limits(limits)
        .render("{{ a }}", &variables(r#"{"a": "xxxxxxxxxxxxxxxxxxxx"}"#));
    assert_eq!(codes(&large), ["LIMIT_EXCEEDED"]);
    assert_eq!(large.errors[0].message, "Template exceeded maxValueLength");

    let grown = engine()
        .with_limits(Limits {
            max_value_length: 12,
            ..Limits::default()
        })
        .render("before {{ a | grow }}", &variables(r#"{"a": "xxxx"}"#));
    assert_eq!(grown.output, "");
    assert_eq!(
        (
            grown.errors[0].code,
            grown.errors[0].line,
            grown.errors[0].column
        ),
        (ErrorCode::LimitExceeded, 1, 15)
    );
}

#[test]
fn invalid_limits_are_reported() {
    let result = Engine::default()
        .with_limits(Limits {
            max_depth: 300,
            ..Limits::default()
        })
        .render("{{ a }}", &Map::new());
    assert_eq!(result.output, "");
    assert_eq!(result.errors[0].message, "Invalid maxDepth limit");
    assert_eq!(result.errors[0].code, ErrorCode::LimitExceeded);
}

#[test]
fn trim_output_is_opt_in() {
    let engine = Engine::default();
    assert_eq!(engine.render(" a \n", &Map::new()).output, " a \n");
    let trimmed = engine.render_with(" a \n", &Map::new(), RenderOptions { trim_output: true });
    assert_eq!(trimmed.output, "a");
}

#[test]
fn rendering_does_not_change_the_callers_variables() {
    let vars = variables(r#"{"a": 1}"#);
    let result = render("{% set a = 2 %}{% set b = 3 %}{{ a }}{{ b }}", &vars);
    assert_eq!(result.output, "23");
    assert_eq!(vars.len(), 1);
    assert_eq!(vars["a"].to_output(), "1");
}

#[test]
fn results_serialize_with_upstreams_codes() {
    let result = render("{{ a | nope }}", &Map::new());
    let json = serde_json::to_value(&result).expect("serializes");
    assert_eq!(json["errors"][0]["code"], "UNKNOWN_FILTER");
    assert_eq!(
        serde_json::to_value(ErrorCode::UnsupportedFilter).expect("serializes"),
        "UNSUPPORTED_FILTER"
    );
    assert_eq!(
        WarningCode::InvalidFilterInput.as_str(),
        "INVALID_FILTER_INPUT"
    );
}

/// `now` and the fields a strict input format leaves out come from the
/// engine's clock, in its time zone.
#[test]
fn date_filters_read_the_engine_clock() {
    let zone = crate::timefmt::time_zone("Asia/Tokyo").expect("zone");
    let now: jiff::Timestamp = "2024-12-31T20:30:00Z".parse().expect("timestamp");
    let engine = Engine::default().with_time_zone(zone).with_now(now);
    let vars = variables(r#"{"now": "now", "time": "10:15 PM"}"#);
    let result = engine.render(
        "{{ now | date }}|{{ now | date:\"YYYY-MM-DD HH:mm Z\" }}|\
         {{ time | date:(\"YYYY-MM-DD HH:mm\", \"hh:mm A\") }}|\
         {{ now | date:(\"YYYY\", \"YYYY\") }}",
        &vars,
    );
    assert_eq!(
        result.output,
        "2025-01-01|2025-01-01 05:30 +09:00|2025-01-01 22:15|now"
    );
    // A format never parses `now`, which is a `Date` object upstream.
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(result.warnings[0].code, WarningCode::InvalidFilterInput);
}

/// The HTML cleanup filters fail until KNP.5 instead of rendering with the
/// markup they should remove; the rest of the output still renders.
#[test]
fn html_cleanup_filters_fail_as_unsupported() {
    let vars = variables(r#"{"html": "<p class=\"x\">Hi <b>there</b></p>"}"#);
    for filter in [
        "strip_tags",
        "remove_tags:\"b\"",
        "replace_tags:\"b\":\"i\"",
        "strip_attr",
        "remove_attr:\"class\"",
    ] {
        let result = render(&format!("before {{{{ html | {filter} }}}} after"), &vars);
        assert_eq!(result.output, "before  after", "{filter}");
        let codes: Vec<ErrorCode> = result.errors.iter().map(|error| error.code).collect();
        assert_eq!(codes, [ErrorCode::UnsupportedFilter], "{filter}");
        assert_eq!(result.errors[0].code.as_str(), "UNSUPPORTED_FILTER");
    }
    // Not in the standard preset upstream either: unknown until KNP.5.
    let result = render("{{ html | remove_html }}", &vars);
    assert_eq!(result.errors[0].code, ErrorCode::UnknownFilter);
}
