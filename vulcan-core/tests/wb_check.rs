//! The worldbuilding rule layer over the spec repository's type pack and test
//! notes (see `tests/fixtures/wb_pack/SOURCE.md`).

use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use vulcan_core::mdbase::{
    load_mdbase_collection, load_mdbase_records, load_mdbase_type_registry, MdbaseRecordSet,
    MdbaseTypeRegistry,
};
use vulcan_core::worldbuilding::check::{
    check, explain, WbCheckInput, WbDiagnostic, WbExplainError, WbExplainRequest, WbPack,
    WbSeverity,
};
use vulcan_core::worldbuilding::overlay::Audience;

const MDBASE_YAML: &str =
    "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n";

fn fixture() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/wb_pack"
    ))
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn files(root: &Path, at: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(root.join(at)).expect("read dir") {
        let entry = entry.expect("entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if at.is_empty() {
            name.clone()
        } else {
            format!("{at}/{name}")
        };
        if entry.file_type().expect("file type").is_dir() {
            if !name.starts_with('_') {
                files(root, &relative, out);
            }
        } else if at.is_empty() && name == "mdbase.yaml" {
        } else {
            out.push(relative);
        }
    }
}

/// A vault with the pack and the given note folders, loaded.
struct Vault {
    dir: tempfile::TempDir,
    types: MdbaseTypeRegistry,
    records: MdbaseRecordSet,
    pack: WbPack,
    listing: Vec<String>,
}

impl Vault {
    fn input(&self) -> WbCheckInput<'_> {
        WbCheckInput {
            types: &self.types,
            records: &self.records,
            pack: &self.pack,
            root: self.dir.path(),
            files: &self.listing,
        }
    }
}

/// The diagnostics of a full check over a vault.
fn run(folders: &[&str], extra: &[(&str, &str)]) -> Vec<WbDiagnostic> {
    check(&vault(folders, extra).input())
}

fn vault(folders: &[&str], extra: &[(&str, &str)]) -> Vault {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(&fixture().join(folder), &root.join(folder));
    }
    for folder in folders {
        copy_tree(&fixture().join("notes").join(folder), &root.join(folder));
    }
    for (path, content) in extra {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        fs::write(path, content).expect("write");
    }
    fs::write(root.join("mdbase.yaml"), MDBASE_YAML).expect("write mdbase.yaml");
    let collection = load_mdbase_collection(root)
        .expect("collection")
        .expect("mdbase.yaml");
    let types = load_mdbase_type_registry(&collection).expect("types");
    let records = load_mdbase_records(&collection, &types, false).expect("records");
    let pack = WbPack::load(root).expect("pack");
    let mut listing = Vec::new();
    files(root, "", &mut listing);
    Vault {
        dir,
        types,
        records,
        pack,
        listing,
    }
}

fn show(diagnostics: &[WbDiagnostic]) -> String {
    diagnostics
        .iter()
        .map(|d| {
            format!(
                "{:?} {} {} @{} {}",
                d.severity, d.code, d.path, d.at, d.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `(severity, code, path, at)` of each diagnostic.
fn keys(diagnostics: &[WbDiagnostic]) -> BTreeSet<(WbSeverity, String, String, String)> {
    diagnostics
        .iter()
        .map(|d| (d.severity, d.code.clone(), d.path.clone(), d.at.clone()))
        .collect()
}

fn key(
    severity: WbSeverity,
    code: &str,
    path: &str,
    at: &str,
) -> (WbSeverity, String, String, String) {
    (severity, code.to_string(), path.to_string(), at.to_string())
}

#[test]
fn the_chronicles_pilot_is_clean() {
    let diagnostics = run(&["pilot"], &[]);
    assert!(diagnostics.is_empty(), "{}", show(&diagnostics));
}

#[test]
fn bad_pack_notes_report_their_shape_codes() {
    let diagnostics = run(&["ok", "bad"], &[]);
    let expect: BTreeMap<String, String> = yaml_serde::from_str(
        &fs::read_to_string(fixture().join("expect.yaml")).expect("expect.yaml"),
    )
    .expect("expect.yaml parses");
    for (path, code) in &expect {
        assert!(
            diagnostics
                .iter()
                .any(|d| &d.path == path && &d.code == code),
            "{path} does not report {code}:\n{}",
            show(&diagnostics)
        );
    }
    // The ok/ notes are clean in the rule layer too.
    let ok: Vec<_> = diagnostics
        .iter()
        .filter(|d| d.path.starts_with("ok/"))
        .cloned()
        .collect();
    assert!(ok.is_empty(), "{}", show(&ok));
}

fn npc(body: &str) -> String {
    format!("---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\n{body}---\n")
}

fn sl(body: &str) -> String {
    format!("---\ntype: npc-sl\nschema: 1\n{body}---\n")
}

#[test]
#[allow(clippy::too_many_lines)] // One table of notes and their expected codes.
fn each_rule_reports_its_code() {
    use WbSeverity::{Error, Warning};
    let notes = [
        ("x/Nulls.md", npc("stage:\naliases:\n  - a\n  - null\n")),
        ("x/Newer.md", npc("status: dead\n").replace("schema: 1", "schema: 2")),
        (
            "x/Draft.md",
            "---\ntype: npc\nschema: 1\ncanon: idea\nstates:\n  - status: missing\n    gm_disposition: hostile\n---\n".to_string(),
        ),
        ("x/NoCanon.md", npc("").replace("canon: table\n", "")),
        ("x/Unknown.md", npc("colour: red\n")),
        ("x/Twin.md", npc("id: 019b3c00-0000-7000-8000-000000000029\n")),
        ("x/Keys.md", npc("names:\n  - name: A\n    kind: name\n    key: k1\n  - name: B\n    kind: name\n    key: k1\n")),
        ("x/Player.md", npc("tags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\nplot_hooks:\n  - x\n")),
        ("x/Secret.md", sl("canon: idea\ntags:\n  - audience/players\nabout: \"[[Baalthasar]]\"\n")),
        ("x/Orphan.md", sl("canon: table\n")),
        ("x/Wrong.md", sl("canon: table\nabout: \"[[Thaumatek]]\"\n")),
        ("x/Elsewhere.md", sl("canon: table\nuniverse: Other\nabout: \"[[Baalthasar]]\"\n")),
        ("x/Hralf.md", npc("names:\n  - name: Hralf\n    kind: name\n    cites: \"[[Hralf (SL)]]\"\n    key: n1\n")),
        ("x/Hralf (SL).md", sl("canon: table\nabout: \"[[Hralf]]\"\n")),
        ("x/Swap.md", npc("names:\n  - name: C\n    kind: name\n    replaces: b1\n    key: s1\n")),
        (
            "x/Overlay.md",
            sl("canon: table\nabout: \"[[Baalthasar]]\"\nnames:\n  - name: D\n    kind: name\n    replaces: b1\n    key: o1\n  - name: E\n    kind: name\n    replaces: zz\n    key: o2\n"),
        ),
        ("x/Kinds.md", npc("relations:\n  - kind: befriends\n    target: \"[[Askia]]\"\n    key: r1\n  - kind: child_of\n    target: \"[[Askia]]\"\n    key: r2\n")),
        ("x/Picture.md", npc("portrait: \"[[Bild.png]]\"\nproper_timeline: \"[[Bild.png]]\"\n")),
        ("x/Ref.md", npc("species: \"[[Doppel]]\"\n")),
        ("x/Doppel.md", String::new()),
        ("y/Doppel.md", String::new()),
        (
            "x/Mond.md",
            "---\ntype: calendar\nschema: 1\ncanon: table\nuniverse: Chronicles\nmodel: cycle\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\ndays_per_year: 360\nmonths:\n  - code: m1\n    days: 365\n---\n".to_string(),
        ),
        (
            "x/Zeitalter.md",
            "---\ntype: calendar\nschema: 1\ncanon: table\nuniverse: Chronicles\nmodel: era_prefixed\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\nepochs:\n  - {prefix: ZA1, start: 0}\n  - {prefix: ZA1, start: 1000}\n---\n".to_string(),
        ),
        (
            "x/Festkalender.md",
            "---\ntype: calendar\nschema: 1\ncanon: table\nuniverse: Chronicles\nmodel: cycle\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\nmonths:\n  - {code: m1, days: 30}\nintercalary:\n  - {code: fest, after_month: m1, days: 1}\n  - {code: nacht, after_month: m9, days: 1}\nleap:\n  - {every: 4, add_days: 1, after_month: fest}\n  - {every: 8, add_days: 1, after_month: xx}\n---\n".to_string(),
        ),
        ("x/Wirken.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 600}\n  to: {kind: exact, t: 700}\nfloruit:\n  from: {kind: exact, t: 550}\n  to: {kind: exact, t: 750}\n")),
        ("x/Innen.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 600}\n  to: {kind: exact, t: 700}\nfloruit:\n  from: {kind: approx, t: 620, pm: 10}\n  to: {kind: exact, t: 700}\n  note: belegt\n")),
        ("x/Offen.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  to: {kind: unknown, why: undecided}\nfloruit:\n  from: {kind: exact, t: 100}\n  to: {kind: exact, t: 900}\n")),
        ("x/Late.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 500}\n  to: {kind: exact, t: 400}\n")),
        (
            "x/Leer – Zeitlinie.md",
            "---\ntype: timeline\nschema: 1\ncanon: table\nuniverse: Chronicles\ncode: leer\nunit: a\n---\n".to_string(),
        ),
        ("x/Frac.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 280.5, timeline: \"[[Leer – Zeitlinie]]\"}\n")),
        ("x/Stale.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from:\n    kind: relative\n    ref: \"[[Erstkontakt Erde–Yggdrasil]]\"\n    rel: start_of\n    sort_derived: 999\n")),
        ("x/Offset.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from:\n    kind: relative\n    ref: \"[[Erstkontakt Erde–Yggdrasil]]\"\n    rel: after\n    offset: 3\n    offset_unit: km\n")),
        ("x/Henne.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: relative, ref: \"[[Ei]]\", rel: after}\n")),
        ("x/Ei.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: relative, ref: \"[[Henne]]\", rel: after}\n")),
        (
            "x/ERA-X1.md",
            "---\ntype: era\nschema: 1\ncanon: table\nuniverse: Chronicles\ncode: X1\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\napprox_margin: 5\nspan:\n  from: {kind: exact, t: 2000}\n  to: {kind: exact, t: 2100}\n---\n".to_string(),
        ),
        (
            "x/ERA-X2.md",
            "---\ntype: era\nschema: 1\ncanon: table\nuniverse: Chronicles\ncode: X2\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\napprox_margin: 7\nspan:\n  from: {kind: exact, t: 2000}\n  to: {kind: exact, t: 2100}\n---\n".to_string(),
        ),
        ("x/Tie.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: approx, t: 2050}\n")),
        ("x/Wander.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  to: {kind: exact, t: 1000}\nplacements:\n  - within: \"[[Midgard]]\"\n    from: {kind: exact, t: 100}\n    to: {kind: exact, t: 300}\n    key: w1\n  - within: \"[[Alfheimr]]\"\n    from: {kind: exact, t: 200}\n    key: w2\n")),
        ("x/Gone.md", npc("world: \"[[Yggdrasil]]\"\nstatus: active\nstates:\n  - status: missing\n    from: {kind: exact, t: 900}\n    key: s1\n")),
        ("x/Alt.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 500}\n  to: {kind: exact, t: 600}\neras:\n  - ERA-10\n")),
        ("x/Code.md", npc("world: \"[[Yggdrasil]]\"\ncontinuity: legends\neras:\n  - ERA-99\nplacements:\n  - within: \"[[Midgard]]\"\n    branch: zz\n    key: c1\n")),
        ("x/Lost.md", npc("span:\n  from: {kind: exact, t: 1}\n").replace("universe: Chronicles", "universe: Nirgends")),
        (
            "x/Karte.md",
            "---\ntype: frame\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags: [audience/players]\nframe_kind: plane\nworld: \"[[Yggdrasil]]\"\n---\n".to_string(),
        ),
        ("x/Pendler.md", npc("span:\n  from: {kind: exact, t: 1}\nplacements:\n  - frame: \"[[Karte]]\"\n    x: 1\n    y: 2\n    key: p1\n")),
        (
            "x/Ebene.md",
            "---\ntype: frame\nschema: 1\ncanon: table\nuniverse: Chronicles\nframe_kind: plane\nx_min: 0\nx_max: 100\ny_min: 0\ny_max: 100\nembedding:\n  in: \"[[Ebene2]]\"\n  transform: bbox\n---\n".to_string(),
        ),
        (
            "x/Ebene2.md",
            "---\ntype: frame\nschema: 1\ncanon: table\nuniverse: Chronicles\nframe_kind: plane\nembedding:\n  in: \"[[Ebene]]\"\n  transform: identity\n---\n".to_string(),
        ),
        ("x/Weit.md", npc("placements:\n  - frame: \"[[Ebene]]\"\n    x: 500\n    y: 5\n    key: w1\n  - frame: \"[[Ebene]]\"\n    lat: 10\n    lon: 20\n    key: w2\n")),
        (
            "x/Turm.md",
            "---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\nplacements:\n  - within: \"[[Kammer]]\"\n    key: t1\n---\n".to_string(),
        ),
        (
            "x/Kammer.md",
            "---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\nplacements:\n  - within: \"[[Turm]]\"\n    key: k1\n---\n".to_string(),
        ),
        ("x/Kurz.md", npc("world: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 500}\n  to: {kind: exact, t: 600}\nplacements:\n  - within: \"[[Midgard]]\"\n    from: {kind: exact, t: 700}\n    key: k1\n")),
        (
            "x/Hafen.md",
            "---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\nconnections:\n  - destination: \"[[Alfheimr]]\"\n    category: portal\n    key: c1\n---\n".to_string(),
        ),
        (
            "x/Fähre.md",
            "---\ntype: connection\nschema: 1\ncanon: table\nuniverse: Chronicles\norigin: \"[[Hafen]]\"\ndestination: \"[[Alfheimr]]\"\ncategory: portal\n---\n".to_string(),
        ),
        ("x/Anna.md", npc("relations:\n  - kind: child_of\n    target: \"[[Bert]]\"\n    key: r1\n")),
        ("x/Bert.md", npc("relations:\n  - kind: child_of\n    target: \"[[Anna]]\"\n    key: r1\n")),
        ("x/Herrschaft.md", npc("relations:\n  - kind: ruled_by\n    target: \"[[Anna]]\"\n    key: h1\n  - kind: ruled_by\n    target: \"[[Bert]]\"\n    key: h2\n")),
        ("x/B1.md", sl("canon: personal\nabout: \"[[Baalthasar]]\"\nsummary: eins\n")),
        ("x/B2.md", sl("canon: personal\nabout: \"[[Baalthasar]]\"\nsummary: zwei\n")),
        (
            "x/S9.md",
            "---\ntype: session\nschema: 1\ncanon: table\nuniverse: Chronicles\ncampaign: \"[[SG-1]]\"\nperspective: shared\narc: zz\n---\n".to_string(),
        ),
        ("x/Bild.png", String::new()),
        ("x/Askia.png", String::new()),
    ];
    let extra: Vec<(&str, &str)> = notes
        .iter()
        .map(|(path, content)| (*path, content.as_str()))
        .collect();
    let found = keys(&run(&["pilot"], &extra));
    let expected: BTreeSet<_> = [
        key(Error, "shape.nullInList", "x/Nulls.md", "aliases[1]"),
        key(Warning, "pack.newer", "x/Newer.md", "schema"),
        key(Warning, "key.required", "x/Draft.md", "universe"),
        key(Warning, "schema_any_of", "x/Draft.md", "states[0]"),
        key(Error, "key.required", "x/NoCanon.md", "canon"),
        key(Warning, "key.unknown", "x/Unknown.md", "colour"),
        key(Error, "id.duplicate", "x/Twin.md", "id"),
        key(Error, "id.duplicate", "pilot/Baalthasar.md", "id"),
        key(Error, "item.duplicateKey", "x/Keys.md", "names[1].key"),
        key(Error, "audience.gmOnlyKey", "x/Player.md", "plot_hooks"),
        key(Error, "audience.playersOnSl", "x/Secret.md", "tags"),
        key(Error, "audience.playersOnIdea", "x/Secret.md", "tags"),
        key(Error, "overlay.aboutMissing", "x/Orphan.md", "about"),
        key(Error, "overlay.aboutType", "x/Wrong.md", "about"),
        key(
            Error,
            "overlay.universeMismatch",
            "x/Elsewhere.md",
            "universe",
        ),
        key(Error, "overlay.direction", "x/Hralf.md", "names[0].cites"),
        key(Error, "overlay.notSl", "x/Swap.md", "names[0].replaces"),
        key(
            Error,
            "overlay.unknownKey",
            "x/Overlay.md",
            "names[1].replaces",
        ),
        key(
            Error,
            "relation.unknownKind",
            "x/Kinds.md",
            "relations[0].kind",
        ),
        key(
            Error,
            "link.targetType",
            "x/Kinds.md",
            "relations[1].target",
        ),
        key(Error, "link.targetType", "x/Picture.md", "proper_timeline"),
        key(Error, "name.duplicate", "pilot/Askia.md", ""),
        key(
            Warning,
            "calendar.daysPerYear",
            "x/Mond.md",
            "days_per_year",
        ),
        key(Warning, "calendar.epochs", "x/Zeitalter.md", "epochs[1]"),
        key(
            Error,
            "code.unknown",
            "x/Festkalender.md",
            "intercalary[1].after_month",
        ),
        key(
            Error,
            "code.unknown",
            "x/Festkalender.md",
            "leap[1].after_month",
        ),
        key(
            Warning,
            "time.floruitOutsideSpan",
            "x/Wirken.md",
            "floruit.from",
        ),
        key(
            Warning,
            "time.floruitOutsideSpan",
            "x/Wirken.md",
            "floruit.to",
        ),
        key(Error, "link_ambiguous", "x/Ref.md", "species"),
        key(Error, "time.fromAfterTo", "x/Late.md", "span.from"),
        key(
            Warning,
            "time.fractionWithoutCalendar",
            "x/Frac.md",
            "span.from",
        ),
        key(
            Warning,
            "time.staleSortDerived",
            "x/Stale.md",
            "span.from.sort_derived",
        ),
        key(
            Error,
            "time.offsetUnit",
            "x/Offset.md",
            "span.from.offset_unit",
        ),
        key(Error, "time.relativeCycle", "x/Henne.md", "span.from"),
        key(Error, "time.relativeCycle", "x/Ei.md", "span.from"),
        key(Warning, "time.eraMarginTie", "x/Tie.md", "span.from"),
        key(Warning, "time.trackOverlap", "x/Wander.md", "placements[1]"),
        key(Warning, "state.openDatedStatus", "x/Gone.md", "states[0]"),
        key(Warning, "time.eraOutsideSpan", "x/Alt.md", "eras[0]"),
        key(Error, "code.unknown", "x/Code.md", "continuity"),
        key(Error, "code.unknown", "x/Code.md", "eras[0]"),
        key(Error, "code.unknown", "x/Code.md", "placements[0].branch"),
        key(Error, "time.noTimeline", "x/Lost.md", "span.from"),
        key(
            Warning,
            "time.timelineDisagrees",
            "x/Pendler.md",
            "placements[0]",
        ),
        key(Error, "space.embeddingCycle", "x/Ebene.md", "embedding.in"),
        key(Error, "space.embeddingCycle", "x/Ebene2.md", "embedding.in"),
        key(Error, "space.outOfBounds", "x/Weit.md", "placements[0].x"),
        key(Error, "space.noFrame", "x/Weit.md", "placements[1]"),
        key(
            Error,
            "space.withinCycle",
            "x/Turm.md",
            "placements[0].within",
        ),
        key(
            Error,
            "space.withinCycle",
            "x/Kammer.md",
            "placements[0].within",
        ),
        key(
            Warning,
            "space.placementOutsideSpan",
            "x/Kurz.md",
            "placements[0]",
        ),
        key(
            Warning,
            "space.duplicateConnection",
            "x/Hafen.md",
            "connections[0]",
        ),
        key(
            Warning,
            "relation.inverseDisagrees",
            "x/Anna.md",
            "relations[0]",
        ),
        key(
            Warning,
            "relation.inverseDisagrees",
            "x/Bert.md",
            "relations[0]",
        ),
        key(
            Warning,
            "relation.functionalConflict",
            "x/Herrschaft.md",
            "relations[1]",
        ),
        key(Warning, "overlay.conflict", "x/B1.md", "summary"),
        key(Warning, "overlay.conflict", "x/B2.md", "summary"),
        key(Error, "code.unknown", "x/S9.md", "arc"),
    ]
    .into_iter()
    .collect();
    let missing: Vec<_> = expected.difference(&found).collect();
    let extra: Vec<_> = found
        .difference(&expected)
        .filter(|(_, code, _, _)| !code.starts_with("schema_") && !code.starts_with("link_"))
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:#?}\nextra {extra:#?}"
    );
}

fn ask(note: &str, op: &str, at: &str, audience: Audience) -> WbExplainRequest {
    WbExplainRequest {
        note: note.to_string(),
        op: op.to_string(),
        at: at.to_string(),
        field: None,
        branch: None,
        audience,
        canon_floor: None,
        prepared: false,
        frame: None,
    }
}

#[test]
fn explain_answers_over_the_pilot() {
    let vault = vault(&["pilot"], &[]);
    let answer = |request: WbExplainRequest| {
        let out = explain(&vault.input(), &request).expect("explained");
        (out.path.clone(), out.result["answer"].clone(), out)
    };
    // Text in the timeline's notation, and existence with its margin.
    let (path, exists, out) = answer(ask("Baalthasar", "exists", "500 n. A.", Audience::Players));
    assert_eq!(path, "pilot/Baalthasar.md");
    assert_eq!(exists, json!({"status": "yes"}));
    assert_eq!(out.timeline.as_deref(), Some("Yggdrasil – Zeitlinie"));
    // The players' view drops SL notes before anything is computed (C62).
    assert!(out.sls.is_empty(), "{:?}", out.sls);
    assert_eq!(out.result["sources"][0]["note"], "Baalthasar");
    let (_, exists, _) = answer(ask("Baalthasar", "exists", "285", Audience::Gm));
    assert_eq!(exists, json!({"status": "possibly"}));
    // An SL note stands for its subject.
    let (path, value, _) = answer(ask(
        "pilot/Baalthasar (Ideen)",
        "value",
        "500",
        Audience::Gm,
    ));
    assert_eq!(path, "pilot/Baalthasar.md");
    assert_eq!(value["value"], "active");
    // Containers through placements.
    let (_, position, _) = answer(ask(
        "Jolrog der Befreier",
        "position",
        "700",
        Audience::Players,
    ));
    assert_eq!(
        position["main"]["value"]["within"],
        json!(["Midgard", "Yggdrasil"])
    );
}

#[test]
fn explain_applies_sl_notes_for_the_view() {
    let sl = "---\ntype: npc-sl\nschema: 1\ncanon: personal\ntags:\n  - audience/gm\nabout: \"[[Baalthasar]]\"\nstates:\n  - status: dead\n    from: {kind: exact, t: 900}\n    key: s1\n---\n";
    let vault = vault(&["pilot"], &[("x/Baalthasar (SL).md", sl)]);
    let value = |audience| {
        explain(&vault.input(), &ask("Baalthasar", "value", "950", audience)).expect("explained")
    };
    let gm = value(Audience::Gm);
    assert_eq!(gm.result["answer"]["value"], "dead", "{}", gm.result);
    assert_eq!(gm.result["sources"][0]["note"], "Baalthasar (SL)");
    let players = value(Audience::Players);
    assert_eq!(
        players.result["answer"]["value"], "active",
        "{}",
        players.result
    );
}

#[test]
fn explain_refuses_what_it_cannot_read() {
    let vault = vault(&["pilot"], &[]);
    let refuse = |request| explain(&vault.input(), &request).expect_err("refused");
    assert_eq!(
        refuse(ask("Niemand", "exists", "500", Audience::Gm)),
        WbExplainError::UnknownNote("Niemand".to_string())
    );
    assert_eq!(
        refuse(ask("Baalthasar", "when", "500", Audience::Gm)),
        WbExplainError::UnknownOp("when".to_string())
    );
    assert!(matches!(
        refuse(ask("Baalthasar", "exists", "irgendwann", Audience::Gm)),
        WbExplainError::Time(_)
    ));
}

#[test]
fn rows_answer_model_notes_on_the_reference_timeline() {
    use vulcan_core::worldbuilding::check::{
        wb_rows, WbRow, WbRowQuery, WbRowsError, WbRowsRequest,
    };
    let hidden = "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\nworld: \"[[Yggdrasil]]\"\n---\n";
    let vault = vault(&["pilot"], &[("x/Verborgen.md", hidden)]);
    let status = vec!["note.status".to_string()];
    let none: Vec<String> = Vec::new();
    let query = |path| WbRowQuery {
        path,
        shown: &status,
    };
    let rows = [
        query("pilot/Baalthasar.md"),
        query("pilot/Jolrog der Befreier.md"),
        WbRowQuery {
            path: "pilot/Fall Askias.md",
            shown: &none,
        },
        query("pilot/Baalthasar (Ideen).md"),
        query("x/Verborgen.md"),
        query("Leute.base"),
    ];
    let request = |at: Option<&str>, timeline: Option<&str>, audience| WbRowsRequest {
        at: at.map(str::to_string),
        timeline: timeline.map(str::to_string),
        this: Some("Leute.base".to_string()),
        audience,
    };
    let model = |row: &WbRow| match row {
        WbRow::Model(wb) => wb.clone(),
        other => panic!("not a model row: {other:?}"),
    };

    // The universe's default timeline has no present to default to.
    assert_eq!(
        wb_rows(&vault.input(), &request(None, None, Audience::Gm), &rows),
        Err(WbRowsError::NoPresent("Erde – Zeitlinie".to_string()))
    );
    assert_eq!(
        wb_rows(
            &vault.input(),
            &request(None, Some("Niemand"), Audience::Gm),
            &rows
        ),
        Err(WbRowsError::UnknownTimeline("Niemand".to_string()))
    );

    // A model note stands for its timeline; `present` is the default time.
    let gm = wb_rows(
        &vault.input(),
        &request(None, Some("Baalthasar"), Audience::Gm),
        &rows,
    )
    .expect("answered");
    assert_eq!(gm.timeline.as_deref(), Some("Yggdrasil – Zeitlinie"));
    assert_eq!(
        serde_json::to_value(&gm.at).unwrap(),
        json!({"kind": "approx", "t": 1000})
    );
    let baalthasar = model(&gm.rows[0]);
    assert_eq!(baalthasar["exists"], json!({"status": "yes"}));
    assert_eq!(baalthasar["sort"]["value"]["core"], 280, "{baalthasar}");
    assert_eq!(baalthasar["span"]["timeline"], "Yggdrasil – Zeitlinie");
    assert_eq!(baalthasar["span"]["from"]["core"], 280);
    assert_eq!(baalthasar["values"]["status"]["value"], "active");
    let jolrog = model(&gm.rows[1]);
    assert_eq!(jolrog["exists"]["status"], "possibly");
    assert_eq!(
        jolrog["position"]["within_chain"],
        json!(["Midgard", "Yggdrasil"])
    );
    assert_eq!(jolrog["sort"], json!(null), "no span start");
    // An event without an end is over after its start's unit (C79).
    let fall = model(&gm.rows[2]);
    assert_eq!(fall["exists"]["status"], "no", "{fall}");
    assert_eq!(fall["values"], json!({}));
    // SL notes and other files keep their rows unchanged.
    assert_eq!(gm.rows[3], WbRow::Keep);
    assert_eq!(gm.rows[5], WbRow::Keep);
    assert!(matches!(gm.rows[4], WbRow::Model(_)));

    // `--at` in the reference timeline's notation.
    let at = wb_rows(
        &vault.input(),
        &request(Some("700"), Some("Yggdrasil – Zeitlinie"), Audience::Gm),
        &rows,
    )
    .expect("answered");
    assert_eq!(
        serde_json::to_value(&at.at).unwrap(),
        json!({"kind": "exact", "t": 700})
    );

    // On its day: the whole chain, outermost last; no shown temporal
    // field, no values.
    let on_its_day = wb_rows(
        &vault.input(),
        &request(Some("0"), Some("Yggdrasil – Zeitlinie"), Audience::Gm),
        &rows,
    )
    .expect("answered");
    let fall = model(&on_its_day.rows[2]);
    assert_eq!(
        fall["position"]["within_chain"],
        json!(["Askia", "Das verlorene Land", "Midgard", "Yggdrasil"]),
        "{fall}"
    );
    assert_eq!(fall["values"], json!({}));
}

#[test]
fn rows_in_the_players_view_drop_what_players_may_not_see() {
    use vulcan_core::worldbuilding::check::{
        players_visible, wb_rows, WbRow, WbRowQuery, WbRowsRequest,
    };
    let npc = |extra: &str| {
        format!("---\ntype: npc\nschema: 1\nuniverse: Chronicles\ntags:\n  - audience/players\n{extra}---\n")
    };
    let untagged =
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\n---\n".to_string();
    let notes = [
        ("x/Verborgen.md", untagged),
        ("x/Idee.md", npc("canon: idea\n")),
        ("x/Ohne.md", npc("")),
        ("x/Falsch.md", npc("canon: rumour\n")),
        ("x/Vorbereitet.md", npc("canon: table\ngm_status: prepared\n")),
        ("x/Offen.md", npc("canon: table\nportrait: \"[[Karte.png]]\"\n")),
        (
            "x/Baalthasar (Spieler).md",
            "---\ntype: npc-sl\nschema: 1\ncanon: table\ntags:\n  - audience/players\nabout: \"[[Baalthasar]]\"\n---\n".to_string(),
        ),
        ("img/Karte.png", "png".to_string()),
        ("img/Geheim.png", "png".to_string()),
    ];
    let extra: Vec<(&str, &str)> = notes
        .iter()
        .map(|(path, text)| (*path, text.as_str()))
        .collect();
    let vault = vault(&["pilot"], &extra);
    let visible = players_visible(&vault.input());
    for path in ["pilot/Baalthasar.md", "x/Offen.md", "img/Karte.png"] {
        assert!(visible.contains(path), "{path}: {visible:?}");
    }
    for path in [
        "x/Verborgen.md",
        "x/Idee.md",
        "x/Ohne.md",
        "x/Falsch.md",
        "x/Vorbereitet.md",
        "x/Baalthasar (Spieler).md",
        "pilot/Baalthasar (Ideen).md",
        "img/Geheim.png",
        "Leute.base",
    ] {
        assert!(!visible.contains(path), "{path}");
    }

    let status = vec!["note.status".to_string()];
    let rows: Vec<WbRowQuery<'_>> = [
        "pilot/Baalthasar.md",
        "x/Vorbereitet.md",
        "img/Karte.png",
        "img/Geheim.png",
    ]
    .into_iter()
    .map(|path| WbRowQuery {
        path,
        shown: &status,
    })
    .collect();
    let players = wb_rows(
        &vault.input(),
        &WbRowsRequest {
            at: Some("700".to_string()),
            timeline: Some("Yggdrasil – Zeitlinie".to_string()),
            this: None,
            audience: Audience::Players,
        },
        &rows,
    )
    .expect("answered");
    assert!(matches!(players.rows[0], WbRow::Model(_)));
    assert_eq!(players.rows[1], WbRow::Drop);
    // A file a player note references keeps its row; another does not.
    assert_eq!(players.rows[2], WbRow::Keep);
    assert_eq!(players.rows[3], WbRow::Drop);
}

#[test]
fn eras_whose_spans_name_each_other_are_a_cycle() {
    // C61: the check finishes, and both eras are reported.
    let era = |code: &str, other: &str| {
        format!(
            "---\ntype: era\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\ncode: {code}\nspan:\n  from:\n    kind: era\n    era: {other}\n    edge: end\n  to:\n    kind: approx\n    t: 900\n---\n"
        )
    };
    let first = era("ERA-91", "ERA-92");
    let second = era("ERA-92", "ERA-91");
    let found = run(
        &["pilot"],
        &[
            ("x/ERA-91 – Vor.md", &first),
            ("x/ERA-92 – Nach.md", &second),
        ],
    );
    for path in ["x/ERA-91 – Vor.md", "x/ERA-92 – Nach.md"] {
        assert!(
            found
                .iter()
                .any(|d| d.code == "time.relativeCycle" && d.path == path),
            "{path}: {}",
            show(&found)
        );
    }
}

#[test]
fn the_players_view_never_names_a_gm_only_place() {
    // C62: a note the players' view does not see is not used at all, and a
    // reference to it reads as unresolved.
    let place = "---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\n---\n";
    let wanderer = "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\nplacements:\n  - within: \"[[Geheimort]]\"\n    from:\n      kind: exact\n      t: 600\n    key: w1\n---\n";
    let vault = vault(
        &["pilot"],
        &[("x/Geheimort.md", place), ("x/Wanderer.md", wanderer)],
    );
    let position = |audience| {
        let out = explain(
            &vault.input(),
            &ask("Wanderer", "position", "700", audience),
        )
        .expect("explained");
        out.result["answer"].to_string()
    };
    let gm = position(Audience::Gm);
    assert!(gm.contains("Geheimort"), "{gm}");
    let players = position(Audience::Players);
    assert!(!players.contains("Geheimort"), "{players}");
    assert!(players.contains("#unresolved"), "{players}");
}

#[test]
fn structural_rules_are_checked_before_anything_else() {
    // Spec 2.2 and 11.3: integer-like and `__proto__` keys at any depth,
    // mixed reference objects, and a nesting limit of 32 levels.
    let head =
        "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\nworld: \"[[Yggdrasil]]\"\n";
    let ranks = format!("{head}ranks:\n  \"2\": second\n  \"010\": fine\n  \"1\": null\n---\n");
    let proto = format!("{head}traits:\n  __proto__:\n    polluted: true\n---\n");
    let mixed = format!(
        "{head}relations:\n  - kind: ally_of\n    target:\n      $id: 0190f2a1-0000-7000-8000-000000000001\n      $note: Hidden Name\n---\n"
    );
    let mut deep = format!("{head}deep:\n");
    for level in 1..32 {
        deep.push_str(&"  ".repeat(level));
        deep.push_str("a:\n");
    }
    deep.push_str(&"  ".repeat(32));
    deep.push_str("leaf: 1\n---\n");
    let vault = vault(
        &["pilot"],
        &[
            ("x/Ranks.md", &ranks),
            ("x/Proto.md", &proto),
            ("x/Mixed.md", &mixed),
            ("x/Deep.md", &deep),
        ],
    );
    let diagnostics = check(&vault.input());
    let of = |path: &str| {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.path == path)
            .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.at.as_str()))
            .collect::<Vec<_>>()
    };
    let ranks = of("x/Ranks.md");
    assert!(
        ranks.contains(&("shape.integerKey", "ranks.2")),
        "{ranks:?}"
    );
    // A key whose value is null is still in the data.
    assert!(
        ranks.contains(&("shape.integerKey", "ranks.1")),
        "{ranks:?}"
    );
    assert!(!ranks.iter().any(|(_, at)| *at == "ranks.010"), "{ranks:?}");
    // A `__proto__` key and too deep a note get only that diagnostic.
    assert_eq!(of("x/Proto.md"), [("shape.protoKey", "traits.__proto__")]);
    assert_eq!(of("x/Deep.md"), [("shape.tooDeep", "")]);
    let mixed = of("x/Mixed.md");
    assert!(
        mixed.contains(&("shape.mixedReference", "relations[0].target")),
        "{mixed:?}"
    );
}

#[test]
fn merge_and_derived_cycles_and_one_code_per_cause() {
    let timeline = |name: &str, parent: &str| {
        format!("---\ntype: timeline\nschema: 1\ncanon: table\nuniverse: Chronicles\nworld: \"[[Yggdrasil]]\"\ncode: {name}\nunit: a\nderived_from: \"[[{parent}]]\"\n---\n")
    };
    let place = |status: &str| {
        format!("---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\nworld: \"[[Yggdrasil]]\"\nstatus: {status}\n---\n")
    };
    let player_hralf = npc("tags:\n  - audience/players\nworld: \"[[Yggdrasil]]\"\nnames:\n  - name: Hralf\n    kind: name\n    cites: \"[[Hralf (SL)]]\"\n    key: n1\n");
    let vault = vault(
        &["pilot"],
        &[
            ("x/A.md", &npc("merged_into: \"[[B]]\"\n")),
            ("x/B.md", &npc("merged_into: \"[[C]]\"\n")),
            ("x/C.md", &npc("merged_into: \"[[A]]\"\n")),
            ("x/D.md", &npc("merged_into: \"[[A]]\"\n")),
            ("x/T1.md", &timeline("t1", "T2")),
            ("x/T2.md", &timeline("t2", "T1")),
            ("x/Lost.md", &place("lost")),
            ("x/Hralf.md", &player_hralf),
            (
                "x/Hralf (SL).md",
                &sl("canon: table\nabout: \"[[Hralf]]\"\n"),
            ),
        ],
    );
    let diagnostics = check(&vault.input());
    let find = |path: &str, code: &str| {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.path == path && diagnostic.code == code)
            .map(|diagnostic| (diagnostic.at.clone(), diagnostic.related_paths.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        find("x/A.md", "id.mergeCycle"),
        [(
            "merged_into".to_string(),
            vec!["x/B.md".to_string(), "x/C.md".to_string()]
        )]
    );
    assert_eq!(find("x/C.md", "id.mergeCycle").len(), 1);
    // Leading into a cycle is not being in one.
    assert!(find("x/D.md", "id.mergeCycle").is_empty());
    assert_eq!(
        find("x/T1.md", "time.derivedCycle"),
        [("derived_from".to_string(), vec!["x/T2.md".to_string()])]
    );
    assert_eq!(find("x/T2.md", "time.derivedCycle").len(), 1);
    // `lost` is a location status (26590a8).
    let lost: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.path == "x/Lost.md" && diagnostic.at == "status")
        .collect();
    assert!(lost.is_empty(), "{lost:?}");
    // A player note citing its own SL note: the link rule only.
    assert_eq!(find("x/Hralf.md", "audience.linkRule").len(), 1);
    assert!(find("x/Hralf.md", "overlay.direction").is_empty());
}

#[test]
fn explicit_notes_stay_outside_the_collection() {
    // Spec 2.1: membership reads `tags`; `rating/explicit` notes are no
    // model notes, and one that also has an audience tag is reported.
    let tagged = npc("tags:\n  - rating/explicit\n  - audience/players\ncolour: red\n");
    let quiet = npc("tags:\n  - rating/explicit\ncolour: red\n");
    let vault = vault(
        &["pilot"],
        &[("x/Tagged.md", &tagged), ("x/Quiet.md", &quiet)],
    );
    let diagnostics = check(&vault.input());
    let of = |path: &str| {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.path == path)
            .map(|diagnostic| diagnostic.code.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("x/Tagged.md"), ["audience.explicitTagged"]);
    assert!(of("x/Quiet.md").is_empty(), "{:?}", of("x/Quiet.md"));
}

#[test]
fn codes_are_unique_within_their_owner() {
    // code.duplicate (spec 2.3) beyond the conformance set's branch case.
    let frame = "---\ntype: frame\nschema: 1\ncanon: table\nuniverse: Chronicles\nframe_kind: graph\nworld: \"[[Yggdrasil]]\"\n---\n";
    let at_node = |code: &str| {
        npc(&format!(
            "placements:\n  - frame: \"[[Netz]]\"\n    code: {code}\n    key: n1\n"
        ))
    };
    let era = "---\ntype: era\nschema: 1\ncanon: table\nuniverse: Chronicles\ntimeline: \"[[Yggdrasil – Zeitlinie]]\"\ncode: ERA-70\n---\n";
    let calendar = "---\ntype: calendar\nschema: 1\ncanon: table\nuniverse: Chronicles\nmodel: table\nmonths:\n  - {code: m1, days: 30}\nintercalary:\n  - {code: m1, days: 1, after_month: m1}\n---\n";
    let vault = vault(
        &["pilot"],
        &[
            ("x/Netz.md", frame),
            ("x/Eins.md", &at_node("k7")),
            ("x/Zwei.md", &at_node("k7")),
            ("x/Kontakt2.md", era),
            ("x/Kalender.md", calendar),
        ],
    );
    let diagnostics = check(&vault.input());
    let at = |path: &str| {
        diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.path == path && diagnostic.code == "code.duplicate")
            .map(|diagnostic| diagnostic.at.clone())
            .collect::<Vec<_>>()
    };
    // Different entities at one node code of one frame: both report.
    assert_eq!(at("x/Eins.md"), ["placements[0].code"]);
    assert_eq!(at("x/Zwei.md"), ["placements[0].code"]);
    // An era code twice on one timeline: every holder reports.
    assert_eq!(at("x/Kontakt2.md"), ["code"]);
    assert_eq!(at("pilot/ERA-70 – Kontaktzeitalter.md"), ["code"]);
    // Months and intercalary periods share one namespace.
    assert_eq!(at("x/Kalender.md"), ["intercalary[0].code"]);
}

#[test]
fn story_folders_stay_outside_the_collection() {
    // Spec 2.1: story folders are excluded by path, whatever mdbase.yaml's
    // own excludes say; a broken typed note there gets no diagnostics.
    let broken =
        npc("colour: red\nrelations:\n  - kind: no_such_kind\n    target: \"[[Nobody]]\"\n");
    let vault = vault(
        &["pilot"],
        &[
            ("Stories/Fähre.md", &broken),
            ("Worlds/Chronicles/Stories/Kapitel 1.md", &broken),
            ("x/Draußen.md", &broken),
        ],
    );
    let diagnostics = check(&vault.input());
    let paths: std::collections::BTreeSet<&str> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.path.as_str())
        .collect();
    assert!(!paths.contains("Stories/Fähre.md"), "{paths:?}");
    assert!(
        !paths.contains("Worlds/Chronicles/Stories/Kapitel 1.md"),
        "{paths:?}"
    );
    // The same note outside a story folder is checked.
    assert!(paths.contains("x/Draußen.md"), "{paths:?}");
}

#[test]
fn explain_answers_for_a_plan_on_request() {
    // C68: a prepared subject is hidden unless a GM view asks for the plan;
    // the players' view ignores the request.
    let raid = "---\ntype: event\nschema: 1\ncanon: personal\nuniverse: Chronicles\ntags:\n  - audience/gm\ngm_status: prepared\nworld: \"[[Yggdrasil]]\"\nspan:\n  from: {kind: exact, t: 600}\n  to: {kind: open}\n---\n";
    let vault = vault(&["pilot"], &[("x/Überfall.md", raid)]);
    let input = vault.input();
    let status = |audience: Audience, prepared: bool| {
        let request = WbExplainRequest {
            prepared,
            ..ask("Überfall", "exists", "650", audience)
        };
        match explain(&input, &request) {
            Ok(out) => out.result["answer"]["status"].clone(),
            Err(error) => json!(format!("{error:?}")),
        }
    };
    assert_eq!(status(Audience::Gm, false), "unknown");
    assert_eq!(status(Audience::Gm, true), "yes");
    // Players never see a prepared note at all (C62), flag or not.
    assert_eq!(status(Audience::Players, true), "UnknownNote(\"Überfall\")");
}

#[test]
fn explain_answers_outlines_in_a_frame() {
    // C75: `shape` answers shapeAt's outlines in the frame asked about,
    // with one trace per geometry track; it needs the frame.
    let frame = "---\ntype: frame\nschema: 1\ncanon: table\nuniverse: Chronicles\nframe_kind: plane\nunit: km\nx_min: 0\nx_max: 100\ny_min: 0\ny_max: 100\nworld: \"[[Yggdrasil]]\"\n---\n";
    let town = "---\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags: [audience/players]\nworld: \"[[Yggdrasil]]\"\ngeometry:\n  - frame: \"[[Stadtkarte]]\"\n    shape: polygon\n    points: [{x: 1, y: 1}, {x: 5, y: 1}, {x: 3, y: 4}]\n    label: Wall\n    key: w1\n---\n";
    let vault = vault(
        &["pilot"],
        &[("x/Stadtkarte.md", frame), ("x/Mauerstadt.md", town)],
    );
    let input = vault.input();
    let request = |frame: Option<&str>| WbExplainRequest {
        frame: frame.map(str::to_string),
        ..ask("Mauerstadt", "shape", "700", Audience::Gm)
    };
    let out = explain(&input, &request(Some("Stadtkarte"))).expect("explained");
    let main = &out.result["answer"]["main"];
    assert_eq!(main["status"], "value", "{}", out.result);
    assert_eq!(main["value"]["label"], "Wall");
    assert_eq!(main["value"]["key"], "w1");
    assert_eq!(
        out.result["trace"]["tracks"]["main"][0]["outcome"],
        "chosen"
    );
    assert!(matches!(
        explain(&input, &request(None)),
        Err(WbExplainError::NoFrame)
    ));
}
