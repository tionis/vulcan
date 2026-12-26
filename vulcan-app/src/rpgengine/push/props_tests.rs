//! Pushes of typed notes over v2 `properties`: frontmatter as `props`,
//! public tags only on pages players read, minted entity ids written back,
//! note names, and props conflicts.

use super::super::state::load_state;
use super::super::MemoryRpgEngine;
use super::tests::{engine, push, write};
use super::*;
use std::path::Path;

const HRALF: &str = "0193a000-0000-7000-8000-00000000e001";
const FURT: &str = "0193a000-0000-7000-8000-00000000e002";

fn fixture() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../vulcan-core/tests/fixtures/wb_pack"
    ))
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("dir");
    for entry in std::fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).expect("copy");
        }
    }
}

fn npc(id: Option<&str>, tags: &str, summary: &str) -> String {
    let id = id.map_or_else(String::new, |id| format!("id: {id}\n"));
    format!(
        "---\n{id}type: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags: [{tags}]\nsummary: {summary}\ncites: \"[[Furt]]\"\n---\nA ferryman.\n"
    )
}

/// A worldbuilding collection (the pack's pilot types) with two typed
/// notes and an untyped one under the route's root.
fn wb_vault() -> (tempfile::TempDir, VaultPaths) {
    let (dir, paths) = super::tests::vault();
    for folder in ["_types", "_schema", "_worldbuilding"] {
        copy_tree(&fixture().join(folder), &dir.path().join(folder));
    }
    write(
        &paths,
        "mdbase.yaml",
        "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: warn\n",
    );
    write(
        &paths,
        "Lore/Hralf.md",
        &npc(Some(HRALF), "audience/players, lorebook/x", "Ferryman"),
    );
    write(
        &paths,
        "Lore/Furt.md",
        &format!("---\nid: {FURT}\ntype: location\nschema: 1\ncanon: table\nuniverse: Chronicles\nname: Die Furt\ntags: [audience/players]\n---\nA ford.\n"),
    );
    write(
        &paths,
        "Lore/Overview.md",
        "---\ntags: [audience/players]\n---\nWhat is where.\n",
    );
    (dir, paths)
}

fn mapping(paths: &VaultPaths, path: &str) -> PushMapping {
    load_state(paths, "lore")
        .expect("state")
        .expect("saved")
        .pushed
        .get(path)
        .cloned()
        .unwrap_or_else(|| panic!("{path} is not mapped"))
}

fn props(engine: &MemoryRpgEngine, paths: &VaultPaths, path: &str) -> serde_json::Value {
    let id = mapping(paths, path).id;
    serde_json::from_str(
        &engine
            .props_of(&id)
            .unwrap_or_else(|| panic!("{path} has no props")),
    )
    .expect("props")
}

fn note_id(paths: &VaultPaths, path: &str) -> String {
    let text = std::fs::read_to_string(paths.vault_root().join(path)).expect("note");
    text.lines()
        .find_map(|line| line.strip_prefix("id: "))
        .expect("an id")
        .to_string()
}

#[test]
fn typed_notes_carry_their_frontmatter_and_adopt_the_ids_minted_for_them() {
    let (_dir, paths) = wb_vault();
    let engine = engine();
    engine.enable_properties(false);
    let report = push(&paths, &engine);
    assert_eq!(report.created, 3, "{report:#?}");

    let hralf = props(&engine, &paths, "Lore/Hralf.md");
    assert_eq!(hralf["type"], "npc");
    assert_eq!(hralf["summary"], "Ferryman");
    // Players read the page: only public tags travel.
    assert_eq!(hralf["tags"], serde_json::json!(["audience/players"]));
    // A reference to a typed note goes by its entity id.
    assert_eq!(hralf["cites"]["$id"], FURT);
    // The page's own id stays rpg-engine's; the entity id was minted.
    let minted = hralf["id"].as_str().expect("id").to_string();
    assert_ne!(minted, HRALF);
    assert_eq!(note_id(&paths, "Lore/Hralf.md"), minted);
    assert!(report
        .diagnostics
        .iter()
        .any(|d| d.path == "Lore/Hralf.md" && d.kind == "entity-id-minted"));
    let page = engine
        .page_now(&mapping(&paths, "Lore/Hralf.md").id)
        .expect("page");
    assert_eq!(page.entry.note_name.as_deref(), Some("Hralf"));
    assert_eq!(page.entry.entity_id.as_deref(), Some(minted.as_str()));
    // An entity page's title is its name, else the note's.
    assert_eq!(page.entry.title, "Hralf");
    let furt = engine
        .page_now(&mapping(&paths, "Lore/Furt.md").id)
        .expect("page");
    assert_eq!(furt.entry.title, "Die Furt");
    // An untyped note sends its audience tag alone.
    assert_eq!(
        props(&engine, &paths, "Lore/Overview.md"),
        serde_json::json!({"tags": ["audience/players"]})
    );
    // The vault keeps its private tags.
    let text = std::fs::read_to_string(paths.vault_root().join("Lore/Hralf.md")).expect("note");
    assert!(text.contains("lorebook/x"), "{text}");

    // Hralf's reference to Furt now names Furt's minted id: sent once more,
    // then nothing changes.
    let second = push(&paths, &engine);
    assert_eq!(second.refused + second.conflicts, 0, "{second:#?}");
    assert_eq!(
        props(&engine, &paths, "Lore/Hralf.md")["cites"]["$id"],
        note_id(&paths, "Lore/Furt.md")
    );
    let writes = engine.writes();
    let third = push(&paths, &engine);
    assert_eq!(third.unchanged, 3, "{third:#?}");
    assert_eq!(engine.writes(), writes);
}

#[test]
fn a_domain_readers_ids_are_kept() {
    let (_dir, paths) = wb_vault();
    let engine = engine();
    engine.enable_properties(true);
    let report = push(&paths, &engine);
    assert_eq!(report.created, 3, "{report:#?}");
    assert_eq!(props(&engine, &paths, "Lore/Hralf.md")["id"], HRALF);
    assert_eq!(note_id(&paths, "Lore/Hralf.md"), HRALF);
    assert!(!report
        .diagnostics
        .iter()
        .any(|d| d.kind == "entity-id-minted"));
}

#[test]
fn renaming_a_note_renames_it_in_rpg_engine() {
    let (_dir, paths) = wb_vault();
    let engine = engine();
    engine.enable_properties(true);
    push(&paths, &engine);
    let id = mapping(&paths, "Lore/Hralf.md").id;
    std::fs::rename(
        paths.vault_root().join("Lore/Hralf.md"),
        paths.vault_root().join("Lore/Hralf der Fährmann.md"),
    )
    .expect("rename");
    let report = push(&paths, &engine);
    assert_eq!(report.refused, 0, "{report:#?}");
    let page = engine.page_now(&id).expect("same page");
    assert_eq!(page.entry.note_name.as_deref(), Some("Hralf der Fährmann"));
    assert_eq!(
        mapping(&paths, "Lore/Hralf der Fährmann.md")
            .note_name
            .as_deref(),
        Some("Hralf der Fährmann")
    );
    let writes = engine.writes();
    assert_eq!(push(&paths, &engine).unchanged, 3);
    assert_eq!(engine.writes(), writes);
}

#[test]
fn a_typed_note_without_an_id_is_not_pushed() {
    let (_dir, paths) = wb_vault();
    write(
        &paths,
        "Lore/Hralf.md",
        &npc(None, "audience/players", "Ferryman"),
    );
    let engine = engine();
    engine.enable_properties(false);
    let report = push(&paths, &engine);
    assert_eq!(report.created, 2, "{report:#?}");
    assert!(report.actions.iter().any(
        |action| action.local_path == "Lore/Hralf.md" && action.kind == RpgPushActionKind::Skip
    ));
    assert!(report
        .diagnostics
        .iter()
        .any(|d| d.path == "Lore/Hralf.md" && d.kind == "entity-id-missing"));
}

#[test]
fn props_edited_in_the_app_are_not_overwritten() {
    let (_dir, paths) = wb_vault();
    let engine = engine();
    engine.enable_properties(true);
    push(&paths, &engine);
    let id = mapping(&paths, "Lore/Hralf.md").id;
    let edited = format!(
        r#"{{"id":"{HRALF}","type":"npc","schema":1,"canon":"table","universe":"Chronicles","tags":["audience/players"],"summary":"Edited in the app"}}"#
    );
    engine.edit_props_from_app(&id, &edited);
    write(
        &paths,
        "Lore/Hralf.md",
        &npc(Some(HRALF), "audience/players", "Changed in the vault"),
    );
    let report = push(&paths, &engine);
    assert_eq!(report.conflicts, 1, "{report:#?}");
    assert_eq!(engine.props_of(&id).as_deref(), Some(edited.as_str()));
}

#[test]
fn a_page_whose_tags_disagree_with_its_audience_is_refused() {
    let (_dir, paths) = wb_vault();
    // The body's tag makes the page a players' page; the frontmatter names
    // another audience tag.
    write(
        &paths,
        "Lore/Hralf.md",
        &npc(Some(HRALF), "audience/player/anna", "Ferryman")
            .replace("A ferryman.", "A ferryman. #audience/players"),
    );
    let engine = engine();
    engine.enable_properties(true);
    let report = push(&paths, &engine);
    assert!(
        report
            .actions
            .iter()
            .any(|action| action.local_path == "Lore/Hralf.md"
                && action.kind == RpgPushActionKind::Refused
                && action
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("props.audienceMismatch"))),
        "{report:#?}"
    );
}

#[test]
fn a_typed_note_outside_a_worldbuilding_collection_sends_only_its_tag() {
    let (_dir, paths) = super::tests::vault();
    write(
        &paths,
        "Lore/Hralf.md",
        &npc(Some(HRALF), "audience/players, lorebook/x", "Ferryman"),
    );
    let engine = engine();
    engine.enable_properties(true);
    let report = push(&paths, &engine);
    assert_eq!(report.created, 1, "{report:#?}");
    assert_eq!(
        props(&engine, &paths, "Lore/Hralf.md"),
        serde_json::json!({"tags": ["audience/players"]})
    );
    let writes = engine.writes();
    assert_eq!(push(&paths, &engine).unchanged, 1);
    assert_eq!(engine.writes(), writes);
}

#[test]
fn a_wiki_without_a_world_gets_only_audience_tags() {
    let (_dir, paths) = wb_vault();
    let engine = engine();
    engine.enable_properties(false);
    engine.set_typed(false);
    let report = push(&paths, &engine);
    assert_eq!(report.created, 3, "{report:#?}");
    assert_eq!(
        props(&engine, &paths, "Lore/Hralf.md"),
        serde_json::json!({"tags": ["audience/players"]})
    );
    assert_eq!(note_id(&paths, "Lore/Hralf.md"), HRALF);
}

#[test]
fn pages_made_before_properties_get_their_tags_on_the_next_push() {
    let (_dir, paths) = super::tests::vault();
    write(
        &paths,
        "Lore/Plain.md",
        "---\ntags: [audience/gm]\n---\nA secret.\n",
    );
    let engine = engine();
    engine.switch_to_v2();
    push(&paths, &engine);
    let id = mapping(&paths, "Lore/Plain.md").id;
    assert!(engine.props_of(&id).is_none());
    engine.enable_properties(false);
    let report = push(&paths, &engine);
    assert_eq!(report.updated, 1, "{report:#?}");
    assert_eq!(
        engine.props_of(&id).as_deref(),
        Some(r#"{"tags":["audience/gm"]}"#)
    );
    // The page gets its note name with them, and keeps it.
    assert_eq!(
        engine
            .page_now(&id)
            .and_then(|page| page.entry.note_name)
            .as_deref(),
        Some("Plain")
    );
    let again = push(&paths, &engine);
    assert_eq!((again.updated, again.refused), (0, 0), "{again:#?}");
}

#[test]
fn a_child_made_gms_only_for_its_parents_replace_moves_its_tag_too() {
    let (_dir, paths) = super::tests::vault();
    write(
        &paths,
        "Lore/Secrets/Secrets.md",
        "---\ntags: [audience/gm]\n---\nThe cult.\n",
    );
    write(
        &paths,
        "Lore/Secrets/Cult.md",
        "---\ntags: [audience/players]\n---\nRobes.\n",
    );
    let engine = engine();
    engine.enable_properties(false);
    push(&paths, &engine);
    write(
        &paths,
        "Lore/Secrets/Secrets.md",
        "---\ntags: [audience/players]\n---\nThe cult.\n",
    );
    let report = push(&paths, &engine);
    assert_eq!((report.replaced, report.refused), (2, 0), "{report:#?}");
    let cult = mapping(&paths, "Lore/Secrets/Cult.md").id;
    assert_eq!(
        engine.props_of(&cult).as_deref(),
        Some(r#"{"tags":["audience/players"]}"#)
    );
    let writes = engine.writes();
    assert_eq!(push(&paths, &engine).changes(), 0);
    assert_eq!(engine.writes(), writes);
}

#[test]
fn audience_tags_are_replaced_in_place() {
    assert_eq!(
        with_audience_tag(
            r#"{"type":"npc","tags":["x","audience/players","y","audience/gm"]}"#,
            "audience/gm"
        )
        .map(|(props, _)| props)
        .as_deref(),
        Some(r#"{"type":"npc","tags":["x","audience/gm","y"]}"#)
    );
    assert_eq!(
        with_audience_tag(r#"{"name":"N"}"#, "audience/gm")
            .map(|(props, _)| props)
            .as_deref(),
        Some(r#"{"name":"N","tags":["audience/gm"]}"#)
    );
}

#[test]
fn untyped_notes_carry_their_frontmatter_verbatim() {
    let (_dir, paths) = wb_vault();
    write(
        &paths,
        "Lore/Status.md",
        "---\nkind: status\ncanon: table\nhub: \"[[Furt]]\"\nsee: \"[[Overview]]\"\nelsewhere: \"[[Nowhere]]\"\ntags: [lorebook/x, audience/players]\n---\nWhere things stand.\n",
    );
    write(
        &paths,
        "Lore/Prep.md",
        "---\nkind: prep\n---\nNext time. #audience/gm\n",
    );
    let engine = engine();
    engine.enable_properties(true);
    let report = push(&paths, &engine);
    assert_eq!(report.refused, 0, "{report:#?}");
    let overview = mapping(&paths, "Lore/Overview.md").id;
    assert_eq!(
        engine
            .props_of(&mapping(&paths, "Lore/Status.md").id)
            .expect("props"),
        format!(
            r#"{{"kind":"status","canon":"table","hub":{{"$id":"{FURT}"}},"see":{{"$page":"{overview}"}},"elsewhere":{{"$note":"Nowhere"}},"tags":["audience/players"]}}"#
        )
    );
    // A tag written in the body still reaches rpg-engine.
    assert_eq!(
        engine
            .props_of(&mapping(&paths, "Lore/Prep.md").id)
            .as_deref(),
        Some(r#"{"kind":"prep","tags":["audience/gm"]}"#)
    );
    // Its file name travels as the note name, as a typed note's does.
    let status = mapping(&paths, "Lore/Status.md").id;
    assert_eq!(
        engine
            .page_now(&status)
            .and_then(|page| page.entry.note_name)
            .as_deref(),
        Some("Status")
    );
}

#[test]
fn the_packs_public_tag_prefixes_travel_to_player_pages() {
    let (dir, paths) = wb_vault();
    let pack = dir.path().join("_worldbuilding/pack.yaml");
    let text = std::fs::read_to_string(&pack).expect("pack");
    std::fs::write(
        &pack,
        text.replace(
            "public_tags:\n  - audience/\n",
            "public_tags:\n  - audience/\n  - region/\n",
        ),
    )
    .expect("pack");
    write(
        &paths,
        "Lore/Overview.md",
        "---\ntags: [audience/players, region/north, lorebook/x]\n---\nWhat is where.\n",
    );
    let engine = engine();
    // A wiki without a world: untyped pages still filter by the pack.
    engine.enable_properties(true);
    engine.set_typed(false);
    push(&paths, &engine);
    assert_eq!(
        props(&engine, &paths, "Lore/Overview.md"),
        serde_json::json!({"tags": ["audience/players", "region/north"]})
    );
}

#[test]
fn a_player_page_with_a_private_body_tag_is_held_back() {
    let (_dir, paths) = wb_vault();
    write(
        &paths,
        "Lore/Rumor.md",
        "---\nkind: rumor\ntags: [audience/players]\n---\nSaid at the inn. #lorebook/x and #audience/players\n",
    );
    write(
        &paths,
        "Lore/Open.md",
        "---\nkind: rumor\n---\nKnown to all. #audience/players\n",
    );
    write(
        &paths,
        "Lore/Secret.md",
        "---\nkind: prep\ntags: [audience/gm]\n---\nOnly us. #lorebook/x\n",
    );
    let engine = engine();
    engine.enable_properties(true);
    let report = push(&paths, &engine);
    assert_eq!(report.refused, 0, "{report:#?}");
    let state = load_state(&paths, "lore").expect("state").expect("saved");
    assert!(!state.pushed.contains_key("Lore/Rumor.md"), "{report:#?}");
    let diagnostic = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.kind == "private-body-tag")
        .expect("reported");
    assert!(diagnostic.message.contains("#lorebook/x"), "{diagnostic:?}");
    assert!(
        !diagnostic.message.contains("#audience/players"),
        "{diagnostic:?}"
    );
    // Public body tags on a players' page, and any body tag on a GMs'
    // page, stay in the body as literal text.
    assert!(state.pushed.contains_key("Lore/Open.md"));
    assert!(state.pushed.contains_key("Lore/Secret.md"));
    assert_eq!(
        engine
            .page_now(&state.pushed["Lore/Secret.md"].id)
            .expect("page")
            .markdown,
        "Only us. \\#lorebook/x\n"
    );
}
