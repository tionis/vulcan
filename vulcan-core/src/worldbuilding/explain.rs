//! Explain (algorithms A.9, C43–C47): an answer for an assembled entity
//! with the items, rules and sources behind it.

use super::correlate::TimeWorld;
use super::overlay::{Assembly, Audience, Note, OverlayRules, SlotItem, View};
use super::position::{
    canon_rank, combine_status, Closed, PlaceAnswer, Placement, PositionContext, Source,
};
use super::space::SpaceContext;
use super::time::{
    reference_name, Bounds, Comparison, Entity, Existence, Recur, Resolution, Span, TimeContext,
    TimeValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// What to explain: `position`, `value` (with `field`), `exists` or
/// `shape` (with `frame`, C75).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Query {
    pub op: String,
    pub at: TimeValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The frame a `shape` query asks about, a note name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
}

/// What a `shape` explanation reads besides the position context: the
/// frame and map notes as written, and the frame asked about (C75).
struct ShapeAsk<'s> {
    space: SpaceContext<'s>,
    target: &'s str,
}

fn status(answer: &Comparison) -> &'static str {
    match answer {
        Comparison::Yes => "yes",
        Comparison::No => "no",
        Comparison::Possibly => "possibly",
        Comparison::Unknown(_) => "unknown",
        Comparison::Unsupported(_) => "unsupported",
    }
}

fn source_json(source: &Source) -> Value {
    serde_json::to_value(source).unwrap_or(Value::Null)
}

/// A `SourceRef` (C43): `{note, key?, canon, layer, stance, by?, cites?}`.
fn ref_of(item: &Map<String, Value>, fallback: &Source) -> Value {
    let source: Source = item
        .get("source")
        .and_then(|source| serde_json::from_value(source.clone()).ok())
        .unwrap_or_else(|| fallback.clone());
    let mut out = Map::new();
    out.insert("note".to_string(), json!(source.note));
    if let Some(key) = item.get("key").filter(|key| !key.is_null()) {
        out.insert("key".to_string(), key.clone());
    }
    if let Some(canon) = source.canon {
        out.insert("canon".to_string(), json!(canon));
    }
    out.insert("layer".to_string(), json!(source.layer));
    out.insert(
        "stance".to_string(),
        item.get("stance")
            .cloned()
            .unwrap_or_else(|| json!("truth")),
    );
    if let Some(by) = item.get("by").and_then(Value::as_str) {
        out.insert("by".to_string(), json!(reference_name(by)));
    }
    if let Some(cites) = item.get("cites").filter(|cites| !cites.is_null()) {
        let cites: Vec<Value> = match cites {
            Value::Array(items) => items.clone(),
            other => vec![other.clone()],
        }
        .into_iter()
        .map(|cite| match cite.as_str() {
            Some(text) => json!(reference_name(text)),
            None => cite,
        })
        .collect();
        out.insert("cites".to_string(), Value::Array(cites));
    }
    Value::Object(out)
}

fn unique(refs: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in refs {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn objects(value: Option<&Value>) -> Vec<Map<String, Value>> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_object().cloned())
        .collect()
}

fn is_retracted(item: &Map<String, Value>) -> bool {
    item.get("retracted") == Some(&Value::Bool(true))
}

fn stance(item: &Map<String, Value>) -> &str {
    item.get("stance")
        .and_then(Value::as_str)
        .unwrap_or("truth")
}

fn key_of(item: &Map<String, Value>) -> Value {
    item.get("key").cloned().unwrap_or(Value::Null)
}

/// A removed subject item: `(key, outcome, by)`.
struct Removed {
    key: Value,
    outcome: &'static str,
    by: Source,
}

/// Items of the subject the overlay removed: retracted on the subject, or
/// retracted or replaced by an applied SL note.
fn removed_items(subject: &Note, applied: &[&Note], list: &str) -> Vec<Removed> {
    let subject_source = subject.source("subject");
    let mut out = Vec::new();
    for item in objects(subject.get(list)) {
        if is_retracted(&item) {
            out.push(Removed {
                key: key_of(&item),
                outcome: "retracted",
                by: subject_source.clone(),
            });
            continue;
        }
        let Some(key) = item.get("key").filter(|key| !key.is_null()) else {
            continue;
        };
        for sl in applied {
            for other in objects(sl.get(list)) {
                if is_retracted(&other) {
                    continue;
                }
                for (field, outcome) in [("retracts", "retracted"), ("replaces", "replaced")] {
                    if other.get(field) == Some(key) {
                        out.push(Removed {
                            key: key.clone(),
                            outcome,
                            by: sl.source("sl"),
                        });
                    }
                }
            }
        }
    }
    out
}

fn removed_line(removed: &Removed, subject: &Source) -> Value {
    let mut source = source_json(subject);
    source["stance"] = json!("truth");
    json!({
        "key": removed.key,
        "source": source,
        "outcome": removed.outcome,
        "by": source_json(&removed.by),
    })
}

/// A trace slot: its lines, candidates' sources and warnings.
struct Traced {
    lines: Vec<Value>,
    sources: Vec<Value>,
    warnings: Vec<Value>,
}

impl PositionContext<'_> {
    /// `explain(query, subject, sls, view)` (A.9).
    #[must_use]
    pub fn explain(
        &self,
        query: &Query,
        subject: &Note,
        sls: &[&Note],
        view: &View,
        rules: OverlayRules<'_>,
    ) -> Value {
        self.explain_in(query, subject, sls, view, rules, &BTreeMap::new())
    }

    /// `explain` with the frame and map notes as written, by name, which a
    /// `shape` query converts through (C75).
    #[must_use]
    #[allow(clippy::too_many_lines)] // Kept in the reference's order.
    pub fn explain_in(
        &self,
        query: &Query,
        subject: &Note,
        sls: &[&Note],
        view: &View,
        rules: OverlayRules<'_>,
        frames: &BTreeMap<String, Value>,
    ) -> Value {
        let assembly = self.time.assemble(subject, sls, view, rules);
        let Assembly::Visible {
            entity: assembled,
            suggestions,
            warnings: assembly_warnings,
            ..
        } = assembly
        else {
            return json!({
                "answer": {"status": "unknown", "why": "missing"},
                "sources": [], "claims": [], "suggestions": [], "warnings": [],
                "trace": {"visible": false},
            });
        };
        let name = assembled
            .get("$note")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut entities: BTreeMap<String, Entity> = self.time.entities.clone();
        let entity: Entity = serde_json::from_value(assembled.to_value()).unwrap_or_default();
        entities.insert(name.clone(), entity.clone());
        let time = TimeContext {
            entities: &entities,
            ..self.time
        };
        // Conversions read the assembled entities and only the
        // correlations the view may see (C50).
        let world = TimeWorld {
            entities: &entities,
            audience: Some(view.audience),
            ..self.world
        };
        let context = PositionContext {
            time,
            world,
            ..*self
        };
        let floor = view.canon_floor.as_deref().unwrap_or(match view.audience {
            Audience::Players => "idea",
            _ => "personal",
        });
        let applied: Vec<&Note> = if view.audience == Audience::Players {
            Vec::new()
        } else {
            sls.iter()
                .copied()
                .filter(|note| {
                    view.audience.sees(note.audience())
                        && note.canon() != "idea"
                        && !note.is_prep()
                        && matches!(
                            (canon_rank(note.canon()), canon_rank(floor)),
                            (Some(rank), Some(floor)) if rank >= floor
                        )
                })
                .collect()
        };
        let t = &query.at;
        let q_known = matches!(time.resolve(t), Resolution::Bounds(_));
        let subject_source = subject.source("subject");
        let span: Span = assembled
            .get("span")
            .and_then(|span| serde_json::from_value(span.clone()).ok())
            .unwrap_or_default();
        // Existence reads an event's missing end as its start (C79); the
        // trace shows the span as written.
        let type_name = assembled
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let existence_span = span.for_existence(type_name);
        let existence = time.exists(&existence_span, t, query.branch.as_deref());
        let not_existing = matches!(&existence, Existence::One(Comparison::No));
        let mut warnings = assembly_warnings;
        let walk = Explainer {
            context: &context,
            name: &name,
            entity: &entity,
            assembled: &assembled,
            subject_source: &subject_source,
            t,
        };

        match query.op.as_str() {
            "exists" => {
                // The answer is read on the span's timeline (C51).
                let answer = match time.resolve(t) {
                    Resolution::Bounds(q) => {
                        let span_timeline = context.span_timeline(&name, &entity);
                        let (_, readings) = context.on_timeline(span_timeline.as_deref(), &q);
                        let own = time.code;
                        let answers: Vec<Existence> = readings
                            .into_iter()
                            .map(|(_, reading)| match reading {
                                // `t` lends its order terms on its own
                                // timeline only (C66).
                                Ok((time, q)) => time.exists_given(
                                    &existence_span,
                                    &q,
                                    query.branch.as_deref(),
                                    (time.code == own).then_some(t),
                                ),
                                Err(why) => Existence::One(Comparison::Unknown(why)),
                            })
                            .collect();
                        combine_existence(answers)
                    }
                    _ => existence,
                };
                walk.exists(&answer, &span, &suggestions, &warnings)
            }
            "value" => {
                let field = query.field.as_deref().unwrap_or("status");
                let answer = time.value_at(&assembled, field, t, query.branch.as_deref());
                let mut items: Vec<Map<String, Value>> = objects(assembled.get("states"))
                    .into_iter()
                    .filter(|item| {
                        item.contains_key(field) && !is_retracted(item) && stance(item) == "truth"
                    })
                    .collect();
                if let Some(value) = assembled.get(field) {
                    let mut item = Map::new();
                    item.insert(field.to_string(), value.clone());
                    item.insert("source".to_string(), source_json(&subject_source));
                    items.push(item);
                }
                let subject_states = objects(subject.get("states"));
                let extra: Vec<Value> = removed_items(subject, &applied, "states")
                    .iter()
                    .filter(|removed| {
                        subject_states
                            .iter()
                            .any(|item| key_of(item) == removed.key && item.contains_key(field))
                    })
                    .map(|removed| removed_line(removed, &subject_source))
                    .collect();
                let traced = if !q_known {
                    walk.plain_lines(&items, extra, "query_unknown")
                } else if not_existing {
                    walk.plain_lines(&items, extra, "not_existing")
                } else {
                    let slot: Vec<SlotItem> = items
                        .iter()
                        .map(|item| SlotItem::new(item, field))
                        .collect();
                    let refs: Vec<&SlotItem> = slot.iter().collect();
                    // The line's end closes its items (spec 5.6, A.7 step 5).
                    let line_to = time.span_on_line(&span, query.branch.as_deref(), false).1;
                    let closed = time.close_track(&refs, "location", line_to);
                    walk.trace_slot(&closed, extra, false, None)
                };
                let claims: Vec<Value> = walk
                    .claims(&objects(assembled.get("states")), |item| item.get(field).cloned())
                    .into_iter()
                    .map(|(value, holds, source)| json!({"value": value, "holds": holds, "source": source}))
                    .collect();
                let suggestions: Vec<Value> = suggestions
                    .into_iter()
                    .filter(|suggestion| {
                        suggestion["path"] == field
                            || (suggestion["path"] == "states"
                                && suggestion["value"].get(field).is_some())
                    })
                    .collect();
                warnings.extend(traced.warnings.into_iter().map(|mut warning| {
                    warning["slot"] = json!(field);
                    warning
                }));
                json!({
                    "answer": answer,
                    "sources": unique(traced.sources),
                    "claims": claims,
                    "suggestions": suggestions,
                    "warnings": warnings,
                    "trace": {"items": traced.lines},
                })
            }
            "shape" => {
                let none = BTreeMap::new();
                let units = BTreeMap::new();
                let ask = ShapeAsk {
                    space: SpaceContext {
                        place: context,
                        frames,
                        entities: &none,
                        units: &units,
                    },
                    target: query.frame.as_deref().unwrap_or_default(),
                };
                walk.position(
                    query,
                    q_known,
                    subject,
                    &applied,
                    &suggestions,
                    warnings,
                    Some(&ask),
                )
            }
            _ => walk.position(
                query,
                q_known,
                subject,
                &applied,
                &suggestions,
                warnings,
                None,
            ),
        }
    }
}

struct Explainer<'e, 'a> {
    context: &'e PositionContext<'a>,
    name: &'e str,
    entity: &'e Entity,
    assembled: &'e Note,
    subject_source: &'e Source,
    t: &'e TimeValue,
}

impl Explainer<'_, '_> {
    fn time(&self) -> &TimeContext<'_> {
        &self.context.time
    }

    /// The query's bounds on its own timeline, when it resolves.
    fn q(&self) -> Option<Bounds> {
        match self.time().resolve(self.t) {
            Resolution::Bounds(q) => Some(q),
            _ => None,
        }
    }

    fn timeline_of(&self, item: &Map<String, Value>, placement: bool) -> Value {
        let frame = if placement {
            item.get("frame").and_then(Value::as_str)
        } else {
            None
        };
        serde_json::to_value(self.context.item_timeline(
            item.get("timeline").and_then(Value::as_str),
            frame,
            self.name,
            self.entity,
        ))
        .unwrap_or(Value::Null)
    }

    fn plain_lines(
        &self,
        items: &[Map<String, Value>],
        extra: Vec<Value>,
        outcome: &str,
    ) -> Traced {
        let mut lines: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({"key": key_of(item), "source": ref_of(item, self.subject_source), "outcome": outcome})
            })
            .collect();
        lines.extend(extra);
        Traced {
            lines,
            sources: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// One trace line per item of a slot, from the closed entries and the
    /// selection log.
    fn trace_slot(
        &self,
        closed: &[Closed<'_, SlotItem>],
        extra: Vec<Value>,
        placement: bool,
        ask: Option<&ShapeAsk<'_>>,
    ) -> Traced {
        let Resolution::Bounds(q) = self.time().resolve(self.t) else {
            return self.plain_lines(&[], extra, "query_unknown");
        };
        self.trace_slot_on(closed, extra, placement, self.time(), &q, ask)
    }

    /// `trace_slot` on a timeline's context with the query bounds there.
    fn trace_slot_on(
        &self,
        closed: &[Closed<'_, SlotItem>],
        extra: Vec<Value>,
        placement: bool,
        time: &TimeContext<'_>,
        q: &Bounds,
        ask: Option<&ShapeAsk<'_>>,
    ) -> Traced {
        let selection = time.select_trace(closed, q);
        // For `shape`, a kept item outside the frame asked about is no
        // candidate (C75).
        let in_frame = |item: &Map<String, Value>| {
            ask.is_none_or(|ask| {
                item.get("frame")
                    .and_then(Value::as_str)
                    .is_some_and(|frame| ask.space.in_or_embedded(frame, ask.target))
            })
        };
        let candidates: Vec<_> = selection
            .candidates()
            .into_iter()
            .filter(|(entry, _)| in_frame(&entry.item.item))
            .collect();
        let single = candidates.len() == 1 && candidates[0].1 == Comparison::Yes;
        let mut lines: Vec<Value> = selection
            .entries
            .iter()
            .zip(&selection.why)
            .map(|((entry, answer), why)| {
                let item = &entry.item.item;
                let mut line = json!({
                    "key": key_of(item),
                    "source": ref_of(item, self.subject_source),
                    "timeline": self.timeline_of(item, placement),
                    "holds": status(answer),
                    "closed": entry.how,
                    "outcome": why.unwrap_or(if !in_frame(item) {
                        "other_frame"
                    } else if single {
                        "chosen"
                    } else {
                        "reading"
                    }),
                });
                if item.get("implied_from") == Some(&Value::Bool(true)) {
                    line["implied_from"] = Value::Bool(true);
                }
                line
            })
            .collect();
        lines.extend(extra);
        let yes: Vec<Value> = candidates
            .iter()
            .filter(|(_, answer)| *answer == Comparison::Yes)
            .map(|(entry, _)| key_of(&entry.item.item))
            .collect();
        let warnings = if yes.len() > 1 {
            vec![json!({"code": "slot.conflict", "keys": yes})]
        } else {
            Vec::new()
        };
        Traced {
            lines,
            sources: candidates
                .iter()
                .map(|(entry, _)| ref_of(&entry.item.item, self.subject_source))
                .collect(),
            warnings,
        }
    }

    /// Claims and variants whose own validity holds (C45).
    fn claims(
        &self,
        items: &[Map<String, Value>],
        mut value_of: impl FnMut(&Map<String, Value>) -> Option<Value>,
    ) -> Vec<(Value, &'static str, Value)> {
        let mut out = Vec::new();
        for item in items {
            if is_retracted(item) || stance(item) == "truth" {
                continue;
            }
            let validity: Span =
                serde_json::from_value(Value::Object(item.clone())).unwrap_or_default();
            let recur: Option<Recur> = item
                .get("recur")
                .and_then(|recur| serde_json::from_value(recur.clone()).ok());
            let holds = match &recur {
                Some(recur) => self.time().holds_recurring(
                    validity.from.as_ref(),
                    validity.to.as_ref(),
                    self.t,
                    recur,
                ),
                None => self
                    .time()
                    .holds(validity.from.as_ref(), validity.to.as_ref(), self.t),
            };
            if holds == Comparison::No {
                continue;
            }
            let Some(value) = value_of(item) else {
                continue;
            };
            out.push((value, status(&holds), ref_of(item, self.subject_source)));
        }
        out
    }

    fn exists(
        &self,
        existence: &Existence,
        span: &Span,
        suggestions: &[Value],
        warnings: &[Value],
    ) -> Value {
        let span_value = self
            .assembled
            .get("span")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let sources = self.assembled.get("span_sources");
        let edge_source = |edge: &str| -> Option<Value> {
            span_value.get(edge)?;
            Some(
                sources
                    .and_then(|sources| sources.get(edge))
                    .cloned()
                    .unwrap_or_else(|| source_json(self.subject_source)),
            )
        };
        let edge_line = |edge: &str| match edge_source(edge) {
            Some(source) => json!({"value": span_value[edge], "source": source}),
            None => Value::Null,
        };
        let refs: Vec<Value> = ["from", "to"]
            .iter()
            .filter_map(|edge| edge_source(edge))
            .map(|mut source| {
                if let Some(source) = source.as_object_mut() {
                    source.insert("stance".to_string(), json!("truth"));
                }
                source
            })
            .collect();
        let claims: Vec<Value> = objects(span_value.get("claims"))
            .iter()
            .filter(|claim| !is_retracted(claim))
            .map(|claim| {
                let value: Map<String, Value> = ["from", "to"]
                    .iter()
                    .filter_map(|edge| {
                        claim
                            .get(*edge)
                            .map(|value| ((*edge).to_string(), value.clone()))
                    })
                    .collect();
                json!({"value": value, "source": ref_of(claim, self.subject_source)})
            })
            .collect();
        let suggestions: Vec<Value> = suggestions
            .iter()
            .filter(|suggestion| suggestion["path"] == "span")
            .cloned()
            .collect();
        let from_timeline = span_value
            .get("from")
            .and_then(|from| from.get("timeline"))
            .and_then(Value::as_str);
        let mut trace = json!({
            "timeline": self.context.item_timeline(from_timeline, None, self.name, self.entity),
            "from": edge_line("from"),
            "to": edge_line("to"),
        });
        if !span.by_branch.is_empty() {
            trace["by_branch"] = json!(span
                .by_branch
                .iter()
                .map(|item| item.branch.clone())
                .collect::<Vec<_>>());
        }
        json!({
            "answer": existence,
            "sources": unique(refs),
            "claims": claims,
            "suggestions": suggestions,
            "warnings": warnings,
            "trace": trace,
        })
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)] // Kept in the reference's order; `ask` switches to geometry.
    fn position(
        &self,
        query: &Query,
        q_known: bool,
        subject: &Note,
        applied: &[&Note],
        suggestions: &[Value],
        mut warnings: Vec<Value>,
        ask: Option<&ShapeAsk<'_>>,
    ) -> Value {
        let code = query.branch.as_deref();
        // `shape` reads the geometry list as `position` reads placements
        // (C75).
        let list = if ask.is_some() {
            "geometry"
        } else {
            "placements"
        };
        let answer = self.context.position(self.name, self.t, code);
        let shape_answer: Vec<(String, super::space::Answer)> =
            ask.map_or_default(|ask| ask.space.shape_at(self.name, self.t, ask.target, code));
        let answer_tracks: Vec<String> = if ask.is_some() {
            shape_answer
                .iter()
                .map(|(track, _)| track.clone())
                .collect()
        } else {
            answer.0.iter().map(|(track, _)| track.clone()).collect()
        };
        let not_existing = |track: &str| {
            if ask.is_some() {
                shape_answer
                    .iter()
                    .any(|(_, answer)| *answer == super::space::Answer::NotExisting)
            } else {
                answer.get(track).cloned().unwrap_or(PlaceAnswer::Unplaced)
                    == PlaceAnswer::NotExisting
            }
        };
        let items: Vec<Map<String, Value>> = objects(self.assembled.get(list))
            .into_iter()
            .filter(|item| !is_retracted(item))
            .collect();
        let track_of = |item: &Map<String, Value>| {
            item.get("track")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string()
        };
        let mut tracks: Vec<String> = Vec::new();
        for track in items
            .iter()
            .map(track_of)
            .chain(answer_tracks.iter().cloned())
        {
            if !tracks.contains(&track) {
                tracks.push(track);
            }
        }
        let ancestry = self.time().ancestry(code);
        // The line's end closes its items (spec 5.6, A.7 step 5).
        let line_to = self.time().span_on_line(&self.entity.span, code, false).1;
        let subject_items = objects(subject.get(list));
        let removed = removed_items(subject, applied, list);
        let mut trace_tracks = Map::new();
        let mut sources = Vec::new();
        let mut claims = Vec::new();
        let mut conversions = Map::new();
        let query_bounds = self.q();
        for track in tracks {
            let mine: Vec<Map<String, Value>> = items
                .iter()
                .filter(|item| track_of(item) == track)
                .cloned()
                .collect();
            let truth: Vec<&Map<String, Value>> =
                mine.iter().filter(|item| stance(item) == "truth").collect();
            let on_line: Vec<Map<String, Value>> = truth
                .iter()
                .filter(|item| {
                    item.get("branch")
                        .and_then(Value::as_str)
                        .is_none_or(|branch| ancestry.contains(&branch))
                })
                .map(|item| (*item).clone())
                .collect();
            let mut extra: Vec<Value> = truth
                .iter()
                .filter(|item| !on_line.contains(item))
                .map(|item| json!({"key": key_of(item), "source": ref_of(item, self.subject_source), "outcome": "other_branch"}))
                .collect();
            extra.extend(mine.iter().filter(|item| stance(item) != "truth").map(|item| {
                json!({"key": key_of(item), "source": ref_of(item, self.subject_source), "outcome": stance(item)})
            }));
            extra.extend(
                removed
                    .iter()
                    .filter(|removed| {
                        subject_items
                            .iter()
                            .find(|item| key_of(item) == removed.key)
                            .map_or_else(|| "main".to_string(), track_of)
                            == track
                    })
                    .map(|removed| removed_line(removed, self.subject_source)),
            );
            let mut timelines: Vec<Option<String>> = Vec::new();
            for item in &on_line {
                let placement: Placement =
                    serde_json::from_value(Value::Object(item.clone())).unwrap_or_default();
                let timeline = self
                    .context
                    .placement_timeline(&placement, self.name, self.entity);
                if !timelines.contains(&timeline) {
                    timelines.push(timeline);
                }
            }
            let traced = if !q_known {
                self.plain_lines(&on_line, extra, "query_unknown")
            } else if not_existing(&track) {
                self.plain_lines(&on_line, extra, "not_existing")
            } else if timelines.len() > 1 {
                let mut lines: Vec<Value> = on_line
                    .iter()
                    .map(|item| {
                        json!({
                            "key": key_of(item),
                            "source": ref_of(item, self.subject_source),
                            "timeline": self.timeline_of(item, true),
                            "outcome": "mixed_timelines",
                        })
                    })
                    .collect();
                lines.extend(extra);
                Traced {
                    lines,
                    sources: Vec::new(),
                    warnings: Vec::new(),
                }
            } else if let Some((Some(converted), readings)) = query_bounds.map(|q| {
                self.context
                    .on_timeline(timelines.first().and_then(Option::as_deref), &q)
            }) {
                // Read on the track's own timeline: one trace per reading of
                // the converted t (C51).
                conversions.insert(
                    track.clone(),
                    serde_json::to_value(converted).unwrap_or(Value::Null),
                );
                let readings: Vec<(Option<String>, TimeContext<'_>, Bounds)> = readings
                    .into_iter()
                    .filter_map(|(piece, reading)| reading.ok().map(|(time, q)| (piece, time, q)))
                    .collect();
                if readings.is_empty() {
                    let mut lines: Vec<Value> = on_line
                        .iter()
                        .map(|item| {
                            json!({
                                "key": key_of(item),
                                "source": ref_of(item, self.subject_source),
                                "timeline": self.timeline_of(item, true),
                                "outcome": "not_converted",
                            })
                        })
                        .collect();
                    lines.extend(extra);
                    Traced {
                        lines,
                        sources: Vec::new(),
                        warnings: Vec::new(),
                    }
                } else {
                    let slot: Vec<SlotItem> =
                        on_line.iter().map(|item| SlotItem::new(item, "")).collect();
                    let refs: Vec<&SlotItem> = slot.iter().collect();
                    let several = readings.len() > 1;
                    let mut joined = Traced {
                        lines: Vec::new(),
                        sources: Vec::new(),
                        warnings: Vec::new(),
                    };
                    for (piece, time, q) in readings {
                        let closed = time.close_track(&refs, &self.entity.type_name, line_to);
                        let part = self.trace_slot_on(&closed, Vec::new(), true, &time, &q, ask);
                        joined.lines.extend(part.lines.into_iter().map(|mut line| {
                            if several {
                                line["reading"] = json!(piece);
                            }
                            line
                        }));
                        joined.sources.extend(part.sources);
                        joined.warnings.extend(part.warnings);
                    }
                    joined.lines.extend(extra);
                    joined
                }
            } else {
                let slot: Vec<SlotItem> =
                    on_line.iter().map(|item| SlotItem::new(item, "")).collect();
                let refs: Vec<&SlotItem> = slot.iter().collect();
                let closed = self
                    .time()
                    .close_track(&refs, &self.entity.type_name, line_to);
                self.trace_slot(&closed, extra, true, ask)
            };
            trace_tracks.insert(track.clone(), Value::Array(traced.lines));
            sources.extend(traced.sources);
            warnings.extend(traced.warnings.into_iter().map(|mut warning| {
                warning["slot"] = json!(format!("{list}:{track}"));
                warning
            }));
            let found = self.claims(&mine, |item| {
                // A claimed outline in or embedded in the frame asked
                // about, in its own frame (C75).
                if let Some(ask) = ask {
                    let frame = item.get("frame").and_then(Value::as_str)?;
                    if !ask.space.in_or_embedded(frame, ask.target) {
                        return None;
                    }
                    let mut value = Map::new();
                    value.insert("frame".to_string(), json!(reference_name(frame)));
                    for key in ["shape", "points", "label"] {
                        if let Some(found) = item.get(key) {
                            value.insert(key.to_string(), found.clone());
                        }
                    }
                    return Some(Value::Object(value));
                }
                let mut placement: Placement =
                    serde_json::from_value(Value::Object(item.clone())).unwrap_or_default();
                placement.stance = None;
                Some(
                    match self.context.place_of(self.name, &placement, self.t, code) {
                        PlaceAnswer::Value { value, .. } => {
                            serde_json::to_value(value).unwrap_or(Value::Null)
                        }
                        other => serde_json::to_value(super::space::Answer::from(&other))
                            .unwrap_or(Value::Null),
                    },
                )
            });
            claims.extend(
                found
                    .into_iter()
                    .map(|(value, holds, source)| json!({"track": track, "value": value, "holds": holds, "source": source})),
            );
        }
        let mut trace = json!({"tracks": trace_tracks});
        if !conversions.is_empty() {
            trace["conversions"] = Value::Object(conversions);
        }
        let suggestions: Vec<Value> = suggestions
            .iter()
            .filter(|suggestion| suggestion["path"] == list)
            .cloned()
            .collect();
        let answer = if ask.is_some() {
            Value::Object(
                shape_answer
                    .into_iter()
                    .map(|(track, answer)| {
                        (track, serde_json::to_value(answer).unwrap_or(Value::Null))
                    })
                    .collect(),
            )
        } else {
            serde_json::to_value(answer).unwrap_or(Value::Null)
        };
        json!({
            "answer": answer,
            "sources": unique(sources),
            "claims": claims,
            "suggestions": suggestions,
            "warnings": warnings,
            "trace": trace,
        })
    }
}

/// Readings of an existence answer (C51), by their status.
fn combine_existence(answers: Vec<Existence>) -> Existence {
    if answers.len() == 1 {
        return answers.into_iter().next().expect("one answer");
    }
    let ones: Option<Vec<Comparison>> = answers
        .iter()
        .map(|answer| match answer {
            Existence::One(answer) => Some(answer.clone()),
            Existence::ByBranch(_) => None,
        })
        .collect();
    match ones {
        Some(ones) => Existence::One(combine_status(ones)),
        // Equal statuses collapse to the first answer, as the reference
        // compares only `status`.
        None if answers
            .iter()
            .all(|answer| matches!(answer, Existence::ByBranch(_))) =>
        {
            answers.into_iter().next().expect("answers")
        }
        None => Existence::One(Comparison::Possibly),
    }
}
