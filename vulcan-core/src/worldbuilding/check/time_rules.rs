//! The time rules of the rule layer (spec 4.6, 5.2–5.9, 6.4, 10): the
//! timeline a value is on, codes that must exist there, and values that
//! contradict themselves, overlap or are stale.

use super::{diagnostic, link_name, reference_name, Note, Target, World};
use crate::worldbuilding::check::WbDiagnostic;
use crate::worldbuilding::overlay::SlotItem;
use crate::worldbuilding::position::{Dated, Placement};
use crate::worldbuilding::time::{
    time_unit_seconds, Calendar, Comparison, Entity, Era, EraEdge, Resolution, Span, TimeContext,
    TimeValue, Timeline,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The name standing for a universe's implicit timeline (spec 5.2 step 5).
pub(super) fn implicit(universe: &str) -> String {
    format!("\u{0}implicit:{universe}")
}

#[derive(Default)]
pub(super) struct Universe {
    pub(super) default_timeline: Option<String>,
    continuities: BTreeSet<String>,
}

/// One validity of a note: a `from`/`to` pair (or an era) with the
/// timeline its values are on.
struct Validity<'n> {
    /// The item path: `span`, `placements[1]`, `span.claims[0]`.
    at: String,
    item: &'n Map<String, Value>,
    /// The timeline of the item (spec 5.2 steps 1–5), if it resolves.
    timeline: Option<String>,
    placement: bool,
}

impl Validity<'_> {
    fn edge(&self, edge: &str) -> Option<&Value> {
        self.item.get(edge).filter(|value| value.is_object())
    }

    /// The item's first time value, where a span-level fault is reported
    /// (spec diagnostics, Form): `span.from`, else `span.to`.
    fn first_value(&self) -> String {
        match ["from", "to"]
            .into_iter()
            .find(|edge| self.item.contains_key(*edge))
        {
            Some(edge) => self.path(edge),
            None => self.at.clone(),
        }
    }

    fn path(&self, key: &str) -> String {
        if self.at.is_empty() {
            key.to_string()
        } else {
            format!("{}.{key}", self.at)
        }
    }

    fn is_truth(&self) -> bool {
        self.item
            .get("stance")
            .and_then(Value::as_str)
            .unwrap_or("truth")
            == "truth"
            && self.item.get("retracted") != Some(&Value::Bool(true))
    }
}

/// The vault's timelines, calendars, eras and entities, for the rules.
pub(super) struct TimeModel {
    pub(super) timelines: BTreeMap<String, Timeline>,
    pub(super) calendars: BTreeMap<String, Calendar>,
    /// Timelines a calendar note points at.
    calendared: BTreeSet<String>,
    /// Timeline → era code → era.
    pub(super) eras: BTreeMap<String, BTreeMap<String, Era>>,
    /// Timeline → era code → era note name.
    era_notes: BTreeMap<String, BTreeMap<String, String>>,
    /// Timeline → branch codes (its SL forms' included).
    branches: BTreeMap<String, BTreeSet<String>>,
    pub(super) entities: BTreeMap<String, Entity>,
    pub(super) universes: BTreeMap<String, Universe>,
    /// World note → its timeline.
    worlds: BTreeMap<String, String>,
    /// Frame or map note → (timeline, world).
    frames: BTreeMap<String, (Option<String>, Option<String>)>,
    /// Map note → the frame it renders.
    renders: BTreeMap<String, String>,
}

fn reference(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .and_then(reference_name)
        .map(|name| name.trim().to_string())
}

/// A bare era code: `Yggdrasil/ERA-60` is `ERA-60` (spec 5.7).
fn bare_code(code: &str) -> &str {
    code.rsplit('/').next().unwrap_or(code)
}

impl TimeModel {
    pub(super) fn new(world: &World<'_>) -> Self {
        let mut model = Self {
            timelines: BTreeMap::new(),
            calendars: BTreeMap::new(),
            calendared: BTreeSet::new(),
            eras: BTreeMap::new(),
            era_notes: BTreeMap::new(),
            branches: BTreeMap::new(),
            entities: BTreeMap::new(),
            universes: BTreeMap::new(),
            worlds: BTreeMap::new(),
            frames: BTreeMap::new(),
            renders: BTreeMap::new(),
        };
        model.add_infrastructure(world);
        model.add_sl_declarations(world);
        model.add_entities(world);
        model
    }

    /// Timelines, universes, frames and maps: what the resolver needs.
    fn add_infrastructure(&mut self, world: &World<'_>) {
        let object = |note: &Note<'_>| Value::Object(note.value.clone());
        // Infrastructure first: the resolver needs timelines and worlds.
        for note in &world.notes {
            let name = link_name(note.path()).to_string();
            match (note.base_type(), note.is_sl()) {
                ("timeline", false) => {
                    if let Ok(timeline) = serde_json::from_value::<Timeline>(object(note)) {
                        if let Some(of) = reference(note.value.get("world")) {
                            self.worlds.insert(of, name.clone());
                        }
                        let codes = timeline.branches.iter().map(|branch| branch.code.clone());
                        self.branches.entry(name.clone()).or_default().extend(codes);
                        self.timelines.insert(name, timeline);
                    }
                }
                ("universe", false) => {
                    if let Some(code) = note.string("code") {
                        let universe = self.universes.entry(code.to_string()).or_default();
                        universe.default_timeline = reference(note.value.get("default_timeline"));
                        universe
                            .continuities
                            .extend(strings(note.value.get("continuities")));
                    }
                }
                ("frame" | "map", false) => {
                    self.frames.insert(
                        name.clone(),
                        (
                            reference(note.value.get("timeline")),
                            reference(note.value.get("world")),
                        ),
                    );
                    if let Some(frame) = reference(note.value.get("frame")) {
                        self.renders.insert(name, frame);
                    }
                }
                _ => {}
            }
        }
    }

    /// GM-only branches and continuities from SL forms of timelines and universes.
    fn add_sl_declarations(&mut self, world: &World<'_>) {
        // SL forms of timelines and universes declare GM-only branches and
        // continuities. The computations use a timeline's own branches,
        // then those of its SL forms the view keeps, in name order (C69).
        let mut sl_notes: Vec<&Note<'_>> = world.notes.iter().filter(|note| note.is_sl()).collect();
        sl_notes.sort_by_key(|note| note.path());
        for note in sl_notes {
            let Some(subject) = world.subject(note) else {
                continue;
            };
            match note.base_type() {
                "timeline" => {
                    let subject_name = link_name(subject.path()).to_string();
                    if let Some(timeline) = self.timelines.get_mut(&subject_name) {
                        let branches: Vec<crate::worldbuilding::time::Branch> = note
                            .value
                            .get("branches")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|branch| serde_json::from_value(branch.clone()).ok())
                            .collect();
                        for branch in branches {
                            let known = timeline.branches.iter().any(
                                |own: &crate::worldbuilding::time::Branch| own.code == branch.code,
                            );
                            if !known {
                                timeline.branches.push(branch);
                            }
                        }
                    }
                    let codes = note
                        .value
                        .get("branches")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|branch| branch.get("code").and_then(Value::as_str))
                        .map(str::to_string);
                    self.branches
                        .entry(link_name(subject.path()).to_string())
                        .or_default()
                        .extend(codes);
                }
                "universe" => {
                    if let Some(code) = subject.string("code") {
                        self.universes
                            .entry(code.to_string())
                            .or_default()
                            .continuities
                            .extend(strings(note.value.get("continuities")));
                    }
                }
                _ => {}
            }
        }
    }

    /// Calendars, eras and every entity, with the timeline it resolves on.
    fn add_entities(&mut self, world: &World<'_>) {
        let object = |note: &Note<'_>| Value::Object(note.value.clone());
        for note in &world.notes {
            if note.is_sl() {
                continue;
            }
            let name = link_name(note.path()).to_string();
            let timeline = self.note_timeline(world, note);
            match note.base_type() {
                "calendar" => {
                    if let Ok(calendar) = serde_json::from_value::<Calendar>(object(note)) {
                        if let Some(timeline) = reference(note.value.get("timeline")) {
                            self.calendared.insert(timeline);
                        }
                        self.calendars
                            .insert(format!("[[{name}]]"), calendar.clone());
                        self.calendars.insert(name.clone(), calendar);
                    }
                }
                "era" => {
                    if let (Some(code), Some(timeline)) = (note.string("code"), &timeline) {
                        let era: Era = serde_json::from_value(object(note)).unwrap_or_default();
                        self.eras
                            .entry(timeline.clone())
                            .or_default()
                            .insert(code.to_string(), era);
                        self.era_notes
                            .entry(timeline.clone())
                            .or_default()
                            .insert(code.to_string(), name.clone());
                    }
                }
                _ => {}
            }
            let mut entity: Entity = serde_json::from_value(object(note)).unwrap_or_default();
            entity.type_name = note.base_type().to_string();
            // Entities are compared by the timeline they resolve on.
            entity.timeline = timeline;
            self.entities.insert(name, entity);
        }
    }

    /// The universe of a note (its own, else its subject's).
    pub(super) fn universe<'w>(world: &'w World<'_>, note: &'w Note<'_>) -> Option<&'w str> {
        note.string("universe").or_else(|| {
            world
                .subject(note)
                .and_then(|subject| subject.string("universe"))
        })
    }

    /// Spec 5.2 steps 3–5 for a note (inherited from the subject on SL
    /// forms).
    pub(super) fn note_timeline(&self, world: &World<'_>, note: &Note<'_>) -> Option<String> {
        let subject = world.subject(note);
        let key = |key: &str| {
            reference(note.value.get(key))
                .or_else(|| subject.and_then(|subject| reference(subject.value.get(key))))
        };
        if let Some(timeline) = key("timeline") {
            return Some(timeline);
        }
        if let Some(timeline) = key("world").and_then(|of| self.worlds.get(&of)) {
            return Some(timeline.clone());
        }
        // A location a timeline names as its world is its own world.
        let own = link_name(subject.unwrap_or(note).path());
        if let Some(timeline) = self.worlds.get(own) {
            return Some(timeline.clone());
        }
        let universe = Self::universe(world, note)?;
        let declared = self.universes.get(universe)?;
        Some(
            declared
                .default_timeline
                .clone()
                .unwrap_or_else(|| implicit(universe)),
        )
    }

    /// Spec 5.2 steps 1–2 for an item, falling back to the note's.
    fn item_timeline(
        &self,
        item: &Map<String, Value>,
        placement: bool,
        note_timeline: Option<&String>,
    ) -> Option<String> {
        if let Some(timeline) = reference(item.get("timeline")) {
            return Some(timeline);
        }
        if placement {
            if let Some(timeline) = self.frame_timeline(item) {
                return Some(timeline);
            }
        }
        note_timeline.cloned()
    }

    /// The timeline of a placement's frame (spec 5.2 step 2).
    fn frame_timeline(&self, item: &Map<String, Value>) -> Option<String> {
        let mut frame = reference(item.get("frame"))?;
        if let Some(rendered) = self.renders.get(&frame) {
            frame = rendered.clone();
        }
        let (timeline, of) = self.frames.get(&frame)?;
        timeline
            .clone()
            .or_else(|| of.as_ref().and_then(|of| self.worlds.get(of).cloned()))
    }

    /// Why a placement certainly lies outside the entity's span, if it
    /// does (`space.placementOutsideSpan`): both on the note's timeline.
    pub(super) fn outside_span(
        &self,
        world: &World<'_>,
        note: &Note<'_>,
        item: &Map<String, Value>,
        span: &Span,
    ) -> Option<String> {
        let name = self.note_timeline(world, note)?;
        if self.item_timeline(item, true, Some(&name)).as_ref() != Some(&name) {
            return None;
        }
        let timeline = self.timeline(&name)?;
        let context = self.context(&name, timeline);
        let (item_from, item_to) = if let Some(era) = item.get("era").and_then(Value::as_str) {
            let era = TimeValue::Era {
                era: bare_code(era).to_string(),
                edge: EraEdge::Within,
            };
            match context.resolve(&era) {
                Resolution::Bounds(bounds) => (bounds.lo, bounds.hi),
                _ => return None,
            }
        } else {
            let from = item.get("from").and_then(parse);
            let to = item.get("to").and_then(parse);
            if from.is_none() && to.is_none() {
                return None;
            }
            let (from, to) = context.window(from.as_ref(), to.as_ref());
            (from.lo, to.hi)
        };
        let (from, to) = context.window(span.from.as_ref(), span.to.as_ref());
        if item_to <= from.lo {
            Some("the placement ends before the entity exists".to_string())
        } else if item_from >= to.hi {
            Some("the placement starts after the entity's existence ends".to_string())
        } else {
            None
        }
    }

    fn timeline(&self, name: &str) -> Option<&Timeline> {
        self.timelines.get(name)
    }

    pub(super) fn context<'m>(&'m self, name: &'m str, timeline: &'m Timeline) -> TimeContext<'m> {
        static NONE: BTreeMap<String, Era> = BTreeMap::new();
        TimeContext {
            timeline,
            code: name,
            calendars: &self.calendars,
            eras: self.eras.get(name).unwrap_or(&NONE),
            entities: &self.entities,
        }
    }
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = String> + '_ {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
}

fn parse(value: &Value) -> Option<TimeValue> {
    serde_json::from_value(value.clone()).ok()
}

fn is_fraction(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_f64)
        .is_some_and(|x| x.is_finite() && x.fract() != 0.0)
}

impl World<'_> {
    /// Ties stored under the inverse name of a functional kind, by the path
    /// of the note they point at (spec 4.7: either name may be stored).
    fn incoming_functional(&self, model: &TimeModel) -> &BTreeMap<String, Vec<super::IncomingTie>> {
        self.incoming_functional.get_or_init(|| {
            let kinds = super::relation_rules::kind_table(&self.input.pack.relation_kinds);
            let mut incoming: BTreeMap<String, Vec<super::IncomingTie>> = BTreeMap::new();
            for holder in self.notes.iter().filter(|note| !note.is_sl()) {
                let mut timeline = None;
                for item in holder
                    .value
                    .get("relations")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                {
                    let Some(info) = item
                        .get("kind")
                        .and_then(Value::as_str)
                        .and_then(|kind| kinds.get(kind))
                        .filter(|info| info.functional && info.inverse && !info.symmetric)
                    else {
                        continue;
                    };
                    let Some(Target::Note(target)) = item
                        .get("target")
                        .and_then(Value::as_str)
                        .and_then(|reference| self.resolve(reference))
                    else {
                        continue;
                    };
                    let timeline = timeline
                        .get_or_insert_with(|| model.note_timeline(self, holder))
                        .clone();
                    let mut item = item.clone();
                    item.insert(
                        "target".to_string(),
                        Value::String(format!("[[{}]]", link_name(holder.path()))),
                    );
                    incoming
                        .entry(target.to_string())
                        .or_default()
                        .push(super::IncomingTie {
                            kind: info.forward.clone(),
                            timeline,
                            item,
                        });
                }
            }
            incoming
        })
    }

    /// The subject an SL form overlays.
    pub(super) fn subject(&self, note: &Note<'_>) -> Option<&Note<'_>> {
        if !note.is_sl() {
            return None;
        }
        match note.string("about").and_then(|about| self.resolve(about)) {
            Some(Target::Note(path)) => self.note_index.get(path).map(|&index| &self.notes[index]),
            _ => None,
        }
    }

    /// The time rules of one note, and the `sort_derived` values a refresh
    /// writes.
    pub(super) fn time_rules(
        &self,
        model: &TimeModel,
        note: &Note<'_>,
        found: &mut Vec<WbDiagnostic>,
    ) -> Vec<SortRefresh> {
        let note_timeline = model.note_timeline(self, note);
        let mut rules = Rules {
            model,
            note,
            found,
            implicit: serde_json::from_value(json!({"unit": "a"})).unwrap_or_default(),
            refresh: Vec::new(),
        };
        let validities = validities(model, note, note_timeline.as_ref());
        rules.continuity(TimeModel::universe(self, note));
        let mut reported_no_timeline = false;
        for validity in &validities {
            if let Err(why) = rules.validity(validity) {
                if !reported_no_timeline {
                    reported_no_timeline = true;
                    rules.push("time.noTimeline", &validity.first_value(), why);
                }
            }
        }
        if let Some(name) = note_timeline.as_deref() {
            if let Some(timeline) = rules.lookup(name).cloned() {
                let context = model.context(name, &timeline);
                let span: Span = note
                    .value
                    .get("span")
                    .and_then(|span| serde_json::from_value(span.clone()).ok())
                    .unwrap_or_default();
                rules.eras(&context, name, &span, &validities);
                rules.floruit(&context, name, &span, &validities);
                rules.track_overlap(&context, name, &span, &validities);
                rules.open_dated_status(&context);
                let kinds = super::relation_rules::kind_table(&self.input.pack.relation_kinds);
                let functional: BTreeSet<&str> = kinds
                    .iter()
                    .filter(|(_, kind)| kind.functional && !kind.symmetric && !kind.inverse)
                    .map(|(name, _)| name.as_str())
                    .collect();
                let incoming: Vec<(String, Map<String, Value>)> = self
                    .incoming_functional(model)
                    .get(note.path())
                    .into_iter()
                    .flatten()
                    .filter(|tie| tie.timeline.as_deref() == Some(name))
                    .map(|tie| (tie.kind.clone(), tie.item.clone()))
                    .collect();
                rules.functional_conflict(&context, &functional, &incoming);
            }
        }
        rules.piece_overlap();
        let has_world = note.value.contains_key("world")
            || self
                .subject(note)
                .is_some_and(|subject| subject.value.contains_key("world"));
        if !has_world && note.value.contains_key("span") {
            rules.timeline_disagrees(note_timeline.as_ref(), &validities);
        }
        rules.refresh
    }

    /// Relative values whose spans refer to each other in a cycle
    /// (algorithms A.3.2): checked over the whole collection.
    pub(super) fn relative_cycles(&self, model: &TimeModel, out: &mut Vec<WbDiagnostic>) {
        // Note → the notes its span edges resolve through.
        let mut edges: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for note in self.notes.iter().filter(|note| !note.is_sl()) {
            let name = link_name(note.path()).to_string();
            let timeline = model.note_timeline(self, note);
            for edge in ["from", "to"] {
                let Some(value) = note.value.get("span").and_then(|span| span.get(edge)) else {
                    continue;
                };
                let target = match value.get("kind").and_then(Value::as_str) {
                    Some("relative") => reference(value.get("ref")),
                    Some("era") => value.get("era").and_then(Value::as_str).and_then(|code| {
                        timeline
                            .as_ref()
                            .and_then(|timeline| model.era_notes.get(timeline))
                            .and_then(|notes| notes.get(bare_code(code)))
                            .cloned()
                    }),
                    _ => None,
                };
                if let Some(target) = target {
                    edges
                        .entry(name.clone())
                        .or_default()
                        .push((target, format!("span.{edge}")));
                }
            }
        }
        let reaches = |from: &str, goal: &str| {
            let mut seen = BTreeSet::new();
            let mut queue = VecDeque::from([from.to_string()]);
            while let Some(next) = queue.pop_front() {
                if next == goal {
                    return true;
                }
                if !seen.insert(next.clone()) {
                    continue;
                }
                for (target, _) in edges.get(&next).into_iter().flatten() {
                    queue.push_back(target.clone());
                }
            }
            false
        };
        for note in self.notes.iter().filter(|note| !note.is_sl()) {
            let name = link_name(note.path());
            for (target, at) in edges.get(name).into_iter().flatten() {
                if reaches(target, name) {
                    out.push(diagnostic(
                        note,
                        "time.relativeCycle",
                        at,
                        format!("refers back to this note through `{target}`"),
                    ));
                }
            }
        }
    }
}

/// Whether `unit` converts to a timeline unit (algorithms A.3.2, C18).
fn convertible(unit: &str, timeline_unit: &str) -> bool {
    unit == timeline_unit
        || (time_unit_seconds(unit).is_some() && time_unit_seconds(timeline_unit).is_some())
}

/// Every validity of a note with the timeline of its values.
fn validities<'n>(
    model: &TimeModel,
    note: &'n Note<'_>,
    note_timeline: Option<&String>,
) -> Vec<Validity<'n>> {
    let mut out = Vec::new();
    let mut add = |at: String, item: &'n Map<String, Value>, placement: bool| {
        let timeline = model.item_timeline(item, placement, note_timeline);
        out.push(Validity {
            at,
            item,
            timeline,
            placement,
        });
    };
    for key in ["span", "floruit"] {
        if let Some(item) = note.value.get(key).and_then(Value::as_object) {
            add(key.to_string(), item, false);
            if key == "span" {
                for list in ["by_branch", "claims"] {
                    for (index, entry) in item
                        .get(list)
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        if let Some(entry) = entry.as_object() {
                            add(format!("span.{list}[{index}]"), entry, false);
                        }
                    }
                }
            }
        }
    }
    for (key, value) in &note.value {
        let Some(items) = value.as_array() else {
            continue;
        };
        for (index, item) in items.iter().enumerate() {
            let Some(item) = item.as_object() else {
                continue;
            };
            if ["from", "to", "era", "branch", "recur"]
                .iter()
                .any(|edge| item.contains_key(*edge))
                || key == "placements"
            {
                add(format!("{key}[{index}]"), item, key == "placements");
            }
        }
    }
    out
}

/// The time rules over one note.
struct Rules<'r, 'n> {
    model: &'r TimeModel,
    note: &'r Note<'n>,
    found: &'r mut Vec<WbDiagnostic>,
    /// The rules of a universe's implicit timeline.
    implicit: Timeline,
    /// `sort_derived` values to write: value path, the written number, the
    /// resolved core (spec 5.4).
    refresh: Vec<SortRefresh>,
}

/// A `sort_derived` that is missing or differs from its value's resolved
/// core: the value's path, what is written, and the core.
pub(super) type SortRefresh = (String, Option<f64>, f64);

const NO_ERA: &str = "does not exist on this timeline";

impl Rules<'_, '_> {
    fn push(&mut self, code: &str, at: &str, message: String) {
        self.found.push(diagnostic(self.note, code, at, message));
    }

    fn lookup(&self, name: &str) -> Option<&Timeline> {
        self.model
            .timeline(name)
            .or_else(|| name.starts_with('\u{0}').then_some(&self.implicit))
    }

    fn era_exists(&self, timeline: &str, code: &str) -> bool {
        self.model
            .eras
            .get(timeline)
            .is_some_and(|eras| eras.contains_key(bare_code(code)))
    }

    /// Continuity codes (spec 5.8).
    /// `continuity`, one code or a list of them (pack 6171803), names
    /// continuities of the universe.
    fn continuity(&mut self, universe: Option<&str>) {
        let Some(universe) = universe.and_then(|code| self.model.universes.get(code)) else {
            return;
        };
        let codes: Vec<(String, &str)> = match self.note.value.get("continuity") {
            Some(Value::String(code)) => vec![("continuity".to_string(), code.as_str())],
            Some(Value::Array(codes)) => codes
                .iter()
                .enumerate()
                .filter_map(|(index, code)| Some((format!("continuity[{index}]"), code.as_str()?)))
                .collect(),
            _ => return,
        };
        let unknown: Vec<(String, String)> = codes
            .into_iter()
            .filter(|(_, code)| *code != "none" && !universe.continuities.contains(*code))
            .map(|(at, code)| (at, code.to_string()))
            .collect();
        for (at, code) in unknown {
            let message = format!("continuity `{code}` is not declared by the universe");
            self.push("code.unknown", &at, message);
        }
    }

    /// The rules of one validity; `Err` when its values have no timeline.
    fn validity(&mut self, validity: &Validity<'_>) -> Result<(), String> {
        let has_time = ["from", "to"]
            .iter()
            .any(|edge| validity.edge(edge).is_some())
            || validity.item.contains_key("era");
        let Some(name) = validity.timeline.as_deref() else {
            return if has_time {
                Err(
                    "no timeline: set `timeline` or `world`, or a universe with a default timeline"
                        .to_string(),
                )
            } else {
                Ok(())
            };
        };
        let Some(timeline) = self.lookup(name).cloned() else {
            return if has_time {
                Err(format!("`{name}` is not a timeline"))
            } else {
                Ok(())
            };
        };
        if let Some(code) = validity.item.get("era").and_then(Value::as_str) {
            if !self.era_exists(name, code) {
                self.push(
                    "code.unknown",
                    &validity.path("era"),
                    format!("era `{code}` {NO_ERA}"),
                );
            }
        }
        if let Some(branch) = validity.item.get("branch").and_then(Value::as_str) {
            let known = self
                .model
                .branches
                .get(name)
                .is_some_and(|codes| codes.contains(branch));
            if branch != "unknown" && !known {
                let message = format!("branch `{branch}` is not declared on this timeline");
                self.push("code.unknown", &validity.path("branch"), message);
            }
        }
        if let Some(unit) = validity
            .item
            .get("recur")
            .and_then(|recur| recur.get("unit"))
            .and_then(Value::as_str)
        {
            if !convertible(unit, &timeline.unit) {
                let message = format!("`{unit}` cannot be converted to `{}`", timeline.unit);
                self.push("time.offsetUnit", &validity.path("recur.unit"), message);
            }
        }
        for edge in ["from", "to"] {
            if let Some(value) = validity.edge(edge) {
                self.value(value, &validity.path(edge), name, &timeline);
            }
        }
        if let (Some(from), Some(to)) = (
            validity.edge("from").and_then(parse),
            validity.edge("to").and_then(parse),
        ) {
            let same_timeline = ["from", "to"].iter().all(|edge| {
                validity
                    .edge(edge)
                    .and_then(|value| reference(value.get("timeline")))
                    .is_none_or(|timeline| timeline == name)
            });
            let context = self.model.context(name, &timeline);
            if same_timeline && context.before(&to, &from) == Comparison::Yes {
                self.push(
                    "time.fromAfterTo",
                    &validity.first_value(),
                    "`from` is after `to`".to_string(),
                );
            }
        }
        Ok(())
    }

    /// The rules of one time value at `at`, on the item's timeline unless
    /// it names its own (spec 5.2 step 1).
    fn value(&mut self, value: &Value, at: &str, item_timeline: &str, timeline: &Timeline) {
        let own = reference(value.get("timeline"));
        let (name, timeline) = match own.as_deref() {
            None => (item_timeline, timeline.clone()),
            Some(own) => {
                let Some(rules) = self.lookup(own).cloned() else {
                    self.push("time.noTimeline", at, format!("`{own}` is not a timeline"));
                    return;
                };
                (own, rules)
            }
        };
        let kind = value.get("kind").and_then(Value::as_str);
        if kind == Some("era") {
            if let Some(code) = value.get("era").and_then(Value::as_str) {
                if !self.era_exists(name, code) {
                    self.push(
                        "code.unknown",
                        &format!("{at}.era"),
                        format!("era `{code}` {NO_ERA}"),
                    );
                }
            }
        }
        if kind == Some("relative") {
            if let Some(unit) = value.get("offset_unit").and_then(Value::as_str) {
                if !convertible(unit, &timeline.unit) {
                    let message = format!("`{unit}` cannot be converted to `{}`", timeline.unit);
                    self.push("time.offsetUnit", &format!("{at}.offset_unit"), message);
                }
            }
        }
        let fractional = match kind {
            Some("exact" | "approx") => is_fraction(value.get("t")),
            Some("range") => is_fraction(value.get("min")) || is_fraction(value.get("max")),
            _ => false,
        };
        if fractional
            && timeline.unit == "a"
            && value.get("calendar").is_none()
            && timeline.notation.is_none()
            && !self.model.calendared.contains(name)
        {
            let message = "a fractional year, but the timeline has no calendar".to_string();
            self.push("time.fractionWithoutCalendar", at, message);
        }
        let context = self.model.context(name, &timeline);
        if matches!(kind, Some("era" | "relative")) {
            let written = value.get("sort_derived").and_then(Value::as_f64);
            let core = match parse(value).map(|value| context.resolve(&value)) {
                Some(Resolution::Bounds(bounds)) => bounds.core,
                _ => None,
            };
            if let Some(core) = core {
                #[allow(clippy::float_cmp)] // Tools write the core itself.
                let stale = written.is_some_and(|written| written != core);
                if stale {
                    let written = written.unwrap_or_default();
                    let message =
                        format!("`sort_derived` is {written}, but the value resolves to {core}");
                    self.push(
                        "time.staleSortDerived",
                        &format!("{at}.sort_derived"),
                        message,
                    );
                }
                #[allow(clippy::float_cmp)]
                if written != Some(core) {
                    self.refresh.push((at.to_string(), written, core));
                }
            }
        }
        if kind == Some("approx") && value.get("pm").is_none() {
            if let Some(t) = value.get("t").and_then(Value::as_f64) {
                if context.era_margin_tie(t) {
                    let message =
                        "two innermost eras of equal length have different margins".to_string();
                    self.push("time.eraMarginTie", at, message);
                }
            }
        }
    }

    /// `eras` codes that do not exist, or that the span cannot overlap
    /// (spec 5.7).
    fn eras(
        &mut self,
        context: &TimeContext<'_>,
        name: &str,
        span: &Span,
        validities: &[Validity<'_>],
    ) {
        // Bare codes resolve against the note's or its values' timelines.
        let mut timelines: BTreeSet<String> = validities
            .iter()
            .filter_map(|validity| validity.timeline.clone())
            .collect();
        timelines.extend(
            self.note
                .value
                .values()
                .filter(|value| value.get("kind").is_some())
                .filter_map(|value| reference(value.get("timeline"))),
        );
        let codes: Vec<(usize, String)> = self
            .note
            .value
            .get("eras")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, code)| code.as_str().map(|code| (index, code.to_string())))
            .collect();
        for (index, code) in codes {
            let at = format!("eras[{index}]");
            if !self.era_exists(name, &code) {
                if !timelines
                    .iter()
                    .any(|timeline| self.era_exists(timeline, &code))
                {
                    self.push("code.unknown", &at, format!("era `{code}` {NO_ERA}"));
                }
                continue;
            }
            if span.from.is_none() && span.to.is_none() {
                continue;
            }
            let era = TimeValue::Era {
                era: bare_code(&code).to_string(),
                edge: EraEdge::Within,
            };
            let Resolution::Bounds(era) = context.resolve(&era) else {
                continue;
            };
            let (from, to) = context.window(span.from.as_ref(), span.to.as_ref());
            if era.hi <= from.lo || era.lo >= to.hi {
                let message = format!("the entity's span cannot overlap `{code}`");
                self.push("time.eraOutsideSpan", &at, message);
            }
        }
    }

    /// A `floruit` that certainly begins before the span or ends after it
    /// (spec 5.6). Floruit never bounds existence, so this only warns, and
    /// only for values on the note's timeline.
    fn floruit(
        &mut self,
        context: &TimeContext<'_>,
        name: &str,
        span: &Span,
        validities: &[Validity<'_>],
    ) {
        let on_note_timeline = |at: &str| {
            validities
                .iter()
                .find(|validity| validity.at == at)
                .is_some_and(|validity| validity.timeline.as_deref() == Some(name))
        };
        let Some(floruit) = self
            .note
            .value
            .get("floruit")
            .and_then(|floruit| serde_json::from_value::<Span>(floruit.clone()).ok())
        else {
            return;
        };
        if !on_note_timeline("floruit") || !on_note_timeline("span") {
            return;
        }
        let (born, died) = context.window(span.from.as_ref(), span.to.as_ref());
        let (start, end) = context.window(floruit.from.as_ref(), floruit.to.as_ref());
        if floruit.from.is_some() && start.hi <= born.lo {
            let message = "the floruit begins before the entity's span".to_string();
            self.push("time.floruitOutsideSpan", "floruit.from", message);
        }
        if floruit.to.is_some() && end.lo >= died.hi {
            let message = "the floruit ends after the entity's span".to_string();
            self.push("time.floruitOutsideSpan", "floruit.to", message);
        }
    }

    /// Dated items of one track that certainly overlap (spec 6.4).
    fn track_overlap(
        &mut self,
        context: &TimeContext<'_>,
        name: &str,
        span: &Span,
        validities: &[Validity<'_>],
    ) {
        let placements: Vec<(usize, Placement)> = self
            .note
            .value
            .get("placements")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, item)| {
                let on_line = validities.iter().any(|validity| {
                    validity.placement
                        && validity.at == format!("placements[{index}]")
                        && validity.is_truth()
                        && validity.timeline.as_deref() == Some(name)
                });
                let placement: Placement = serde_json::from_value(item.clone()).ok()?;
                (on_line && placement.is_dated() && placement.recur.is_none())
                    .then_some((index, placement))
            })
            .collect();
        let mut groups: BTreeMap<(&str, Option<&str>), Vec<usize>> = BTreeMap::new();
        for (position, (_, placement)) in placements.iter().enumerate() {
            groups
                .entry((placement.track(), placement.branch.as_deref()))
                .or_default()
                .push(position);
        }
        let mut overlaps: Vec<(usize, usize)> = Vec::new();
        for members in groups.values() {
            let items: Vec<&Placement> = members.iter().map(|&at| &placements[at].1).collect();
            let closed = context.close_track(&items, self.note.base_type(), span.to.as_ref());
            let index_of = |item: &Placement| {
                placements
                    .iter()
                    .find(|(_, other)| std::ptr::eq(other, item))
                    .map_or(0, |(index, _)| *index)
            };
            for (at, a) in closed.iter().enumerate() {
                for b in &closed[at + 1..] {
                    if a.from.hi.max(b.from.hi) < a.to.lo.min(b.to.lo) {
                        let (x, y) = (index_of(a.item), index_of(b.item));
                        overlaps.push((x.min(y), x.max(y)));
                    }
                }
            }
        }
        for (first, second) in overlaps {
            let message = format!("overlaps `placements[{first}]` in the same track");
            self.push(
                "time.trackOverlap",
                &format!("placements[{second}]"),
                message,
            );
        }
    }

    /// A dated status item without an end shadows the top-level status
    /// (spec 4.6).
    fn open_dated_status(&mut self, context: &TimeContext<'_>) {
        let states: Vec<(usize, &Map<String, Value>)> = self
            .note
            .value
            .get("states")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
            .filter_map(|(index, item)| item.as_object().map(|item| (index, item)))
            .filter(|(_, item)| {
                item.contains_key("status")
                    && item
                        .get("stance")
                        .and_then(Value::as_str)
                        .unwrap_or("truth")
                        == "truth"
                    && item.get("retracted") != Some(&Value::Bool(true))
                    && item.get("recur").is_none()
                    && (item.contains_key("from") || item.contains_key("era"))
            })
            .collect();
        let mut open = Vec::new();
        for (index, item) in &states {
            if item.contains_key("to") || item.contains_key("era") {
                continue;
            }
            let Some(from) = item.get("from").and_then(parse) else {
                continue;
            };
            let succeeded = states.iter().any(|(other_index, other)| {
                other_index != index
                    && other
                        .get("from")
                        .and_then(parse)
                        .is_some_and(|later| context.before(&from, &later) == Comparison::Yes)
            });
            if !succeeded {
                open.push(*index);
            }
        }
        for index in open {
            let message = "a dated `status` without an end shadows the top-level `status`";
            self.push(
                "state.openDatedStatus",
                &format!("states[{index}]"),
                message.to_string(),
            );
        }
    }

    /// A functional kind with two targets at one time (spec 4.7): after
    /// closing the kind's items as a track, two dated items with different
    /// targets that certainly overlap, or two undated ones.
    /// Two pieces of a correlation, windows on the same side, that certainly
    /// overlap as half-open intervals (spec 5.9); a missing edge is open.
    /// Reported at the later piece; pieces on different sides are not
    /// compared.
    fn piece_overlap(&mut self) {
        if self.note.base_type() != "correlation" {
            return;
        }
        let note = self.note;
        let windows: Vec<Option<(bool, f64, f64)>> = note
            .value
            .get("pieces")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|piece| {
                let piece = piece.as_object()?;
                if piece.get("retracted") == Some(&Value::Bool(true)) {
                    return None;
                }
                let on_b = piece.get("on").and_then(Value::as_str) == Some("b");
                let name = reference(note.value.get(if on_b { "b" } else { "a" }))?;
                let timeline = self.lookup(&name)?.clone();
                let context = self.model.context(&name, &timeline);
                let edge = |key: &str, open: f64| -> Option<(f64, f64)> {
                    let Some(value) = piece.get(key) else {
                        return Some((open, open));
                    };
                    let value: TimeValue = serde_json::from_value(value.clone()).ok()?;
                    match context.resolve(&value) {
                        Resolution::Bounds(bounds) => Some((bounds.lo, bounds.hi)),
                        _ => None,
                    }
                };
                let (_, from_hi) = edge("from", f64::NEG_INFINITY)?;
                let (to_lo, _) = edge("to", f64::INFINITY)?;
                Some((on_b, from_hi, to_lo))
            })
            .collect();
        for (later, window) in windows.iter().enumerate() {
            let Some((side, from_hi, to_lo)) = window else {
                continue;
            };
            let overlaps =
                windows[..later]
                    .iter()
                    .flatten()
                    .any(|(other_side, other_from, other_to)| {
                        other_side == side && from_hi.max(*other_from) < to_lo.min(*other_to)
                    });
            if overlaps {
                self.push(
                    "time.pieceOverlap",
                    &format!("pieces[{later}]"),
                    "this piece's window overlaps an earlier piece's on the same side".to_string(),
                );
            }
        }
    }

    /// More than one target of a functional kind at one time (spec 4.7):
    /// this note's items of the forward kind, and `incoming` ties other
    /// notes store under its inverse name. Reported at the later own item.
    fn functional_conflict(
        &mut self,
        context: &TimeContext<'_>,
        functional: &BTreeSet<&str>,
        incoming: &[(String, Map<String, Value>)],
    ) {
        let mut by_kind: BTreeMap<&str, Vec<(Option<usize>, SlotItem)>> = BTreeMap::new();
        for (index, item) in self
            .note
            .value
            .get("relations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(item) = item.as_object() else {
                continue;
            };
            let Some(kind) = item.get("kind").and_then(Value::as_str) else {
                continue;
            };
            if super::relation_rules::is_truth(item) && functional.contains(kind) {
                by_kind
                    .entry(kind)
                    .or_default()
                    .push((Some(index), SlotItem::new(item, "target")));
            }
        }
        for (kind, item) in incoming {
            if super::relation_rules::is_truth(item) {
                by_kind
                    .entry(kind.as_str())
                    .or_default()
                    .push((None, SlotItem::new(item, "target")));
            }
        }
        let mut conflicts = Vec::new();
        for (kind, members) in &by_kind {
            let items: Vec<&SlotItem> = members.iter().map(|(_, item)| item).collect();
            let closed = context.close_track(&items, self.note.base_type(), None);
            let index_of = |item: &SlotItem| {
                members
                    .iter()
                    .find(|(_, other)| std::ptr::eq(other, item))
                    .and_then(|(index, _)| *index)
            };
            for (at, a) in closed.iter().enumerate() {
                for b in &closed[at + 1..] {
                    if a.item.value == b.item.value || a.item.is_dated() != b.item.is_dated() {
                        continue;
                    }
                    let overlap =
                        !a.item.is_dated() || a.from.hi.max(b.from.hi) < a.to.lo.min(b.to.lo);
                    if overlap {
                        let own: Vec<usize> = [index_of(a.item), index_of(b.item)]
                            .into_iter()
                            .flatten()
                            .collect();
                        conflicts.push((
                            kind.to_string(),
                            own.iter().min().copied(),
                            own.iter().max().copied(),
                            own.len(),
                        ));
                    }
                }
            }
        }
        conflicts.sort();
        conflicts.dedup();
        for (kind, first, second, own) in conflicts {
            let (at, message) = match (own, first, second) {
                (2, Some(first), Some(second)) => (
                    format!("relations[{second}]"),
                    format!("`{kind}` is functional, and `relations[{first}]` also holds then"),
                ),
                (1, _, Some(index)) => (
                    format!("relations[{index}]"),
                    format!("`{kind}` is functional, and another note states a tie that also holds then"),
                ),
                _ => (
                    "relations".to_string(),
                    format!("`{kind}` is functional, and other notes state ties that hold at once"),
                ),
            };
            self.push("relation.functionalConflict", &at, message);
        }
    }

    /// Placements on another timeline than the span of a note without
    /// `world` (spec 5.2).
    fn timeline_disagrees(&mut self, note_timeline: Option<&String>, validities: &[Validity<'_>]) {
        for validity in validities.iter().filter(|validity| validity.placement) {
            if let Some(timeline) = self.model.frame_timeline(validity.item) {
                if Some(&timeline) != note_timeline {
                    let message = format!(
                        "this placement is on `{timeline}`, the note's span on another timeline"
                    );
                    self.push("time.timelineDisagrees", &validity.at, message);
                }
            }
        }
    }
}
