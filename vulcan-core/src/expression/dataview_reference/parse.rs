//! Dataview's parser tests (`references/obsidian-dataview/src/test/parse/`),
//! ported by hand: `parse.expression.test.ts` as expression values and
//! parse shapes, `parse.query.test.ts` against the DQL parser, and
//! `parse.inline.test.ts` against inline field extraction.
//!
//! Dataview checks its parsers' output objects, which Vulcan's differ from,
//! so each case states the same expectation through Vulcan: a parsed value
//! is read back by evaluating it (`meta(link).subpath`, `date(...).hour`),
//! and a parse shape is compared against an explicitly bracketed form.
//! As in the function tests, [`KNOWN_DIVERGENCES`] only shrinks.

// The case tables are long by nature.
#![allow(clippy::too_many_lines)]

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{empty_note, evaluate_text, same};
use crate::dql::{
    parse_dql, parse_dql_expression as parse_expression, DqlDataCommand, DqlLinkTarget, DqlQuery,
    DqlQueryType, DqlSortDirection, DqlSourceExpr,
};
use crate::expression::eval::EvalContext;
use crate::expression::value::DataviewTimeZone;
use crate::properties::extract_indexed_properties;
use crate::VaultConfig;

/// Cases Vulcan answers differently from Dataview, by case label, with why.
const KNOWN_DIVERGENCES: &[(&str, &str)] = &[
    (
        "Timezone: Offset: `date(1984-08-15T12:40:50-07:00).hour`",
        "DQL dates are instants shown in the configured zone, so a written \
         offset moves the wall clock instead of staying with the date",
    ),
    (
        "Timezone: Named timezone: `date(2021-08-15T12:40:50[Europe/Paris]).hour`",
        "DQL dates are instants shown in the configured zone, so a written \
         zone moves the wall clock instead of staying with the date",
    ),
    (
        r#"Parse simple sources: csv("data/a.csv")"#,
        "CSV files are not indexed, so there is no csv() source",
    ),
];

/// An expression and the value Dataview parses it to, as JSON or as another
/// expression.
enum Want {
    Json(Value),
    Eval(&'static str),
    ParseError,
}

fn expression_cases() -> Vec<(&'static str, &'static str, Want)> {
    use Want::{Eval, Json, ParseError};
    vec![
        // Numbers.
        ("Parse Integer Literal", "123", Json(json!(123))),
        ("Parse Integer Literal", "-123", Json(json!(-123))),
        ("Parse Integer Literal", "0no", ParseError),
        ("Parse Float Literal", "123.45", Json(json!(123.45))),
        ("Parse Float Literal", "1000.0", Json(json!(1000))),
        ("Parse Float Literal", "-123.18", Json(json!(-123.18))),
        ("Parse Float Literal", "123.0.0", ParseError),
        // Strings.
        ("Parse String Literal", r#""hello""#, Json(json!("hello"))),
        ("Parse String Literal", r#""\"""#, Json(json!("\""))),
        ("Parse String Literal", r#""\\"""#, ParseError),
        ("Parse String Literal", r#""\\\"""#, Json(json!("\\\""))),
        ("Parse String Literal", r#""\w+""#, Json(json!("\\w+"))),
        ("Parse Empty String Literal", r#""""#, Json(json!(""))),
        ("Parse String Escape Escape", r#""\\""#, Json(json!("\\"))),
        (
            "Parse Multiple Strings",
            r#""" or "yes""#,
            Json(json!(true)),
        ),
        ("Parse emoji", r#""📷""#, Json(json!("📷"))),
        ("Parse emoji", r#""⚙️""#, Json(json!("⚙️"))),
        (
            "Parse string which includes emoji",
            r#""⚗️ KNOWLEDGE""#,
            Json(json!("⚗️ KNOWLEDGE")),
        ),
        // Booleans and null.
        ("Parse boolean literal", "true", Json(json!(true))),
        ("Parse boolean literal", "false", Json(json!(false))),
        ("Parse Null", "null", Json(Value::Null)),
        ("Parse Null", r#""null""#, Json(json!("null"))),
        // Tags.
        (
            "Tag Literals: Daily",
            "#daily/2021/20/08",
            Json(json!("#daily/2021/20/08")),
        ),
        (
            "Tag Literals: Dashes",
            "#hello-from-marketing/yes",
            Json(json!("#hello-from-marketing/yes")),
        ),
        ("Tag Literals: #📷", "#📷", Json(json!("#📷"))),
        ("Tag Literals: #🌱/🌿", "#🌱/🌿", Json(json!("#🌱/🌿"))),
        ("Tag Literals: #⚙️", "#⚙️", Json(json!("#⚙️"))),
        ("Tag Literals: #début", "#début", Json(json!("#début"))),
        // Dates, read back through their fields.
        (
            "Parse Year-Month date",
            "date(2020-04).year",
            Json(json!(2020)),
        ),
        (
            "Parse Year-Month date",
            "date(2020-04).month",
            Json(json!(4)),
        ),
        (
            "Parse Year-Month-Day date",
            "date(1984-08-15).day",
            Json(json!(15)),
        ),
        (
            "Parse Year-Month-DayTHour:Minute:Second",
            "date(1984-08-15T12:42:59).hour",
            Json(json!(12)),
        ),
        (
            "Parse Year-Month-DayTHour:Minute:Second",
            "date(1984-08-15T12:42:59).minute",
            Json(json!(42)),
        ),
        (
            "Parse Year-Month-DayTHour:Minute:Second",
            "date(1984-08-15T12:42:59).second",
            Json(json!(59)),
        ),
        (
            "Parse Year-Month-DayTHour:Minute:Second.Millisecond",
            "date(1984-08-15T12:42:59.123).millisecond",
            Json(json!(123)),
        ),
        (
            "Timezone: Offset",
            "date(1984-08-15T12:40:50-07:00).hour",
            Json(json!(12)),
        ),
        (
            "Timezone: Named timezone",
            "date(2021-08-15T12:40:50[Europe/Paris]).hour",
            Json(json!(12)),
        ),
        (
            "Timezone: Named timezone",
            "date(2021-08-15T12:40:50[Europe/Paris]) = date(2021-08-15T10:40:50Z)",
            Json(json!(true)),
        ),
        (
            "Timezone: Named timezone",
            "date(2021-11-15T12:40:50[Europe/Paris]) = date(2021-11-15T11:40:50Z)",
            Json(json!(true)),
        ),
        (
            "Timezone: Z",
            "date(1985-12-06T19:40:10Z).hour",
            Json(json!(19)),
        ),
        (
            "Timezone: Z",
            "date(1985-12-06T19:40:10.123Z).millisecond",
            Json(json!(123)),
        ),
        ("Parse invalid date", "date(4237-14-73)", Json(Value::Null)),
        ("Parse Today", "date(today)", Eval("today()")),
        // Durations: every spelling of the same duration is equal.
        ("Durations: 6 days", "dur(6 days)", Eval("dur(6day)")),
        ("Durations: 6 days", "dur(6 days)", Eval(r#"dur("6 days")"#)),
        ("Durations: 4 minutes", "dur(4min)", Eval("dur(4 minutes)")),
        ("Durations: 4 minutes", "dur(4min)", Eval("dur(4 minute)")),
        (
            "Durations: 4 hours 15 minutes",
            "dur(4 hr 15 min)",
            Eval("dur(4h15m)"),
        ),
        (
            "Durations: 4 hours 15 minutes",
            "dur(4 hr 15 min)",
            Eval("dur(4 hours, 15 minutes)"),
        ),
        (
            "Durations: 4 hours 15 minutes",
            "dur(4 hr 15 min)",
            Eval("dur(255 minutes)"),
        ),
        (
            "Durations: 4 years 6 weeks 9 minutes 3 seconds",
            "dur(4 years 6 weeks 9 minutes 3 seconds)",
            Eval("dur(4yr6w9m3s)"),
        ),
        (
            "Durations: 4 years 6 weeks 9 minutes 3 seconds",
            "dur(4 years 6 weeks 9 minutes 3 seconds)",
            Eval("dur(4 yrs, 6 wks, 9 mins, 3 s)"),
        ),
        // Links, read back through meta().
        (
            "Parse Link: simple",
            "meta([[test/Main]]).path",
            Json(json!("test/Main")),
        ),
        (
            "Parse Link: extension",
            "meta([[test/Main.md]]).path",
            Json(json!("test/Main.md")),
        ),
        (
            "Parse Link: number",
            "meta([[simple0]]).path",
            Json(json!("simple0")),
        ),
        (
            "Parse Link: date",
            "meta([[2020-08-15]]).path",
            Json(json!("2020-08-15")),
        ),
        (
            "Parse Link: glyphs",
            "meta([[%Man & Machine + Mind%]]).path",
            Json(json!("%Man & Machine + Mind%")),
        ),
        (
            "Parse Link: escaped pipe",
            r"meta([[Hello \| There]]).path",
            Json(json!("Hello | There")),
        ),
        (
            "Parse Link: escaped pipe with display",
            r"meta([[\||Yes]]).path",
            Json(json!("|")),
        ),
        (
            "Parse Link: escaped pipe with display",
            r"meta([[\||Yes]]).display",
            Json(json!("Yes")),
        ),
        (
            "Parse link with display",
            "meta([[test/Main|Yes]]).display",
            Json(json!("Yes")),
        ),
        (
            "Parse link with display",
            "meta([[%Man + Machine%|0h no]]).display",
            Json(json!("0h no")),
        ),
        (
            "Parse link with header/block",
            "meta([[test/Main#Yes]]).subpath",
            Json(json!("Yes")),
        ),
        (
            "Parse link with header/block",
            "meta([[test/Main#Yes]]).type",
            Json(json!("header")),
        ),
        (
            "Parse link with header/block",
            "meta([[2020#^14df]]).subpath",
            Json(json!("14df")),
        ),
        (
            "Parse link with header/block",
            "meta([[2020#^14df]]).type",
            Json(json!("block")),
        ),
        (
            "Parse link with header and display",
            "meta([[test/Main#what|Yes]]).display",
            Json(json!("Yes")),
        ),
        (
            "Parse link with header and display",
            "meta([[%Man + Machine%#^no|0h no]]).type",
            Json(json!("block")),
        ),
        (
            "Parse embedded link",
            "meta(![[hello]]).embed",
            Json(json!(true)),
        ),
        (
            "Parse embedded link",
            "meta([[hello]]).embed",
            Json(json!(false)),
        ),
        // Lists and objects.
        ("Lists: []", "[]", Json(json!([]))),
        ("Lists: [1, 2, 3]", "[ 1,  2, 3   ]", Json(json!([1, 2, 3]))),
        ("Lists: [\"a\"]", r#"["a" ]"#, Json(json!(["a"]))),
        ("Lists: [[]]", "[ [] ]", Json(json!([[]]))),
        ("Objects: {}", "{}", Json(json!({}))),
        (
            "Objects: { \"yes no\": 1 }",
            r#"{ "yes no": 1 }"#,
            Json(json!({"yes no": 1})),
        ),
        (
            "Objects: {a:1,b:[2]}",
            "{ a: 1, b: [2] }",
            Json(json!({"a": 1, "b": [2]})),
        ),
        // Operators.
        (
            "Binary Operators: Simple Addition",
            r#"16 + "what""#,
            Json(json!("16what")),
        ),
        (
            "Binary Operators: Simple Division",
            "31 / 9.0",
            Eval("31 / 9"),
        ),
        (
            "Binary Operators: Simple Modulo",
            "31 % 9.0",
            Json(json!(4)),
        ),
        (
            "Binary Operators: Parenthesis",
            "(16 - 4) - 8",
            Json(json!(4)),
        ),
        (
            "Binary Operators: Order of Operations",
            "14 + 6 >= 19 - 2",
            Json(json!(true)),
        ),
        ("Parse Negated field", "!true", Json(json!(false))),
        (
            "Parse binaryop negated field",
            "!(true & false)",
            Json(json!(true)),
        ),
        (
            "Parse binaryop negated field",
            "true & !false",
            Json(json!(true)),
        ),
        (
            "Parse function with null duration",
            "today() + dur(null)",
            Json(Value::Null),
        ),
        ("Parse date +/- null", "today() + null", Json(Value::Null)),
        ("Parse date +/- null", "today() - null", Json(Value::Null)),
    ]
}

/// Expressions that must parse to the same tree as an explicitly bracketed
/// or respaced form, as Dataview's AST tests state.
const SAME_SHAPE: &[(&str, &str, &str)] = &[
    ("Parse Dot Notation", "a.b.c3", "(a.b).c3"),
    ("Parse Mixed Index/Dot Notation", "a.b[0]", "(a.b)[0]"),
    (
        "Parse Mixed Index/Dot Notation",
        r#""hello".what[yes]"#,
        r#"("hello".what)[yes]"#,
    ),
    ("Parse negated index", "!a[b]", "!(a[b])"),
    ("Parse negated index", "!a.b", "!(a.b)"),
    (
        "Parse function with mixed dot, index, and function call",
        "list().parts[0]",
        "(list().parts)[0]",
    ),
    ("Multiplication (No Spaces)", "3*a", "3 * a"),
    ("Parenthesis", "(16 - 4) - 8", "16 - 4 - 8"),
    (
        "Order of Operations",
        "14 + 6 >= 19 - 2",
        "(14 + 6) >= (19 - 2)",
    ),
    ("Parse Negated field", "!!what", "!(!what)"),
    (
        "Parse binaryop negated field",
        "true & !false",
        "true & (!false)",
    ),
    ("Lists: [1, 2]", "[1,2]", "[ 1, 2 ]"),
    ("Objects: { \"a\": 1 }", r#"{ "a": 1 }"#, "{ a: 1 }"),
    ("Parse 0-argument constant lambda", "() => 16", "()=>16"),
    (
        "Parse 2-argument lambda",
        "(yes, no) => yes - no",
        "(yes,no)=>(yes - no)",
    ),
    (
        "Parse Various Fields",
        r#"list(a, "b", 3, [[4]])"#,
        r#"list(a,"b",3,[[4]])"#,
    ),
];

/// Expressions Dataview parses whose shape needs no comparison.
const PARSES: &[(&str, &str)] = &[
    ("Identifiers: lma0", "lma0"),
    ("Identifiers: 😊", "😊"),
    ("Identifiers: 📷", "📷"),
    ("Parse function with no arguments", "hello()"),
    ("Parse function with no arguments", "lma0()"),
    ("Parse null duration", "dur(null)"),
    ("Parse null duration", r#"dur("null")"#),
    ("Parse 0-argument binary op lambda", "() => a + 2"),
    ("Parse 1-argument lambda", "(v) => v"),
];

fn query(source: &str) -> Result<DqlQuery, String> {
    parse_dql(source)
}

fn from_of(query: &DqlQuery) -> Option<&DqlSourceExpr> {
    query.commands.iter().find_map(|command| match command {
        DqlDataCommand::From(source) => Some(source),
        _ => None,
    })
}

fn tag(name: &str) -> DqlSourceExpr {
    DqlSourceExpr::Tag(name.to_string())
}

fn folder(name: &str) -> DqlSourceExpr {
    DqlSourceExpr::Path(name.to_string())
}

fn not(source: DqlSourceExpr) -> DqlSourceExpr {
    DqlSourceExpr::Not(Box::new(source))
}

/// `parse.query.test.ts` and the source tests of
/// `parse.expression.test.ts`, each as a check with its label.
fn query_checks() -> Vec<(String, Result<(), String>)> {
    let mut checks = Vec::new();
    let mut check = |label: String, outcome: Result<(), String>| checks.push((label, outcome));
    let expect = |cond: bool, detail: String| if cond { Ok(()) } else { Err(detail) };

    for name in ["task", "list", "table"] {
        for case in [name.to_uppercase(), name.to_string()] {
            for suffix in ["", " ", "\n", " \n", "\n "] {
                let text = format!("{case}{suffix}");
                check(
                    format!("Just {}: {text:?}", name.to_uppercase()),
                    query(&text).map(|_| ()),
                );
            }
        }
    }
    check(
        "Parse Query Type: vehicle".into(),
        expect(query("vehicle").is_err(), "parsed".into()),
    );
    check(
        "Parse Query Type: lIsT".into(),
        query("lIsT").and_then(|q| expect(q.query_type == DqlQueryType::List, format!("{q:?}"))),
    );
    check(
        "Link Source".into(),
        query("list from [[Stuff]]").and_then(|q| {
            let want = DqlSourceExpr::IncomingLink(DqlLinkTarget::Wikilink("[[Stuff]]".into()));
            expect(from_of(&q) == Some(&want), format!("{:?}", from_of(&q)))
        }),
    );
    check(
        "Named Fields: Explicit".into(),
        query("TABLE (time-played + 4) as something").and_then(|q| {
            expect(
                q.table_columns[0].alias.as_deref() == Some("something")
                    && q.table_columns[0].expr == parse_expression("time-played + 4")?,
                format!("{:?}", q.table_columns),
            )
        }),
    );
    check(
        "Named Fields: Explicit".into(),
        query("TABLE time-played").and_then(|q| {
            expect(
                q.table_columns[0].expr == parse_expression("time-played")?,
                format!("{:?}", q.table_columns),
            )
        }),
    );
    check(
        "Sort Fields".into(),
        query(r#"TABLE x SORT time-played DESC, (time-played - "where")"#).and_then(|q| {
            let sort = q.commands.iter().find_map(|command| match command {
                DqlDataCommand::Sort(keys) => Some(keys),
                _ => None,
            });
            expect(
                sort.is_some_and(|keys| {
                    keys.len() == 2
                        && keys[0].direction == DqlSortDirection::Desc
                        && keys[1].direction == DqlSortDirection::Asc
                }),
                format!("{sort:?}"),
            )
        }),
    );
    check(
        "Task query with no fields".into(),
        query("task from #games").and_then(|q| {
            expect(
                q.query_type == DqlQueryType::Task && from_of(&q) == Some(&tag("#games")),
                format!("{q:?}"),
            )
        }),
    );
    check(
        "List Queries: With Format".into(),
        query("LIST file.name FROM #games").and_then(|q| {
            expect(
                q.list_expression == Some(parse_expression("file.name")?) && !q.without_id,
                format!("{q:?}"),
            )
        }),
    );
    check(
        "List Queries: WITHOUT ID".into(),
        query("LIST WITHOUT ID file.name FROM #games")
            .and_then(|q| expect(q.without_id, format!("{q:?}"))),
    );
    check(
        "Table Queries: Minimal Query".into(),
        query("TABLE time-played, rating, length FROM #games").and_then(|q| {
            expect(
                q.table_columns.len() == 3 && from_of(&q) == Some(&tag("#games")) && !q.without_id,
                format!("{q:?}"),
            )
        }),
    );
    let games_or_gaming = DqlSourceExpr::Or(Box::new(tag("#games")), Box::new(tag("#gaming")));
    for (label, text) in [
        (
            "Table Queries: Fat Query",
            "TABLE (time-played + 100) as long, rating as rate, length\nFROM #games or #gaming\nWHERE long > 150 and rate - 10 < 40\nSORT length + 8 + 4 DESCENDING, long ASC",
        ),
        (
            "Table Queries: Commented Query",
            "// This is a comment at the beginning\nTABLE (time-played + 100) as long, rating as rate, length\n// This is a comment\n// This is a second comment\nFROM #games or #gaming  // This is an inline comment\n// This is a third comment\nWHERE long > 150 and rate - 10 < 40\n// This is a fourth comment\n\n   // This is a comment with whitespace prior\nSORT length + 8 + 4 DESCENDING, long ASC\n// This is a comment at the end",
        ),
    ] {
        check(
            label.into(),
            query(text).and_then(|q| {
                let sorts = q.commands.iter().find_map(|command| match command {
                    DqlDataCommand::Sort(keys) => Some(keys.len()),
                    _ => None,
                });
                expect(
                    q.table_columns.len() == 3
                        && from_of(&q) == Some(&games_or_gaming)
                        && sorts == Some(2),
                    format!("{q:?}"),
                )
            }),
        );
    }
    for text in [
        "TABLE WITHOUT ID name, value",
        "TABLE    WITHOUT     ID   name, value",
    ] {
        check(
            format!("Table Queries: WITHOUT ID: {text:?}"),
            query(text).and_then(|q| expect(q.without_id, format!("{q:?}"))),
        );
    }
    check(
        "Calendar Queries: Minimal Query".into(),
        query("CALENDAR my-date FROM #games\nWHERE foo > 100").and_then(|q| {
            expect(
                q.query_type == DqlQueryType::Calendar
                    && q.calendar_expression == Some(parse_expression("my-date")?)
                    && from_of(&q) == Some(&tag("#games")),
                format!("{q:?}"),
            )
        }),
    );

    // Sources, as `EXPRESSION.source` parses them, through LIST FROM.
    let meme_and_dirty = || DqlSourceExpr::And(Box::new(folder("meme")), Box::new(tag("#dirty")));
    let sources: Vec<(&str, &str, DqlSourceExpr)> = vec![
        ("Parse simple sources", r#""hello""#, folder("hello")),
        ("Parse simple sources", "#neat", tag("#neat")),
        ("Parse negated source", r#"-"hello""#, not(folder("hello"))),
        ("Parse negated source", r#"!"hello""#, not(folder("hello"))),
        ("Parse negated source", "-#neat", not(tag("#neat"))),
        ("Parse negated source", "!#neat", not(tag("#neat"))),
        ("Parse parens source", r#"("lma0")"#, folder("lma0")),
        ("Parse parens source", "(#neat0)", tag("#neat0")),
        (
            "Parse binary source",
            r#""lma0" or #neat"#,
            DqlSourceExpr::Or(Box::new(folder("lma0")), Box::new(tag("#neat"))),
        ),
        (
            "Parse binary source",
            r#""meme" & #dirty"#,
            meme_and_dirty(),
        ),
        ("Parse negated parens source", "-(#neat)", not(tag("#neat"))),
        ("Parse negated parens source", "!(#neat)", not(tag("#neat"))),
        (
            "Parse negated parens source",
            r#"-("meme" & #dirty)"#,
            not(meme_and_dirty()),
        ),
        (
            "Parse negated parens source",
            r#"!("meme" & #dirty)"#,
            not(meme_and_dirty()),
        ),
        (
            "Parse negated parens source",
            r#"-"meme" & #dirty"#,
            DqlSourceExpr::And(Box::new(not(folder("meme"))), Box::new(tag("#dirty"))),
        ),
        (
            "Parse negated parens source",
            r#"!"meme" & #dirty"#,
            DqlSourceExpr::And(Box::new(not(folder("meme"))), Box::new(tag("#dirty"))),
        ),
    ];
    for (label, text, want) in sources {
        check(
            format!("{label}: {text}"),
            query(&format!("LIST FROM {text}"))
                .and_then(|q| expect(from_of(&q) == Some(&want), format!("{:?}", from_of(&q)))),
        );
    }
    check(
        r#"Parse simple sources: csv("data/a.csv")"#.into(),
        query(r#"LIST FROM csv("data/a.csv")"#).map(|_| ()),
    );
    checks
}

/// The page fields a note's text gives, as the index stores them.
fn page_fields(text: &str) -> Value {
    let parsed = crate::parser::parse_document(text, &VaultConfig::default());
    extract_indexed_properties(&parsed, &VaultConfig::default())
        .expect("properties should extract")
        .map_or(json!({}), |props| {
            serde_json::from_str(&props.canonical_json).expect("canonical JSON")
        })
}

/// The inline fields of one line, as (key, value) pairs.
fn line_fields(text: &str) -> Vec<(String, String)> {
    let parsed = crate::parser::parse_document(text, &VaultConfig::default());
    parsed
        .inline_fields
        .iter()
        .map(|field| (field.key.clone(), field.value_text.clone()))
        .chain(parsed.list_items.iter().flat_map(|item| {
            item.inline_fields
                .iter()
                .map(|field| (field.key.clone(), field.value_text.clone()))
        }))
        .chain(parsed.tasks.iter().flat_map(|task| {
            task.inline_fields
                .iter()
                .map(|field| (field.key.clone(), field.value_text.clone()))
        }))
        .collect()
}

/// `parse.inline.test.ts`: inline field values through the page fields, and
/// inline field extraction through the parser.
fn inline_checks(ctx: &EvalContext<'_>) -> Vec<(String, Result<(), String>)> {
    let mut checks = Vec::new();
    for (label, value, want) in [
        (
            "Parse commas inside inline field",
            "[[yes, no, and maybe]]",
            "[[yes, no, and maybe]]",
        ),
        ("Parse basic inline fields", "14", "14"),
        ("Parse basic inline fields", r#""yes,""#, r#""yes,""#),
        ("Parse basic inline fields", "[[test]]", "[[test]]"),
        ("Parse inline field lists", "[[test]],", "list([[test]])"),
        (
            "Parse inline field lists",
            "[[test]], [[test2]]",
            "list([[test]], [[test2]])",
        ),
        (
            "Parse inline field lists",
            r#"1, 2, 3, "hello""#,
            r#"[1, 2, 3, "hello"]"#,
        ),
        ("Parse inline booleans", "true", "true"),
        ("Parse inline booleans", "False", "false"),
    ] {
        let fields = page_fields(&format!("value:: {value}\n"));
        let outcome = evaluate_text(want, ctx).and_then(|want| {
            let got = fields.get("value").cloned().unwrap_or(Value::Null);
            if same(&got, &want) {
                Ok(())
            } else {
                Err(format!("got {got}, Dataview gives {want}"))
            }
        });
        checks.push((format!("{label}: {value}"), outcome));
    }

    let pairs = |items: &[(&str, &str)]| -> Vec<(String, String)> {
        items
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };
    for (label, text, want) in [
        ("Simple Inline Inline: Empty", "", pairs(&[])),
        ("Simple Inline Inline: Empty Brackets", "[]", pairs(&[])),
        ("Simple Inline Inline: Empty Parenthesis", "()", pairs(&[])),
        (
            "Simple Inline Inline: Incorrect Brackets",
            "[key:value]",
            pairs(&[]),
        ),
        (
            "Simple Inline Inline: Incorrect Parenthesis",
            "(key:value)",
            pairs(&[]),
        ),
        (
            "Simple Inline Inline: Trivial Brackets",
            "[key::value]",
            pairs(&[("key", "value")]),
        ),
        (
            "Simple Inline Inline: Trivial Parenthesis",
            "(key::value)",
            pairs(&[("key", "value")]),
        ),
        (
            "Simple Inline Inline: Two Inline Fields",
            "[key:: value] and so thus, [key2:: value2]",
            pairs(&[("key", "value"), ("key2", "value2")]),
        ),
        (
            "Inline Inline Edge Cases: Nested Brackets",
            "[[[[hello:: 16]]",
            pairs(&[("hello", "16")]),
        ),
        (
            "Inline Inline Edge Cases: Brackets In Value",
            "This is some text. [key:: [value]]",
            pairs(&[("key", "[value]")]),
        ),
        (
            "Inline Inline Edge Cases: Escaped Brackets",
            r"Hello? [key! :: \[value]",
            pairs(&[("key!", r"\[value")]),
        ),
        // Dataview reads one line; in a note, six leading spaces open an
        // indented code block, so the line sits under a list item here.
        (
            "Inline Inline Edge Cases: Large Leading Whitespace",
            "- parent\n      - [ ] Huh! [p:: 1]",
            pairs(&[("p", "1")]),
        ),
        (
            "Inline Inline With HTML: Link",
            r#"[link:: <a href="Page">Value</a>]"#,
            pairs(&[("link", r#"<a href="Page">Value</a>"#)]),
        ),
    ] {
        let mut got = line_fields(text);
        got.dedup();
        let outcome = if got == want {
            Ok(())
        } else {
            Err(format!("got {got:?}, Dataview gives {want:?}"))
        };
        checks.push((format!("{label}: {text:?}"), outcome));
    }

    // Vulcan reads a task's emoji shorthands when it indexes the task.
    for (label, text, want) in [
        (
            "Inline task emoji shorthands: Due",
            "- [ ] testTask 🗓️2022-07-14",
            pairs(&[("due", "2022-07-14")]),
        ),
        (
            "Inline task emoji shorthands: Due",
            "- [ ] testTask 🗓2022-07-14",
            pairs(&[("due", "2022-07-14")]),
        ),
        (
            "Inline task emoji shorthands: Created",
            " - [ ] testTask \u{2795}2022-07-25",
            pairs(&[("created", "2022-07-25")]),
        ),
        (
            "Inline task emoji shorthands: Start",
            " - [ ] testTask 🛫2022-07-21",
            pairs(&[("start", "2022-07-21")]),
        ),
        (
            "Inline task emoji shorthands: Scheduled",
            " - [ ] testTask ⏳2022-07-24",
            pairs(&[("scheduled", "2022-07-24")]),
        ),
        (
            "Set Inline: Add emoji shorthand annotation",
            "- [ ] an uncompleted task ✅ 2022-07-26",
            pairs(&[("completion", "2022-07-26")]),
        ),
    ] {
        let got: Vec<(String, String)> = crate::scan::extract_task_text_properties(text)
            .into_iter()
            .filter(|(key, _)| {
                ["due", "created", "start", "scheduled", "completion"].contains(&key.as_str())
            })
            .collect();
        let outcome = if got == want {
            Ok(())
        } else {
            Err(format!("got {got:?}, Dataview gives {want:?}"))
        };
        checks.push((format!("{label}: {text:?}"), outcome));
    }
    checks
}

#[test]
fn dataview_reference_parsers_read_as_in_dataview() {
    let note = empty_note();
    let formulas = BTreeMap::new();
    let mut ctx = EvalContext::new(&note, &formulas);
    ctx.time_zone = DataviewTimeZone::FixedOffsetMinutes(0);
    ctx.now_ms = 1_776_482_700_000;

    let mut outcomes: Vec<(String, Result<(), String>)> = Vec::new();
    for (test, expr, want) in expression_cases() {
        let got = evaluate_text(expr, &ctx);
        let outcome = match want {
            Want::ParseError => match parse_expression(expr) {
                Err(_) => Ok(()),
                Ok(parsed) => Err(format!("parsed as {parsed:?}")),
            },
            Want::Json(want) => match got {
                Ok(got) if same(&got, &want) => Ok(()),
                other => Err(format!("gave {other:?}, Dataview gives {want}")),
            },
            Want::Eval(text) => match (got, evaluate_text(text, &ctx)) {
                (Ok(got), Ok(want)) if same(&got, &want) => Ok(()),
                (got, want) => Err(format!("gave {got:?}, Dataview gives `{text}` = {want:?}")),
            },
        };
        outcomes.push((format!("{test}: `{expr}`"), outcome));
    }
    for (test, left, right) in SAME_SHAPE {
        let outcome = match (parse_expression(left), parse_expression(right)) {
            (Ok(a), Ok(b)) if a == b => Ok(()),
            (a, b) => Err(format!("{a:?} vs {b:?}")),
        };
        outcomes.push((format!("{test}: `{left}` as `{right}`"), outcome));
    }
    for (test, text) in PARSES {
        outcomes.push((
            format!("{test}: `{text}`"),
            parse_expression(text).map(|_| ()),
        ));
    }
    outcomes.extend(query_checks());
    outcomes.extend(inline_checks(&ctx));

    let known: BTreeMap<&str, &str> = KNOWN_DIVERGENCES.iter().copied().collect();
    let mut new_divergences = Vec::new();
    let mut now_agreeing = Vec::new();
    for (label, outcome) in &outcomes {
        match (outcome, known.contains_key(label.as_str())) {
            (Err(detail), false) => new_divergences.push(format!("{label}\n    {detail}")),
            (Ok(()), true) => now_agreeing.push(label.clone()),
            _ => {}
        }
    }
    assert!(
        new_divergences.is_empty() && now_agreeing.is_empty(),
        "{} of {} cases diverge:\n{}\n\n{} listed divergences now agree (remove them):\n{}",
        new_divergences.len(),
        outcomes.len(),
        new_divergences.join("\n"),
        now_agreeing.len(),
        now_agreeing.join("\n"),
    );
}
