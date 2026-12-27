use super::*;
use std::fs;
use vulcan_core::{initialize_vulcan_dir, scan_vault, ScanMode};

/// A stand-in checker: it rebuilds each request's original text from the
/// annotations and reports every listed word it finds there, markup
/// included, at its real UTF-16 offset, as LanguageTool would.
struct FakeChecker {
    /// Word, rule id, category id, replacements.
    words: Vec<(&'static str, &'static str, &'static str, Vec<&'static str>)>,
    /// Requests whose text contains this fail once, retryably.
    flaky: Option<&'static str>,
    /// Requests whose text contains this fail with this error.
    failing: Option<(&'static str, CheckErrorKind)>,
    calls: Mutex<Vec<CheckRequest>>,
}

impl FakeChecker {
    fn new() -> Self {
        Self {
            words: vec![
                ("teh", "MORFOLOGIK_RULE_EN_US", "TYPOS", vec!["the", "ten"]),
                ("Fehlerr", "GERMAN_SPELLER_RULE", "TYPOS", vec!["Fehler"]),
                ("Vulcan", "MORFOLOGIK_RULE_EN_US", "TYPOS", vec!["Volcano"]),
                (
                    "very very",
                    "ENGLISH_WORD_REPEAT_RULE",
                    "MISC",
                    vec!["very"],
                ),
                ("bold** claim", "STYLE_RULE", "STYLE", vec!["claim"]),
            ],
            flaky: None,
            failing: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<CheckRequest> {
        self.calls.lock().unwrap().clone()
    }
}

fn original_text(data: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(data).unwrap();
    value["annotation"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            item.get("text")
                .or_else(|| item.get("markup"))
                .and_then(serde_json::Value::as_str)
                .unwrap()
                .to_string()
        })
        .collect()
}

impl LanguageChecker for FakeChecker {
    fn check(&self, request: &CheckRequest) -> Result<CheckResponse, CheckError> {
        let previous = {
            let mut calls = self.calls.lock().unwrap();
            let previous = calls
                .iter()
                .filter(|call| call.data == request.data)
                .count();
            calls.push(request.clone());
            previous
        };
        let text = original_text(&request.data);
        if let Some((needle, kind)) = self.failing {
            if text.contains(needle) {
                return Err(CheckError::new(kind, format!("{kind:?}")));
            }
        }
        if let Some(needle) = self.flaky {
            if text.contains(needle) && previous == 0 {
                let mut error = CheckError::new(CheckErrorKind::RateLimited, "slow down");
                error.retry_after = Some(Duration::from_millis(1));
                return Err(error);
            }
        }
        let language = if request.language == "auto" {
            if text.contains("Der ") || text.contains("Ein ") {
                "de-DE".to_string()
            } else {
                "en-US".to_string()
            }
        } else {
            request.language.clone()
        };
        let mut matches = Vec::new();
        for (word, rule, category, replacements) in &self.words {
            for (at, _) in text.match_indices(word) {
                matches.push(CheckMatch {
                    offset: vulcan_core::language_check::utf16_len(&text[..at]),
                    length: vulcan_core::language_check::utf16_len(word),
                    message: format!("Possible issue: {word}"),
                    short_message: None,
                    replacements: replacements.iter().map(ToString::to_string).collect(),
                    rule_id: (*rule).to_string(),
                    rule_description: None,
                    category_id: (*category).to_string(),
                    issue_type: None,
                });
            }
        }
        Ok(CheckResponse {
            language: Some(language),
            matches,
        })
    }
}

fn vault(files: &[(&str, &str)]) -> (tempfile::TempDir, VaultPaths) {
    let directory = tempfile::tempdir().unwrap();
    let paths = VaultPaths::new(directory.path());
    initialize_vulcan_dir(&paths).unwrap();
    for (path, text) in files {
        let target = directory.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, text).unwrap();
    }
    scan_vault(&paths, ScanMode::Full).unwrap();
    (directory, paths)
}

fn read(paths: &VaultPaths, path: &str) -> String {
    fs::read_to_string(paths.vault_root().join(path)).unwrap()
}

fn config() -> LanguageCheckConfig {
    LanguageCheckConfig {
        endpoint: Some("http://localhost:8081".to_string()),
        retries: 1,
        ..LanguageCheckConfig::default()
    }
}

fn texts(report: &LanguageLintReport, path: &str) -> Vec<String> {
    report
        .files
        .iter()
        .find(|file| file.path == path)
        .map_or_else(Vec::new, |file| {
            file.diagnostics
                .iter()
                .map(|diagnostic| diagnostic.text.clone())
                .collect()
        })
}

#[test]
fn reports_prose_issues_at_byte_ranges_and_skips_syntax() {
    let note = "---\ntitle: teh title\n---\n# Grüße 😀 teh\n\nSee `teh` and https://teh.example/teh, [[teh]] but [[x|teh alias]].\n\n```\nteh\n```\n\nIt is very very good. A **bold** claim here.\n";
    let (_dir, paths) = vault(&[("Note.md", note)]);
    let checker = FakeChecker::new();
    let report =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config(), &checker).unwrap();
    let file = &report.files[0];
    let found = file
        .diagnostics
        .iter()
        .map(|diagnostic| (&note[diagnostic.start..diagnostic.end], diagnostic.line))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        vec![
            ("teh", 4),
            ("teh", 6),
            ("very very", 12),
            ("bold** claim", 12)
        ]
    );
    let heading = &file.diagnostics[0];
    assert_eq!(heading.column, 11, "columns count characters");
    assert_eq!(heading.class, DiagnosticClass::Spelling);
    assert_eq!(heading.replacements, vec!["the", "ten"]);
    assert!(heading.fixable);
    let bold = &file.diagnostics[3];
    assert!(!bold.fixable, "a range across `**` is not fixable");
    assert_eq!(file.languages, vec!["en-US"]);
    assert_eq!(file.content_hash, content_hash(note));
    assert_eq!(report.summary.diagnostics, 4);
    assert_eq!(report.summary.fixable, 3);
    assert_eq!(report.endpoint, "http://localhost:8081");
    assert_eq!(read(&paths, "Note.md"), note, "checking never writes");
}

#[test]
fn multilingual_notes_split_and_report_each_language() {
    let english = "This paragraph has teh typo and enough words to fill a request. ".repeat(2);
    let german = "Ein Satz mit einem Fehlerr, der lang genug ist für eine Anfrage. ".repeat(2);
    let note = format!("{english}\n\n{german}\n");
    let (_dir, paths) = vault(&[("Mixed.md", note.as_str())]);
    let checker = FakeChecker::new();
    let config = LanguageCheckConfig {
        max_request_chars: 150,
        ..config()
    };
    let report =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config, &checker).unwrap();
    assert!(checker.calls().len() >= 2);
    let file = &report.files[0];
    assert_eq!(file.languages, vec!["de-DE", "en-US"]);
    let languages = file
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.text.as_str(), diagnostic.language.as_deref()))
        .collect::<BTreeSet<_>>();
    assert!(languages.contains(&("teh", Some("en-US"))));
    assert!(languages.contains(&("Fehlerr", Some("de-DE"))));
    for diagnostic in &file.diagnostics {
        assert_eq!(&note[diagnostic.start..diagnostic.end], diagnostic.text);
    }
}

#[test]
fn per_note_options_dictionaries_and_disabled_rules_apply() {
    let deutsch = "---\nlt-language: de-DE\nlt-picky: true\nlt-dictionary: [Fehlerr]\nlt-disabledRules: [ENGLISH_WORD_REPEAT_RULE]\n---\nEin Fehlerr, very very teh.\n";
    let english = "Vulcan has teh words.\n";
    let (_dir, paths) = vault(&[
        ("Deutsch.md", deutsch),
        ("English.md", english),
        ("Meta/Words.md", "- Vulcan\n"),
    ]);
    let checker = FakeChecker::new();
    let config = LanguageCheckConfig {
        dictionary_files: vec!["Meta/Words.md".into(), "Meta/Missing.md".into()],
        ignore_paths: vec!["Meta/**".into()],
        disabled_categories: vec!["STYLE".into()],
        ..config()
    };
    let report =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config, &checker).unwrap();
    assert_eq!(texts(&report, "Deutsch.md"), vec!["teh"]);
    assert_eq!(texts(&report, "English.md"), vec!["teh"]);
    let deutsch_request = checker
        .calls()
        .into_iter()
        .find(|call| original_text(&call.data).contains("Ein"))
        .unwrap();
    assert_eq!(deutsch_request.language, "de-DE");
    assert!(deutsch_request.picky);
    assert!(deutsch_request
        .disabled_rules
        .contains(&"ENGLISH_WORD_REPEAT_RULE".to_string()));
    assert_eq!(deutsch_request.disabled_categories, vec!["STYLE"]);
    let file = report
        .files
        .iter()
        .find(|file| file.path == "Deutsch.md")
        .unwrap();
    assert_eq!(file.note_options.language.as_deref(), Some("de-DE"));
    assert_eq!(
        report.skipped,
        vec![skip("Meta/Words.md", LanguageLintSkipReason::Ignored)]
    );
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    assert!(report.warnings[0].contains("Meta/Missing.md"));

    let overridden = lint_language_with(
        &paths,
        &LanguageLintRequest {
            language: Some("en-GB".into()),
            disabled_rules: vec!["MORFOLOGIK_RULE_EN_US".into()],
            ..LanguageLintRequest::default()
        },
        &LanguageCheckConfig {
            language: "en-GB".into(),
            disabled_rules: vec!["MORFOLOGIK_RULE_EN_US".into()],
            ..config.clone()
        },
        &checker,
    )
    .unwrap();
    assert_eq!(texts(&overridden, "English.md"), Vec::<String>::new());
}

#[test]
fn failures_retries_budgets_and_oversized_notes_are_reported() {
    let (_dir, paths) = vault(&[
        ("a.md", "Flaky teh note.\n"),
        ("b.md", "Locked teh note.\n"),
        ("c.md", &format!("{}\n", "big ".repeat(400))),
        ("d.md", "Fine teh note.\n"),
        ("e.md", "```\ncode only\n```\n"),
    ]);
    let checker = FakeChecker {
        flaky: Some("Flaky"),
        failing: Some(("Locked", CheckErrorKind::Authentication)),
        ..FakeChecker::new()
    };
    let config = LanguageCheckConfig {
        max_note_bytes: 1_000,
        max_requests: 2,
        ..config()
    };
    let report =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config, &checker).unwrap();
    assert_eq!(texts(&report, "a.md"), vec!["teh"], "retried after 429");
    assert_eq!(report.failures.len(), 1);
    let failure = &report.failures[0];
    assert_eq!(failure.path, "b.md");
    assert_eq!(failure.kind, CheckErrorKind::Authentication);
    assert_eq!(
        failure.attempts, 1,
        "authentication failures are not retried"
    );
    assert_eq!(
        report.skipped,
        vec![
            skip("c.md", LanguageLintSkipReason::Oversized),
            skip("d.md", LanguageLintSkipReason::RequestBudget),
            skip("e.md", LanguageLintSkipReason::NoText),
        ]
    );
    assert_eq!(report.summary.requests, 2);
    assert_eq!(report.summary.failed, 1);
    let calls = checker.calls();
    assert_eq!(calls.len(), 3, "one retry for the 429, none for the 401");
}

#[test]
fn reports_are_deterministic_and_need_an_endpoint() {
    let (_dir, paths) = vault(&[("a.md", "teh one\n"), ("b.md", "two teh\n")]);
    let checker = FakeChecker::new();
    let config = LanguageCheckConfig {
        concurrency: 4,
        ..config()
    };
    let first =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config, &checker).unwrap();
    let second =
        lint_language_with(&paths, &LanguageLintRequest::default(), &config, &checker).unwrap();
    assert_eq!(first, second);
    let error = lint_language_with(
        &paths,
        &LanguageLintRequest::default(),
        &LanguageCheckConfig::default(),
        &checker,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("language_check.endpoint"),
        "{error}"
    );
}

#[test]
fn parses_languagetool_answers() {
    let body = r#"{"software":{"name":"LanguageTool"},"language":{"name":"German","code":"de-DE","detectedLanguage":{"name":"German","code":"de-DE"}},"matches":[{"message":"Möglicher Tippfehler","shortMessage":"Tippfehler","replacements":[{"value":"Fehler"},{"value":"Fehlern"}],"offset":17,"length":7,"context":{"text":"…","offset":0,"length":7},"sentence":"…","rule":{"id":"GERMAN_SPELLER_RULE","description":"Möglicher Tippfehler","issueType":"misspelling","category":{"id":"TYPOS","name":"Mögliche Tippfehler"}}}]}"#;
    let response = parse_check_response(body).unwrap();
    assert_eq!(response.language.as_deref(), Some("de-DE"));
    let found = &response.matches[0];
    assert_eq!((found.offset, found.length), (17, 7));
    assert_eq!(found.replacements, vec!["Fehler", "Fehlern"]);
    assert_eq!(found.rule_id, "GERMAN_SPELLER_RULE");
    assert_eq!(found.category_id, "TYPOS");
    assert_eq!(found.issue_type.as_deref(), Some("misspelling"));
    assert_eq!(found.short_message.as_deref(), Some("Tippfehler"));
    assert!(parse_check_response("<html>busy</html>").is_err());
    assert!(parse_check_response(r#"{"matches":[{"offset":"x"}]}"#).is_err());
}

fn checked(paths: &VaultPaths) -> LanguageLintReport {
    lint_language_with(
        paths,
        &LanguageLintRequest::default(),
        &config(),
        &FakeChecker::new(),
    )
    .unwrap()
}

fn apply(
    paths: &VaultPaths,
    report: &LanguageLintReport,
    accept: &[(&str, Option<usize>)],
    all: bool,
    dry_run: bool,
) -> Result<ApplySuggestionsReport, AppError> {
    apply_language_suggestions(
        paths,
        &ApplySuggestionsRequest {
            report: report.clone(),
            accept: accept
                .iter()
                .map(|(id, replacement)| AcceptedSuggestion {
                    id: (*id).to_string(),
                    replacement: *replacement,
                })
                .collect(),
            all,
            dry_run,
            permission_profile: None,
        },
    )
}

#[test]
fn applies_accepted_suggestions_after_previewing_them() {
    let note = "Grüße, teh cat and teh dog. A **bold** claim.\n";
    let (_dir, paths) = vault(&[("a.md", note), ("b.md", "teh end\n")]);
    let report = checked(&paths);
    let ids = report.files[0]
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 3);

    let preview = apply(
        &paths,
        &report,
        &[(&ids[0], None), (&ids[1], Some(2))],
        false,
        true,
    )
    .unwrap();
    assert!(preview.dry_run);
    assert_eq!(read(&paths, "a.md"), note, "a dry run writes nothing");
    assert_eq!(preview.applied, 2);
    let patch = &preview.files[0].patches[1];
    assert_eq!(
        (patch.before.as_str(), patch.after.as_str()),
        ("teh", "ten")
    );
    assert_eq!(patch.line_before, note.trim_end());
    assert_eq!(
        patch.line_after,
        "Grüße, teh cat and ten dog. A **bold** claim."
    );

    let unfixable = apply(&paths, &report, &[(&ids[2], None)], false, false).unwrap();
    assert_eq!(
        unfixable.rejected[0].reason,
        SuggestionRejection::NotFixable
    );
    assert!(unfixable.changed_paths.is_empty());

    let applied = apply(&paths, &report, &[], true, false).unwrap();
    assert_eq!(applied.changed_paths, vec!["a.md", "b.md"]);
    assert_eq!(
        read(&paths, "a.md"),
        "Grüße, the cat and the dog. A **bold** claim.\n"
    );
    assert_eq!(read(&paths, "b.md"), "the end\n");

    // The notes changed: the same report no longer applies.
    let again = apply(&paths, &report, &[(&ids[0], None)], false, false).unwrap();
    assert_eq!(again.rejected[0].reason, SuggestionRejection::Changed);
    assert!(apply(&paths, &report, &[("nope", None)], false, false).is_err());
    assert!(apply(&paths, &report, &[], false, false).is_err());
    assert!(apply(&paths, &report, &[(&ids[0], Some(0))], false, false).is_err());
    assert_eq!(
        apply(&paths, &report, &[(&ids[0], Some(9))], false, true)
            .unwrap()
            .rejected
            .len(),
        1
    );
}

#[test]
fn overlapping_and_stale_suggestions_are_refused() {
    let note = "It is very very teh good.\n";
    let (_dir, paths) = vault(&[("a.md", note)]);
    let mut report = checked(&paths);
    let file = &mut report.files[0];
    // A second diagnostic overlapping the repeat, and one whose text the
    // note does not read (as if the report were edited or corrupted).
    let mut overlapping = file.diagnostics[0].clone();
    overlapping.id = "overlap".into();
    overlapping.start += 5;
    overlapping.text = note[overlapping.start..overlapping.end].to_string();
    let mut stale = file
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.text == "teh")
        .unwrap()
        .clone();
    stale.id = "stale".into();
    stale.text = "tea".into();
    file.diagnostics.push(overlapping);
    file.diagnostics.push(stale);
    let first = file.diagnostics[0].id.clone();
    let result = apply(
        &paths,
        &report,
        &[(&first, None), ("overlap", None), ("stale", None)],
        false,
        false,
    )
    .unwrap();
    let reasons = result
        .rejected
        .iter()
        .map(|rejected| (rejected.id.as_str(), rejected.reason))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(reasons[first.as_str()], SuggestionRejection::Overlap);
    assert_eq!(reasons["overlap"], SuggestionRejection::Overlap);
    assert_eq!(reasons["stale"], SuggestionRejection::Stale);
    assert_eq!(read(&paths, "a.md"), note);
}

#[test]
fn reports_round_trip_through_json() {
    let (_dir, paths) = vault(&[("a.md", "teh\n")]);
    let report = checked(&paths);
    let json = serde_json::to_string(&report).unwrap();
    let parsed: LanguageLintReport = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, report);
}
