use crate::permissions::{PermissionError, PermissionFilter, PermissionGuard};
use crate::VaultPaths;
use rusqlite::{params, params_from_iter, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs;

#[derive(Debug)]
pub enum GraphQueryError {
    AmbiguousIdentifier {
        identifier: String,
        matches: Vec<String>,
    },
    CacheMissing,
    Io(std::io::Error),
    NoteNotFound {
        identifier: String,
    },
    Permission(PermissionError),
    Sqlite(rusqlite::Error),
}

impl Display for GraphQueryError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AmbiguousIdentifier {
                identifier,
                matches,
            } => write!(
                formatter,
                "note identifier '{identifier}' is ambiguous: {}",
                matches.join(", ")
            ),
            Self::CacheMissing => {
                formatter.write_str("cache is missing; run `vulcan scan` before querying the graph")
            }
            Self::Io(error) => write!(formatter, "{error}"),
            Self::NoteNotFound { identifier } => {
                write!(formatter, "note not found: {identifier}")
            }
            Self::Permission(error) => write!(formatter, "{error}"),
            Self::Sqlite(error) => write!(formatter, "{error}"),
        }
    }
}

impl Error for GraphQueryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Permission(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::AmbiguousIdentifier { .. } | Self::CacheMissing | Self::NoteNotFound { .. } => {
                None
            }
        }
    }
}

impl From<std::io::Error> for GraphQueryError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for GraphQueryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<PermissionError> for GraphQueryError {
    fn from(error: PermissionError) -> Self {
        Self::Permission(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteMatchKind {
    Path,
    Filename,
    Alias,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionStatus {
    External,
    Resolved,
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineContext {
    pub line: usize,
    pub column: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLinksReport {
    pub note_path: String,
    pub matched_by: NoteMatchKind,
    pub links: Vec<OutgoingLinkRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLinkRecord {
    pub raw_text: String,
    pub link_kind: String,
    pub display_text: Option<String>,
    pub target_path_candidate: Option<String>,
    pub target_heading: Option<String>,
    pub target_block: Option<String>,
    pub resolved_target_path: Option<String>,
    pub resolution_status: ResolutionStatus,
    pub context: Option<LineContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinksReport {
    pub note_path: String,
    pub matched_by: NoteMatchKind,
    pub backlinks: Vec<BacklinkRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinkRecord {
    pub source_path: String,
    pub raw_text: String,
    pub link_kind: String,
    pub display_text: Option<String>,
    pub context: Option<LineContext>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexedNote {
    id: String,
    path: String,
    filename: String,
    aliases: Vec<String>,
}

struct IndexedNoteSet {
    notes: Vec<IndexedNote>,
    by_path: HashMap<String, usize>,
    by_filename: HashMap<String, Vec<usize>>,
    by_alias: HashMap<String, Vec<usize>>,
}

impl IndexedNoteSet {
    fn build(notes: Vec<IndexedNote>) -> Self {
        let mut by_path = HashMap::with_capacity(notes.len());
        let mut by_filename: HashMap<String, Vec<usize>> = HashMap::with_capacity(notes.len());
        let mut by_alias: HashMap<String, Vec<usize>> = HashMap::new();

        for (index, note) in notes.iter().enumerate() {
            // Index by lowercase full path and by path without .md extension.
            by_path.insert(note.path.to_ascii_lowercase(), index);
            let stripped = strip_markdown_extension(&note.path).to_ascii_lowercase();
            if stripped != note.path.to_ascii_lowercase() {
                by_path.entry(stripped).or_insert(index);
            }

            // Index by lowercase filename and by filename with .md appended;
            // a canvas only by its file name with `.canvas`, so it never
            // shadows a note of the same name.
            let lower_filename = note.filename.to_ascii_lowercase();
            if is_canvas_path(&note.path) {
                by_filename
                    .entry(format!("{lower_filename}.canvas"))
                    .or_default()
                    .push(index);
            } else {
                by_filename
                    .entry(lower_filename.clone())
                    .or_default()
                    .push(index);
                by_filename
                    .entry(format!("{lower_filename}.md"))
                    .or_default()
                    .push(index);
            }

            // Index each alias in lowercase.
            for alias in &note.aliases {
                by_alias
                    .entry(alias.to_ascii_lowercase())
                    .or_default()
                    .push(index);
            }
        }

        Self {
            notes,
            by_path,
            by_filename,
            by_alias,
        }
    }

    fn resolve(&self, identifier: &str) -> Result<ResolvedNote, GraphQueryError> {
        let lower = identifier.to_ascii_lowercase();

        // Priority 1: exact path match (O(1)).
        if let Some(&index) = self.by_path.get(&lower) {
            let note = &self.notes[index];
            return Ok(ResolvedNote {
                id: note.id.clone(),
                path: note.path.clone(),
                matched_by: NoteMatchKind::Path,
            });
        }

        // Priority 2: filename match — may be ambiguous.
        if let Some(indices) = self.by_filename.get(&lower) {
            // Deduplicate: a note may be in this list twice (once for "foo", once for "foo.md").
            let unique: Vec<usize> = {
                let mut seen = std::collections::HashSet::new();
                indices
                    .iter()
                    .copied()
                    .filter(|i| seen.insert(*i))
                    .collect()
            };
            match unique.as_slice() {
                [single] => {
                    let note = &self.notes[*single];
                    return Ok(ResolvedNote {
                        id: note.id.clone(),
                        path: note.path.clone(),
                        matched_by: NoteMatchKind::Filename,
                    });
                }
                [] => {}
                _ => {
                    let mut paths = unique
                        .iter()
                        .map(|&i| self.notes[i].path.clone())
                        .collect::<Vec<_>>();
                    paths.sort();
                    return Err(GraphQueryError::AmbiguousIdentifier {
                        identifier: identifier.to_string(),
                        matches: paths,
                    });
                }
            }
        }

        // Priority 3: alias match — may be ambiguous.
        if let Some(indices) = self.by_alias.get(&lower) {
            match indices.as_slice() {
                [single] => {
                    let note = &self.notes[*single];
                    return Ok(ResolvedNote {
                        id: note.id.clone(),
                        path: note.path.clone(),
                        matched_by: NoteMatchKind::Alias,
                    });
                }
                [] => {}
                _ => {
                    let mut paths = indices
                        .iter()
                        .map(|&i| self.notes[i].path.clone())
                        .collect::<Vec<_>>();
                    paths.sort();
                    return Err(GraphQueryError::AmbiguousIdentifier {
                        identifier: identifier.to_string(),
                        matches: paths,
                    });
                }
            }
        }

        Err(GraphQueryError::NoteNotFound {
            identifier: identifier.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedNote {
    id: String,
    path: String,
    matched_by: NoteMatchKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteReference {
    pub id: String,
    pub path: String,
    pub matched_by: NoteMatchKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteIdentity {
    pub path: String,
    pub filename: String,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphPathReport {
    pub from_path: String,
    pub to_path: String,
    pub path: Vec<String>,
    pub hops: Vec<GraphPathHop>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphPathHop {
    pub source: String,
    pub target: String,
    pub confidence: LinkConfidence,
    pub confidence_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphNodeScore {
    pub document_path: String,
    pub inbound: usize,
    pub outbound: usize,
    pub total: usize,
    pub confidence: GraphConfidenceBreakdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphHubsReport {
    pub notes: Vec<GraphNodeScore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphMocCandidate {
    pub document_path: String,
    pub inbound: usize,
    pub outbound: usize,
    pub score: usize,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphMocReport {
    pub notes: Vec<GraphMocCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphDeadEndsReport {
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphComponent {
    pub size: usize,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphComponentsReport {
    pub components: Vec<GraphComponent>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphCommunity {
    pub id: usize,
    pub label: String,
    pub size: usize,
    pub cohesion: f64,
    pub top_nodes: Vec<String>,
    pub boundary_notes: Vec<String>,
    pub inter_community_edges: Vec<NamedCount>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphOrphanCommunityHint {
    pub document_path: String,
    pub closest_community: Option<usize>,
    pub tag_overlap: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphBridgeNote {
    pub document_path: String,
    pub community_id: usize,
    pub cross_community_edges: usize,
    pub betweenness_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphCommunitiesReport {
    pub communities: Vec<GraphCommunity>,
    pub orphans: Vec<GraphOrphanCommunityHint>,
    pub bridges: Vec<GraphBridgeNote>,
    pub persisted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedCount {
    pub name: String,
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphAnalyticsReport {
    /// The graph's nodes: notes, canvases and Excalidraw drawings.
    pub note_count: usize,
    pub attachment_count: usize,
    /// Canvases, which are graph nodes (counted in `note_count` too).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub canvas_count: usize,
    /// `.excalidraw` drawings, which are graph nodes (counted in
    /// `note_count` too). `.excalidraw.md` drawings are notes.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub excalidraw_count: usize,
    pub base_count: usize,
    pub resolved_note_links: usize,
    pub average_outbound_links: f64,
    pub orphan_notes: usize,
    pub confidence: GraphConfidenceBreakdown,
    pub top_tags: Vec<NamedCount>,
    pub top_properties: Vec<NamedCount>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LinkConfidence {
    Extracted,
    Inferred,
    Ambiguous,
}

impl LinkConfidence {
    pub(crate) fn from_db(value: &str) -> Self {
        match value {
            "INFERRED" => Self::Inferred,
            "AMBIGUOUS" => Self::Ambiguous,
            _ => Self::Extracted,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Extracted => "EXTRACTED",
            Self::Inferred => "INFERRED",
            Self::Ambiguous => "AMBIGUOUS",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphConfidenceBreakdown {
    pub extracted: usize,
    pub inferred: usize,
    pub ambiguous: usize,
}

impl GraphConfidenceBreakdown {
    pub(crate) fn add(&mut self, confidence: LinkConfidence) {
        match confidence {
            LinkConfidence::Extracted => self.extracted += 1,
            LinkConfidence::Inferred => self.inferred += 1,
            LinkConfidence::Ambiguous => self.ambiguous += 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
/// The resolved links among a note set, by note index (the set's path
/// order). Compact so a host can retain it: about 30 bytes per link rather
/// than two owned ids and a map entry.
struct GraphAdjacency {
    /// Each note's id, by index.
    ids: Vec<String>,
    /// Note index by id.
    index: HashMap<String, u32>,
    /// One per link, ordered by source path, target path, and byte offset.
    edges: Vec<(u32, u32)>,
    /// Each edge's pair confidence: the preferred confidence over every link
    /// between its source and target, folded in edge order.
    edge_confidence: Vec<(LinkConfidence, f64)>,
    /// `edges[offsets[i]..offsets[i + 1]]` are note `i`'s outgoing edges.
    offsets: Vec<u32>,
    /// (inbound, outbound) edge counts by note index.
    counts: Vec<(u32, u32)>,
}

impl GraphAdjacency {
    /// The edges among `notes`: one per link whose source and target are both
    /// in `notes`, ordered by source path, target path, and byte offset, with
    /// each pair's confidence folded in that order. `notes` is in path order,
    /// so sorting by note index reproduces the path order. Links are read
    /// without joins and endpoints matched against `notes`, which also
    /// applies a permission-scoped universe.
    fn load_for(connection: &Connection, notes: &IndexedNoteSet) -> Result<Self, GraphQueryError> {
        let index = note_index(notes);
        let mut statement = connection.prepare(
            "SELECT source_document_id, resolved_target_id, byte_offset, confidence,
                    confidence_score
             FROM links WHERE resolved_target_id IS NOT NULL",
        )?;
        let mut rows = statement.query([])?;
        let mut links = Vec::new();
        while let Some(row) = rows.next()? {
            let (Some(&source), Some(&target)) =
                (index.get(row_text(row, 0)?), index.get(row_text(row, 1)?))
            else {
                continue;
            };
            links.push((
                source,
                target,
                row.get::<_, i64>(2)?,
                LinkConfidence::from_db(row_text(row, 3)?),
                row.get::<_, f64>(4)?,
            ));
        }
        links.sort_unstable_by_key(|&(source, target, offset, ..)| (source, target, offset));
        Ok(Self::from_sorted_links(
            notes,
            index,
            links
                .into_iter()
                .map(|(source, target, _, confidence, score)| (source, target, confidence, score)),
        ))
    }

    /// Build from links already in edge order.
    fn from_sorted_links(
        notes: &IndexedNoteSet,
        index: HashMap<String, u32>,
        links: impl Iterator<Item = (u32, u32, LinkConfidence, f64)>,
    ) -> Self {
        let note_count = notes.notes.len();
        let mut edges = Vec::new();
        let mut edge_confidence: Vec<(LinkConfidence, f64)> = Vec::new();
        let mut counts = vec![(0u32, 0u32); note_count];
        let mut pair_start = 0usize;
        for (source, target, confidence, score) in links {
            counts[source as usize].1 += 1;
            counts[target as usize].0 += 1;
            if edges.last() == Some(&(source, target)) {
                let mut folded = edge_confidence[pair_start];
                prefer_edge_confidence(&mut folded, (confidence, score));
                edge_confidence[pair_start] = folded;
            } else {
                pair_start = edges.len();
                edge_confidence.push((confidence, score));
                edges.push((source, target));
                continue;
            }
            edge_confidence.push(edge_confidence[pair_start]);
            edges.push((source, target));
        }
        // A pair's later edges copied the fold so far; give every edge of a
        // pair the pair's final confidence.
        let mut start = 0;
        while start < edges.len() {
            let mut end = start + 1;
            while end < edges.len() && edges[end] == edges[start] {
                end += 1;
            }
            let folded = edge_confidence[start];
            edge_confidence[start..end].fill(folded);
            start = end;
        }
        let mut offsets = vec![0u32; note_count + 1];
        for &(source, _) in &edges {
            offsets[source as usize + 1] += 1;
        }
        for position in 0..note_count {
            offsets[position + 1] += offsets[position];
        }
        Self {
            ids: notes.notes.iter().map(|note| note.id.clone()).collect(),
            index,
            edges,
            edge_confidence,
            offsets,
            counts,
        }
    }

    /// The adjacency restricted to `notes`, a subset of this one's notes in
    /// the same (path) order.
    fn restricted_to(&self, notes: &IndexedNoteSet) -> Self {
        let index = note_index(notes);
        let remap = self
            .ids
            .iter()
            .map(|id| index.get(id).copied())
            .collect::<Vec<_>>();
        let links = self
            .edges
            .iter()
            .zip(&self.edge_confidence)
            .filter_map(|(&(source, target), &(confidence, score))| {
                Some((
                    remap[source as usize]?,
                    remap[target as usize]?,
                    confidence,
                    score,
                ))
            })
            .collect::<Vec<_>>();
        Self::from_sorted_links(notes, index, links.into_iter())
    }

    fn position(&self, note_id: &str) -> Option<u32> {
        self.index.get(note_id).copied()
    }

    /// Every edge as (source id, target id), in edge order.
    fn edge_ids(&self) -> impl Iterator<Item = (&str, &str)> {
        self.edges.iter().map(|&(source, target)| {
            (
                self.ids[source as usize].as_str(),
                self.ids[target as usize].as_str(),
            )
        })
    }

    fn inbound_count(&self, note_id: &str) -> usize {
        self.position(note_id)
            .map_or(0, |position| self.counts[position as usize].0 as usize)
    }

    fn outbound_count(&self, note_id: &str) -> usize {
        self.position(note_id)
            .map_or(0, |position| self.counts[position as usize].1 as usize)
    }

    fn is_orphan(&self, note_id: &str) -> bool {
        self.position(note_id)
            .is_none_or(|position| self.counts[position as usize] == (0, 0))
    }

    fn total_resolved_links(&self) -> usize {
        self.edges.len()
    }

    fn edge_confidence(&self, source_id: &str, target_id: &str) -> (LinkConfidence, f64) {
        let (Some(source), Some(target)) = (self.position(source_id), self.position(target_id))
        else {
            return (LinkConfidence::Extracted, 1.0);
        };
        self.edges
            .binary_search(&(source, target))
            .map_or((LinkConfidence::Extracted, 1.0), |found| {
                self.edge_confidence[found]
            })
    }

    fn confidence_breakdown(&self) -> GraphConfidenceBreakdown {
        let mut breakdown = GraphConfidenceBreakdown::default();
        for &(confidence, _) in &self.edge_confidence {
            breakdown.add(confidence);
        }
        breakdown
    }

    /// The reference [`Self::shortest_path_ids`] is tested against.
    #[cfg(test)]
    fn directed(&self) -> HashMap<String, Vec<String>> {
        let mut adjacency = HashMap::<String, Vec<String>>::new();
        for (source_id, target_id) in self.edge_ids() {
            adjacency
                .entry(source_id.to_string())
                .or_default()
                .push(target_id.to_string());
        }
        adjacency
    }

    fn undirected(&self) -> HashMap<String, BTreeSet<String>> {
        let mut adjacency = HashMap::<String, BTreeSet<String>>::new();
        for (source_id, target_id) in self.edge_ids() {
            adjacency
                .entry(source_id.to_string())
                .or_default()
                .insert(target_id.to_string());
            adjacency
                .entry(target_id.to_string())
                .or_default()
                .insert(source_id.to_string());
        }
        adjacency
    }

    /// A shortest directed path from `start` to `goal` by note index,
    /// exploring each note's targets in edge order (as [`shortest_path`] does
    /// over [`Self::directed`]).
    fn shortest_path_ids(&self, start: &str, goal: &str) -> Option<Vec<String>> {
        if start == goal {
            return Some(vec![start.to_string()]);
        }
        let start_position = self.position(start)?;
        let goal_position = self.position(goal)?;
        let mut queue = VecDeque::from([start_position]);
        let mut predecessor = vec![u32::MAX; self.ids.len()];
        let mut visited = vec![false; self.ids.len()];
        visited[start_position as usize] = true;
        while let Some(current) = queue.pop_front() {
            let current_index = current as usize;
            let range =
                self.offsets[current_index] as usize..self.offsets[current_index + 1] as usize;
            for &(_, neighbor) in &self.edges[range] {
                if visited[neighbor as usize] {
                    continue;
                }
                visited[neighbor as usize] = true;
                predecessor[neighbor as usize] = current;
                if neighbor == goal_position {
                    let mut path = vec![self.ids[goal_position as usize].clone()];
                    let mut cursor = goal_position;
                    while predecessor[cursor as usize] != u32::MAX {
                        let previous = predecessor[cursor as usize];
                        path.push(self.ids[previous as usize].clone());
                        if previous == start_position {
                            break;
                        }
                        cursor = previous;
                    }
                    path.reverse();
                    return Some(path);
                }
                queue.push_back(neighbor);
            }
        }
        None
    }

    fn hubs(&self, notes: &[IndexedNote], min_degree: usize) -> Vec<GraphNodeScore> {
        let mut breakdowns = self.node_confidence_breakdowns();
        notes
            .iter()
            .filter_map(|note| {
                let inbound = self.inbound_count(&note.id);
                let outbound = self.outbound_count(&note.id);
                let total = inbound + outbound;
                (total >= min_degree).then(|| GraphNodeScore {
                    document_path: note.path.clone(),
                    inbound,
                    outbound,
                    total,
                    confidence: breakdowns.remove(note.id.as_str()).unwrap_or_default(),
                })
            })
            .collect()
    }

    /// Each node's breakdown over the edges touching it, in one pass over the
    /// edges. A self-link counts once for its node.
    fn node_confidence_breakdowns(&self) -> HashMap<&str, GraphConfidenceBreakdown> {
        let mut breakdowns = HashMap::<&str, GraphConfidenceBreakdown>::new();
        for ((source_id, target_id), &(confidence, _)) in self.edge_ids().zip(&self.edge_confidence)
        {
            breakdowns.entry(source_id).or_default().add(confidence);
            if target_id != source_id {
                breakdowns.entry(target_id).or_default().add(confidence);
            }
        }
        breakdowns
    }
}

/// Note index by id, in the set's order.
fn note_index(notes: &IndexedNoteSet) -> HashMap<String, u32> {
    notes
        .notes
        .iter()
        .enumerate()
        .map(|(position, note)| {
            (
                note.id.clone(),
                u32::try_from(position).expect("fewer than 2^32 notes"),
            )
        })
        .collect()
}

fn confidence_rank(confidence: LinkConfidence) -> u8 {
    match confidence {
        LinkConfidence::Extracted => 3,
        LinkConfidence::Inferred => 2,
        LinkConfidence::Ambiguous => 1,
    }
}

pub fn resolve_note_reference(
    paths: &VaultPaths,
    identifier: &str,
) -> Result<NoteReference, GraphQueryError> {
    resolve_note_reference_with_filter(paths, identifier, None)
}

pub fn resolve_note_reference_with_filter(
    paths: &VaultPaths,
    identifier: &str,
    filter: Option<&PermissionFilter>,
) -> Result<NoteReference, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    // Scope the candidate universe before resolving filenames or aliases. Hidden
    // notes must neither win resolution nor appear in ambiguity diagnostics.
    let candidates = load_resolution_candidates(&connection, identifier, None, false)?
        .into_iter()
        .filter(|note| filter.is_none_or(|filter| filter.is_allowed(&note.path)))
        .collect();
    let note = IndexedNoteSet::build(candidates).resolve(identifier)?;
    if let Some(filter) = filter {
        if !filter.is_allowed(&note.path) {
            return Err(PermissionError::PathDenied {
                profile: "active".to_string(),
                action: "read",
                path: note.path,
            }
            .into());
        }
    }

    Ok(NoteReference {
        id: note.id,
        path: note.path,
        matched_by: note.matched_by,
    })
}

/// Resolve only among statically and dynamically readable indexed notes.
/// Callers retaining a profile guard must bind and recheck its policy snapshot
/// and current grant around the complete operation that consumes this result.
pub fn resolve_note_reference_with_guard(
    paths: &VaultPaths,
    identifier: &str,
    guard: &dyn PermissionGuard,
) -> Result<NoteReference, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let scope = guard
        .read_filter()
        .document_scope_sql("_resolve_permission");
    let mut notes = Vec::new();
    for note in load_resolution_candidates(&connection, identifier, Some(&scope), false)? {
        if guard.has_policy_hook() {
            match guard.check_policy_decision("read", Some(&note.path)) {
                Ok(()) => {}
                Err(
                    PermissionError::PolicyHookDenied { .. } | PermissionError::PathDenied { .. },
                ) => {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        notes.push(note);
    }
    // Keep every authorized identity, including duplicate basenames. Resolution
    // and ambiguity reporting must use the same scoped candidate universe.
    let note = IndexedNoteSet::build(notes).resolve(identifier)?;
    Ok(NoteReference {
        id: note.id,
        path: note.path,
        matched_by: note.matched_by,
    })
}

pub fn list_note_identities(paths: &VaultPaths) -> Result<Vec<NoteIdentity>, GraphQueryError> {
    list_note_identities_with_filter(paths, None)
}

pub fn list_note_identities_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<NoteIdentity>, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;

    // Canvases and `.excalidraw` drawings are graph nodes but not notes:
    // callers list canvases with `list_canvas_paths`.
    Ok(notes
        .notes
        .into_iter()
        .filter(|note| !is_canvas_path(&note.path) && !is_excalidraw_path(&note.path))
        .map(|note| NoteIdentity {
            path: note.path,
            filename: note.filename,
            aliases: note.aliases,
        })
        .collect())
}

/// The indexed JSON Canvas files (`.canvas`), by path.
///
/// # Errors
///
/// When the index is missing or cannot be read.
pub fn list_canvas_paths(paths: &VaultPaths) -> Result<Vec<String>, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let mut statement = connection
        .prepare("SELECT path FROM documents WHERE lower(extension) = 'canvas' ORDER BY path")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn list_tags(paths: &VaultPaths) -> Result<Vec<NamedCount>, GraphQueryError> {
    list_tags_with_filter(paths, None)
}

pub fn list_tags_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<NamedCount>, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    match filter {
        Some(filter) => {
            let notes = filtered_note_set(&connection, Some(filter))?;
            tag_counts_for_ids(&connection, &allowed_note_ids(&notes), None)
        }
        None => tag_counts(&connection, None),
    }
}

pub fn list_tagged_note_identities(
    paths: &VaultPaths,
    tag: &str,
) -> Result<Vec<NoteIdentity>, GraphQueryError> {
    list_tagged_note_identities_with_filter(paths, tag, None)
}

pub fn list_tagged_note_identities_with_filter(
    paths: &VaultPaths,
    tag: &str,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<NoteIdentity>, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let mut indexed = notes
        .notes
        .into_iter()
        .map(|note| {
            (
                note.path.clone(),
                NoteIdentity {
                    path: note.path,
                    filename: note.filename,
                    aliases: note.aliases,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    let mut statement = connection.prepare(
        "
        SELECT DISTINCT documents.path
        FROM tags
        JOIN documents ON documents.id = tags.document_id
        WHERE documents.extension = 'md' AND tags.tag_text = ?1
        ORDER BY documents.path
        ",
    )?;
    let rows = statement.query_map([tag], |row| row.get::<_, String>(0))?;
    let mut tagged = Vec::new();
    for row in rows {
        let path = row?;
        if let Some(identity) = indexed.remove(&path) {
            tagged.push(identity);
        }
    }
    Ok(tagged)
}

pub fn query_links(
    paths: &VaultPaths,
    identifier: &str,
) -> Result<OutgoingLinksReport, GraphQueryError> {
    query_links_with_filter(paths, identifier, None)
}

pub fn query_links_with_filter(
    paths: &VaultPaths,
    identifier: &str,
    filter: Option<&PermissionFilter>,
) -> Result<OutgoingLinksReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let note = resolve_among_every_note(&connection, identifier)?;
    if let Some(filter) = filter {
        if !filter.is_allowed(&note.path) {
            return Err(PermissionError::PathDenied {
                profile: "selected profile".to_string(),
                action: "read",
                path: note.path,
            }
            .into());
        }
    }
    let mut source_cache = HashMap::new();
    let mut statement = connection.prepare(
        "
        SELECT
            links.raw_text,
            links.link_kind,
            links.display_text,
            links.target_path_candidate,
            links.target_heading,
            links.target_block,
            links.byte_offset,
            target.path
        FROM links
        LEFT JOIN documents AS target ON target.id = links.resolved_target_id
        WHERE links.source_document_id = ?1
        ORDER BY links.byte_offset
        ",
    )?;
    let rows = statement.query_map(params![&note.id], |row| {
        Ok(OutgoingLinkRow {
            raw_text: row.get(0)?,
            link_kind: row.get(1)?,
            display_text: row.get(2)?,
            target_path_candidate: row.get(3)?,
            target_heading: row.get(4)?,
            target_block: row.get(5)?,
            byte_offset: row.get(6)?,
            resolved_target_path: row.get(7)?,
        })
    })?;
    let links = rows
        .map(|row| {
            let row = row?;
            let has_resolved_target = row.resolved_target_path.is_some();
            let resolved_target_path = row
                .resolved_target_path
                .filter(|path| filter.is_none_or(|filter| filter.is_allowed(path)));
            Ok(OutgoingLinkRecord {
                raw_text: row.raw_text,
                link_kind: row.link_kind.clone(),
                display_text: row.display_text,
                target_path_candidate: row.target_path_candidate,
                target_heading: row.target_heading,
                target_block: row.target_block,
                resolved_target_path: resolved_target_path.clone(),
                resolution_status: resolution_status(
                    &row.link_kind,
                    resolved_target_path.is_some() && has_resolved_target,
                ),
                context: load_context(paths, &note.path, row.byte_offset, &mut source_cache),
            })
        })
        .collect::<Result<Vec<_>, GraphQueryError>>()?;

    Ok(OutgoingLinksReport {
        note_path: note.path,
        matched_by: note.matched_by,
        links,
    })
}

pub fn query_backlinks(
    paths: &VaultPaths,
    identifier: &str,
) -> Result<BacklinksReport, GraphQueryError> {
    query_backlinks_with_filter(paths, identifier, None)
}

/// Count link confidence for one note without including backlinks from unreadable sources.
pub fn query_note_link_confidence_with_filter(
    paths: &VaultPaths,
    note_path: &str,
    filter: Option<&PermissionFilter>,
) -> Result<GraphConfidenceBreakdown, GraphQueryError> {
    if filter.is_some_and(|filter| !filter.is_allowed(note_path)) {
        return Err(PermissionError::PathDenied {
            profile: "selected profile".to_string(),
            action: "read",
            path: note_path.to_string(),
        }
        .into());
    }
    let connection = open_existing_cache(paths)?;
    // The note's outgoing and incoming links through their indexes; the union
    // counts a self-link once. Matching either path across both joins in one
    // condition scanned every link in the vault.
    let mut statement = connection.prepare(
        "
        SELECT links.confidence, source.path, COUNT(*)
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        WHERE links.id IN (
            SELECT links.id FROM links
            JOIN documents AS note ON note.id = links.source_document_id
            WHERE note.path = ?1
            UNION
            SELECT links.id FROM links
            JOIN documents AS note ON note.id = links.resolved_target_id
            WHERE note.path = ?1
        )
        GROUP BY links.confidence, source.path
        ",
    )?;
    let rows = statement.query_map([note_path], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, usize>(2)?,
        ))
    })?;
    let mut confidence = GraphConfidenceBreakdown::default();
    for row in rows {
        let (label, source_path, count) = row?;
        if filter.is_some_and(|filter| !filter.is_allowed(&source_path)) {
            continue;
        }
        match label.as_str() {
            "EXTRACTED" => confidence.extracted += count,
            "INFERRED" => confidence.inferred += count,
            "AMBIGUOUS" => confidence.ambiguous += count,
            _ => {}
        }
    }
    Ok(confidence)
}

pub fn query_backlinks_with_filter(
    paths: &VaultPaths,
    identifier: &str,
    filter: Option<&PermissionFilter>,
) -> Result<BacklinksReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let note = resolve_among_every_note(&connection, identifier)?;
    if let Some(filter) = filter {
        if !filter.is_allowed(&note.path) {
            return Err(PermissionError::PathDenied {
                profile: "selected profile".to_string(),
                action: "read",
                path: note.path,
            }
            .into());
        }
    }
    let mut source_cache = HashMap::new();
    let mut statement = connection.prepare(
        "
        SELECT
            source.path,
            links.raw_text,
            links.link_kind,
            links.display_text,
            links.byte_offset
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        WHERE links.resolved_target_id = ?1
        ORDER BY source.path, links.byte_offset
        ",
    )?;
    let rows = statement.query_map(params![&note.id], |row| {
        Ok(BacklinkRow {
            source_path: row.get(0)?,
            raw_text: row.get(1)?,
            link_kind: row.get(2)?,
            display_text: row.get(3)?,
            byte_offset: row.get(4)?,
        })
    })?;
    let backlinks = rows
        .map(|row| {
            let row = row?;
            if filter.is_some_and(|filter| !filter.is_allowed(&row.source_path)) {
                return Ok(None);
            }
            let mut context =
                load_context(paths, &row.source_path, row.byte_offset, &mut source_cache);
            // A canvas's or drawing's JSON line says little: name the file
            // and the labels of the edges at the node (a drawing link's
            // display text), or the line of the canvas text node the link
            // is written in, instead.
            let is_canvas = is_canvas_path(&row.source_path);
            let text_line = (is_canvas && row.link_kind != "canvas_file_ref")
                .then(|| {
                    source_cache
                        .get(&row.source_path)
                        .and_then(Option::as_deref)
                        .and_then(|source| crate::canvas::text_line_at(source, row.byte_offset))
                })
                .flatten();
            if is_canvas || is_excalidraw_path(&row.source_path) {
                if let Some(context) = context.as_mut() {
                    let name = row
                        .source_path
                        .rsplit_once('/')
                        .map_or(row.source_path.as_str(), |(_, name)| name);
                    context.text = match (text_line, row.display_text.as_deref()) {
                        (Some(line), _) => format!("{name}: {line}"),
                        (None, Some(labels)) => format!("{name}: {labels}"),
                        (None, None) => name.to_string(),
                    };
                }
            }
            Ok(Some(BacklinkRecord {
                source_path: row.source_path.clone(),
                raw_text: row.raw_text,
                link_kind: row.link_kind,
                display_text: row.display_text,
                context,
            }))
        })
        .collect::<Result<Vec<_>, GraphQueryError>>()?
        .into_iter()
        .flatten()
        .collect();

    Ok(BacklinksReport {
        note_path: note.path,
        matched_by: note.matched_by,
        backlinks,
    })
}

/// The notes and resolved links whole-graph reports read, loaded once. A
/// host may keep one for as long as the cache state it was loaded from is
/// unchanged (see `NoteStoreSnapshot::state_key`).
pub struct LoadedGraph {
    notes: IndexedNoteSet,
    adjacency: GraphAdjacency,
    scoped: bool,
}

impl LoadedGraph {
    /// The readable notes, restricted by `filter`, and the links among them.
    pub fn load(
        connection: &Connection,
        filter: Option<&PermissionFilter>,
    ) -> Result<Self, GraphQueryError> {
        let notes = filtered_note_set(connection, filter)?;
        let adjacency = filtered_graph_adjacency(connection, &notes)?;
        Ok(Self {
            notes,
            adjacency,
            scoped: filter.is_some(),
        })
    }

    /// A shortest link path between two notes.
    pub fn path_report(&self, from: &str, to: &str) -> Result<GraphPathReport, GraphQueryError> {
        build_graph_path_report(&self.notes, &self.adjacency, from, to)
    }

    /// The most connected notes.
    #[must_use]
    pub fn hubs_report(&self) -> GraphHubsReport {
        build_graph_hubs_report(&self.notes, &self.adjacency)
    }

    /// Vault-wide graph statistics; tag, property, and document counts come
    /// from `connection`, which must read the same cache state.
    pub fn analytics_report(
        &self,
        connection: &Connection,
    ) -> Result<GraphAnalyticsReport, GraphQueryError> {
        build_graph_analytics_report(connection, &self.notes, &self.adjacency, self.scoped)
    }
}

pub fn query_graph_path(
    paths: &VaultPaths,
    from_identifier: &str,
    to_identifier: &str,
) -> Result<GraphPathReport, GraphQueryError> {
    query_graph_path_with_filter(paths, from_identifier, to_identifier, None)
}

pub fn query_graph_path_with_filter(
    paths: &VaultPaths,
    from_identifier: &str,
    to_identifier: &str,
    filter: Option<&PermissionFilter>,
) -> Result<GraphPathReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    LoadedGraph::load(&connection, filter)?.path_report(from_identifier, to_identifier)
}

pub fn query_graph_hubs(paths: &VaultPaths) -> Result<GraphHubsReport, GraphQueryError> {
    query_graph_hubs_with_filter(paths, None)
}

pub fn query_graph_hubs_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphHubsReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    Ok(LoadedGraph::load(&connection, filter)?.hubs_report())
}

pub fn query_graph_moc_candidates(paths: &VaultPaths) -> Result<GraphMocReport, GraphQueryError> {
    query_graph_moc_candidates_with_filter(paths, None)
}

pub fn query_graph_moc_candidates_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphMocReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let adjacency = filtered_graph_adjacency(&connection, &notes)?;
    Ok(build_graph_moc_report(&notes, &adjacency))
}

pub fn query_graph_dead_ends(paths: &VaultPaths) -> Result<GraphDeadEndsReport, GraphQueryError> {
    query_graph_dead_ends_with_filter(paths, None)
}

pub fn query_graph_dead_ends_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphDeadEndsReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let adjacency = filtered_graph_adjacency(&connection, &notes)?;
    Ok(build_graph_dead_ends_report(&notes, &adjacency))
}

pub fn query_graph_components(
    paths: &VaultPaths,
) -> Result<GraphComponentsReport, GraphQueryError> {
    query_graph_components_with_filter(paths, None)
}

pub fn query_graph_components_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphComponentsReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let adjacency = filtered_graph_adjacency(&connection, &notes)?;
    Ok(build_graph_components_report(&notes, &adjacency))
}

pub fn query_graph_communities(
    paths: &VaultPaths,
    persist: bool,
) -> Result<GraphCommunitiesReport, GraphQueryError> {
    query_graph_communities_with_filter(paths, None, persist)
}

pub fn query_graph_communities_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
    persist: bool,
) -> Result<GraphCommunitiesReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let adjacency = filtered_graph_adjacency(&connection, &notes)?;
    let report = build_graph_communities_report(&connection, &notes, &adjacency, persist)?;
    Ok(report)
}

/// A pair's links in order decide its confidence: a later link replaces
/// the current one when its confidence ranks higher or its score is higher.
pub(crate) fn prefer_edge_confidence(
    existing: &mut (LinkConfidence, f64),
    next: (LinkConfidence, f64),
) {
    if confidence_rank(next.0) > confidence_rank(existing.0) || next.1 > existing.1 {
        *existing = next;
    }
}

/// The confidence breakdown of [`query_graph_analytics`] alone: every link
/// counted with its pair's confidence, in one ordered pass instead of
/// building the whole graph (seconds at 100K notes).
pub fn query_graph_confidence(
    paths: &VaultPaths,
) -> Result<GraphConfidenceBreakdown, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    Ok(crate::graph_confidence::read(&connection)?)
}

pub fn query_graph_analytics(paths: &VaultPaths) -> Result<GraphAnalyticsReport, GraphQueryError> {
    query_graph_analytics_with_filter(paths, None)
}

pub fn query_graph_analytics_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphAnalyticsReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    LoadedGraph::load(&connection, filter)?.analytics_report(&connection)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphExportNode {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphExportEdge {
    pub source: String,
    pub target: String,
    pub confidence: LinkConfidence,
    pub confidence_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GraphExportReport {
    pub nodes: Vec<GraphExportNode>,
    pub edges: Vec<GraphExportEdge>,
}

pub fn export_graph(paths: &VaultPaths) -> Result<GraphExportReport, GraphQueryError> {
    export_graph_with_filter(paths, None)
}

pub fn export_graph_with_filter(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<GraphExportReport, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let notes = filtered_note_set(&connection, filter)?;
    let adjacency = filtered_graph_adjacency(&connection, &notes)?;
    let id_to_path: HashMap<&str, &str> = notes
        .notes
        .iter()
        .map(|note| (note.id.as_str(), note.path.as_str()))
        .collect();
    let export_nodes = notes
        .notes
        .iter()
        .map(|note| GraphExportNode {
            id: note.path.clone(),
            path: note.path.clone(),
        })
        .collect();
    let edges = adjacency
        .edge_ids()
        .zip(&adjacency.edge_confidence)
        .filter_map(|((src_id, tgt_id), &(confidence, confidence_score))| {
            let src = id_to_path.get(src_id)?;
            let tgt = id_to_path.get(tgt_id)?;
            Some(GraphExportEdge {
                source: (*src).to_string(),
                target: (*tgt).to_string(),
                confidence,
                confidence_score,
            })
        })
        .collect();
    Ok(GraphExportReport {
        nodes: export_nodes,
        edges,
    })
}

fn build_graph_path_report(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
    from_identifier: &str,
    to_identifier: &str,
) -> Result<GraphPathReport, GraphQueryError> {
    let from = notes.resolve(from_identifier)?;
    let to = notes.resolve(to_identifier)?;
    let path_by_id = notes
        .notes
        .iter()
        .map(|note| (note.id.as_str(), note.path.as_str()))
        .collect::<HashMap<_, _>>();
    let path_ids = adjacency
        .shortest_path_ids(&from.id, &to.id)
        .unwrap_or_default();
    let path = path_ids
        .iter()
        .cloned()
        .map(|id| {
            path_by_id
                .get(id.as_str())
                .map(|path| (*path).to_string())
                .unwrap_or(id)
        })
        .collect::<Vec<_>>();
    let hops = path_ids
        .windows(2)
        .filter_map(|pair| {
            let source_id = pair.first()?;
            let target_id = pair.get(1)?;
            let (confidence, confidence_score) = adjacency.edge_confidence(source_id, target_id);
            Some(GraphPathHop {
                source: path_by_id
                    .get(source_id.as_str())
                    .map_or_else(|| source_id.clone(), |path| (*path).to_string()),
                target: path_by_id
                    .get(target_id.as_str())
                    .map_or_else(|| target_id.clone(), |path| (*path).to_string()),
                confidence,
                confidence_score,
            })
        })
        .collect();
    Ok(GraphPathReport {
        from_path: from.path,
        to_path: to.path,
        path,
        hops,
    })
}

fn build_graph_hubs_report(notes: &IndexedNoteSet, adjacency: &GraphAdjacency) -> GraphHubsReport {
    let mut scored = adjacency.hubs(&notes.notes, 0);
    scored.sort_by(|left, right| {
        right
            .total
            .cmp(&left.total)
            .then(right.inbound.cmp(&left.inbound))
            .then(right.outbound.cmp(&left.outbound))
            .then(left.document_path.cmp(&right.document_path))
    });

    GraphHubsReport { notes: scored }
}

fn build_graph_moc_report(notes: &IndexedNoteSet, adjacency: &GraphAdjacency) -> GraphMocReport {
    let mut candidates = notes
        .notes
        .iter()
        .filter_map(|note| {
            let inbound = adjacency.inbound_count(&note.id);
            let outbound = adjacency.outbound_count(&note.id);
            let mut reasons = Vec::new();
            let lower_path = note.path.to_ascii_lowercase();
            if outbound >= 3 {
                reasons.push(format!("{outbound} outbound links"));
            }
            if inbound >= 2 {
                reasons.push(format!("{inbound} inbound links"));
            }
            if ["index", "home", "overview", "hub", "map", "moc"]
                .iter()
                .any(|keyword| lower_path.contains(keyword))
            {
                reasons.push("title hints at an index note".to_string());
            }
            if reasons.is_empty() {
                return None;
            }

            let title_bonus = usize::from(
                ["index", "home", "overview", "hub", "map", "moc"]
                    .iter()
                    .any(|keyword| lower_path.contains(keyword)),
            ) * 5;
            Some(GraphMocCandidate {
                document_path: note.path.clone(),
                inbound,
                outbound,
                score: outbound.saturating_mul(3) + inbound + title_bonus,
                reasons,
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then(right.outbound.cmp(&left.outbound))
            .then(right.inbound.cmp(&left.inbound))
            .then(left.document_path.cmp(&right.document_path))
    });

    GraphMocReport { notes: candidates }
}

fn build_graph_dead_ends_report(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
) -> GraphDeadEndsReport {
    let mut dead_ends = notes
        .notes
        .iter()
        .filter(|note| adjacency.outbound_count(&note.id) == 0)
        .map(|note| note.path.clone())
        .collect::<Vec<_>>();
    dead_ends.sort();

    GraphDeadEndsReport { notes: dead_ends }
}

fn build_graph_components_report(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
) -> GraphComponentsReport {
    let undirected = adjacency.undirected();
    let path_by_id = notes
        .notes
        .iter()
        .map(|note| (note.id.clone(), note.path.clone()))
        .collect::<HashMap<_, _>>();
    let mut remaining = notes
        .notes
        .iter()
        .map(|note| note.id.clone())
        .collect::<BTreeSet<_>>();
    let mut components = Vec::new();

    while let Some(start) = remaining.pop_first() {
        let mut queue = VecDeque::from([start.clone()]);
        let mut visited = BTreeSet::from([start]);
        while let Some(current) = queue.pop_front() {
            for neighbor in undirected.get(&current).into_iter().flatten() {
                if visited.insert(neighbor.clone()) {
                    remaining.remove(neighbor);
                    queue.push_back(neighbor.clone());
                }
            }
        }

        let notes = visited
            .into_iter()
            .map(|id| path_by_id.get(&id).cloned().unwrap_or(id))
            .collect::<Vec<_>>();
        components.push(GraphComponent {
            size: notes.len(),
            notes,
        });
    }

    components.sort_by(|left, right| {
        right
            .size
            .cmp(&left.size)
            .then(left.notes.cmp(&right.notes))
    });

    GraphComponentsReport { components }
}

#[allow(clippy::too_many_lines, clippy::unnecessary_map_or)]
fn build_graph_communities_report(
    connection: &Connection,
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
    persist: bool,
) -> Result<GraphCommunitiesReport, GraphQueryError> {
    let tag_map = tag_sets_for_notes(connection, notes)?;
    let assignments = detect_graph_communities(notes, adjacency);
    let path_by_id = notes
        .notes
        .iter()
        .map(|note| (note.id.clone(), note.path.clone()))
        .collect::<HashMap<_, _>>();
    let mut members_by_community = HashMap::<usize, Vec<String>>::new();
    for note in &notes.notes {
        let community = assignments.get(&note.id).copied().unwrap_or(0);
        members_by_community
            .entry(community)
            .or_default()
            .push(note.id.clone());
    }

    let mut raw = members_by_community.into_iter().collect::<Vec<_>>();
    raw.sort_by(|(_, left), (_, right)| {
        let left_path = left
            .iter()
            .filter_map(|id| path_by_id.get(id))
            .min()
            .cloned()
            .unwrap_or_default();
        let right_path = right
            .iter()
            .filter_map(|id| path_by_id.get(id))
            .min()
            .cloned()
            .unwrap_or_default();
        right
            .len()
            .cmp(&left.len())
            .then(left_path.cmp(&right_path))
    });
    let stable_id_by_raw = raw
        .iter()
        .enumerate()
        .map(|(index, (raw_id, _))| (*raw_id, index + 1))
        .collect::<HashMap<_, _>>();

    let mut communities = Vec::new();
    for (raw_id, member_ids) in raw {
        if member_ids.len() < 2 {
            continue;
        }
        let id = stable_id_by_raw[&raw_id];
        let member_set = member_ids.iter().cloned().collect::<HashSet<_>>();
        let mut internal_edges = 0usize;
        let mut boundary_by_note = HashMap::<String, usize>::new();
        let mut external_counts = HashMap::<usize, usize>::new();
        for (source_id, target_id) in adjacency.edge_ids() {
            let source_inside = member_set.contains(source_id);
            let target_inside = member_set.contains(target_id);
            if source_inside && target_inside {
                internal_edges += 1;
            } else if source_inside || target_inside {
                let boundary_id = if source_inside { source_id } else { target_id };
                *boundary_by_note.entry(boundary_id.to_string()).or_default() += 1;
                let other_id = if source_inside { target_id } else { source_id };
                if let Some(other_raw) = assignments.get(other_id) {
                    if let Some(other_stable) = stable_id_by_raw.get(other_raw) {
                        *external_counts.entry(*other_stable).or_default() += 1;
                    }
                }
            }
        }
        let possible_edges = member_ids
            .len()
            .saturating_mul(member_ids.len().saturating_sub(1));
        let cohesion = if possible_edges == 0 {
            0.0
        } else {
            count_as_f64(internal_edges) / count_as_f64(possible_edges)
        };
        let mut notes_paths = member_ids
            .iter()
            .filter_map(|id| path_by_id.get(id).cloned())
            .collect::<Vec<_>>();
        notes_paths.sort();
        let mut top_nodes = member_ids
            .iter()
            .map(|id| {
                (
                    path_by_id.get(id).cloned().unwrap_or_else(|| id.clone()),
                    adjacency.inbound_count(id) + adjacency.outbound_count(id),
                )
            })
            .collect::<Vec<_>>();
        top_nodes.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
        let mut boundary_notes = boundary_by_note
            .into_keys()
            .filter_map(|id| path_by_id.get(&id).cloned())
            .collect::<Vec<_>>();
        boundary_notes.sort();
        let mut inter_community_edges = external_counts
            .into_iter()
            .map(|(id, count)| NamedCount {
                name: id.to_string(),
                count,
            })
            .collect::<Vec<_>>();
        inter_community_edges.sort_by(|left, right| {
            right
                .count
                .cmp(&left.count)
                .then(left.name.cmp(&right.name))
        });
        communities.push(GraphCommunity {
            id,
            label: community_label(&member_ids, &path_by_id, &tag_map),
            size: notes_paths.len(),
            cohesion,
            top_nodes: top_nodes
                .into_iter()
                .take(3)
                .map(|(path, _)| path)
                .collect(),
            boundary_notes,
            inter_community_edges,
            notes: notes_paths,
        });
    }

    let community_tags = communities
        .iter()
        .map(|community| {
            let tags = community
                .notes
                .iter()
                .filter_map(|path| {
                    notes
                        .notes
                        .iter()
                        .find(|note| &note.path == path)
                        .and_then(|note| tag_map.get(&note.id))
                })
                .flat_map(|tags| tags.iter().cloned())
                .collect::<BTreeSet<_>>();
            (community.id, tags)
        })
        .collect::<HashMap<_, _>>();
    let orphans = notes
        .notes
        .iter()
        .filter(|note| adjacency.is_orphan(&note.id))
        .map(|note| {
            let own_tags = tag_map.get(&note.id).cloned().unwrap_or_default();
            let mut best = None;
            for (community_id, tags) in &community_tags {
                let score = jaccard(&own_tags, tags);
                if best
                    .as_ref()
                    .map_or(true, |(_, best_score): &(usize, f64)| score > *best_score)
                {
                    best = Some((*community_id, score));
                }
            }
            GraphOrphanCommunityHint {
                document_path: note.path.clone(),
                closest_community: best.map(|(id, _)| id),
                tag_overlap: best.map_or(0.0, |(_, score)| score),
            }
        })
        .collect::<Vec<_>>();
    let mut bridges = Vec::new();
    for note in &notes.notes {
        let Some(raw_community) = assignments.get(&note.id) else {
            continue;
        };
        let Some(community_id) = stable_id_by_raw.get(raw_community).copied() else {
            continue;
        };
        let cross = adjacency
            .edge_ids()
            .filter(|(source_id, target_id)| {
                (*source_id == note.id || *target_id == note.id)
                    && assignments.get(*source_id) != assignments.get(*target_id)
            })
            .count();
        if cross > 0 {
            bridges.push(GraphBridgeNote {
                document_path: note.path.clone(),
                community_id,
                cross_community_edges: cross,
                betweenness_score: count_as_f64(cross),
            });
        }
    }
    bridges.sort_by(|left, right| {
        right
            .cross_community_edges
            .cmp(&left.cross_community_edges)
            .then(left.document_path.cmp(&right.document_path))
    });

    if persist {
        persist_graph_clusters(
            connection,
            notes,
            &assignments,
            &stable_id_by_raw,
            &communities,
        )?;
    }

    Ok(GraphCommunitiesReport {
        communities,
        orphans,
        bridges,
        persisted: persist,
    })
}

fn detect_graph_communities(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
) -> HashMap<String, usize> {
    if notes.notes.len() > 1000 {
        return detect_graph_communities_partitioned(notes, adjacency);
    }
    detect_graph_communities_unpartitioned(notes, adjacency)
}

fn detect_graph_communities_partitioned(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
) -> HashMap<String, usize> {
    let undirected = adjacency.undirected();
    let components = connected_component_note_ids(notes, &undirected);
    let mut assignments = HashMap::new();
    let mut next_community = 1usize;
    for component in components {
        let component_notes = notes
            .notes
            .iter()
            .filter(|note| component.contains(&note.id))
            .cloned()
            .collect::<Vec<_>>();
        let component_set = IndexedNoteSet::build(component_notes);
        let component_adjacency = adjacency.restricted_to(&component_set);
        let local = detect_graph_communities_unpartitioned(&component_set, &component_adjacency);
        let mut remap = HashMap::<usize, usize>::new();
        for (document_id, local_community) in local {
            let community = *remap.entry(local_community).or_insert_with(|| {
                let current = next_community;
                next_community += 1;
                current
            });
            assignments.insert(document_id, community);
        }
    }
    assignments
}

fn detect_graph_communities_unpartitioned(
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
) -> HashMap<String, usize> {
    let undirected = adjacency.undirected();
    if adjacency.edges.len() < notes.notes.len().saturating_mul(2) {
        return component_assignments(notes, &undirected);
    }
    let pruned = bridge_pruned_adjacency(&undirected);
    let pruned_components = component_assignments(notes, &pruned);
    let component_count = pruned_components
        .values()
        .copied()
        .collect::<BTreeSet<_>>()
        .len();
    if component_count > 1 {
        return pruned_components;
    }
    let mut labels = notes
        .notes
        .iter()
        .enumerate()
        .map(|(index, note)| (note.id.clone(), index))
        .collect::<HashMap<_, _>>();
    for _ in 0..20 {
        let mut changed = false;
        for note in &notes.notes {
            let mut counts = HashMap::<usize, usize>::new();
            for neighbor in undirected.get(&note.id).into_iter().flatten() {
                if let Some(label) = labels.get(neighbor) {
                    *counts.entry(*label).or_default() += 1;
                }
            }
            if let Some((best_label, _)) = counts
                .into_iter()
                .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(&left.0)))
            {
                if labels.get(&note.id).copied() != Some(best_label) {
                    labels.insert(note.id.clone(), best_label);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    labels
}

fn connected_component_note_ids(
    notes: &IndexedNoteSet,
    undirected: &HashMap<String, BTreeSet<String>>,
) -> Vec<BTreeSet<String>> {
    let mut remaining = notes
        .notes
        .iter()
        .map(|note| note.id.clone())
        .collect::<BTreeSet<_>>();
    let mut components = Vec::new();
    while let Some(start) = remaining.pop_first() {
        let mut component = BTreeSet::from([start.clone()]);
        let mut queue = VecDeque::from([start]);
        while let Some(current) = queue.pop_front() {
            for neighbor in undirected.get(&current).into_iter().flatten() {
                if remaining.remove(neighbor) {
                    component.insert(neighbor.clone());
                    queue.push_back(neighbor.clone());
                }
            }
        }
        components.push(component);
    }
    components
}

fn bridge_pruned_adjacency(
    undirected: &HashMap<String, BTreeSet<String>>,
) -> HashMap<String, BTreeSet<String>> {
    let mut pruned = HashMap::<String, BTreeSet<String>>::new();
    for (source, neighbors) in undirected {
        pruned.entry(source.clone()).or_default();
        for target in neighbors {
            if source > target {
                continue;
            }
            let source_neighbors = undirected.get(source).cloned().unwrap_or_default();
            let target_neighbors = undirected.get(target).cloned().unwrap_or_default();
            let shared = source_neighbors.intersection(&target_neighbors).count();
            if shared == 0 && source_neighbors.len() > 1 && target_neighbors.len() > 1 {
                continue;
            }
            pruned
                .entry(source.clone())
                .or_default()
                .insert(target.clone());
            pruned
                .entry(target.clone())
                .or_default()
                .insert(source.clone());
        }
    }
    pruned
}

fn component_assignments(
    notes: &IndexedNoteSet,
    undirected: &HashMap<String, BTreeSet<String>>,
) -> HashMap<String, usize> {
    let mut remaining = notes
        .notes
        .iter()
        .map(|note| note.id.clone())
        .collect::<BTreeSet<_>>();
    let mut assignments = HashMap::new();
    let mut component_id = 0usize;
    while let Some(start) = remaining.pop_first() {
        component_id += 1;
        let mut queue = VecDeque::from([start.clone()]);
        assignments.insert(start.clone(), component_id);
        while let Some(current) = queue.pop_front() {
            for neighbor in undirected.get(&current).into_iter().flatten() {
                if remaining.remove(neighbor) {
                    assignments.insert(neighbor.clone(), component_id);
                    queue.push_back(neighbor.clone());
                }
            }
        }
    }
    assignments
}

fn tag_sets_for_notes(
    connection: &Connection,
    notes: &IndexedNoteSet,
) -> Result<HashMap<String, BTreeSet<String>>, GraphQueryError> {
    let allowed_ids = allowed_note_ids(notes);
    let mut map = HashMap::<String, BTreeSet<String>>::new();
    let mut statement = connection
        .prepare("SELECT document_id, tag_text FROM tags ORDER BY document_id, tag_text")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (document_id, tag) = row?;
        if allowed_ids.contains(&document_id) {
            map.entry(document_id).or_default().insert(tag);
        }
    }
    Ok(map)
}

fn community_label(
    member_ids: &[String],
    path_by_id: &HashMap<String, String>,
    tag_map: &HashMap<String, BTreeSet<String>>,
) -> String {
    let mut tag_counts = HashMap::<String, usize>::new();
    for id in member_ids {
        for tag in tag_map.get(id).into_iter().flatten() {
            *tag_counts.entry(tag.clone()).or_default() += 1;
        }
    }
    let mut tags = tag_counts.into_iter().collect::<Vec<_>>();
    tags.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
    if !tags.is_empty() {
        return tags
            .into_iter()
            .take(3)
            .map(|(tag, _)| tag)
            .collect::<Vec<_>>()
            .join(", ");
    }
    member_ids
        .iter()
        .filter_map(|id| path_by_id.get(id))
        .min()
        .cloned()
        .unwrap_or_else(|| "community".to_string())
}

fn jaccard(left: &BTreeSet<String>, right: &BTreeSet<String>) -> f64 {
    if left.is_empty() && right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(right).count();
    let union = left.union(right).count();
    if union == 0 {
        0.0
    } else {
        count_as_f64(intersection) / count_as_f64(union)
    }
}

fn persist_graph_clusters(
    connection: &Connection,
    notes: &IndexedNoteSet,
    assignments: &HashMap<String, usize>,
    stable_id_by_raw: &HashMap<usize, usize>,
    communities: &[GraphCommunity],
) -> Result<(), GraphQueryError> {
    connection.execute("DELETE FROM graph_clusters", [])?;
    let metadata = communities
        .iter()
        .map(|community| (community.id, (community.label.clone(), community.cohesion)))
        .collect::<HashMap<_, _>>();
    let mut statement = connection.prepare(
        "
        INSERT INTO graph_clusters (document_id, community_id, label, cohesion, computed_at)
        VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
        ",
    )?;
    for note in &notes.notes {
        let Some(raw_id) = assignments.get(&note.id) else {
            continue;
        };
        let Some(stable_id) = stable_id_by_raw.get(raw_id) else {
            continue;
        };
        let (label, cohesion) = metadata
            .get(stable_id)
            .cloned()
            .unwrap_or_else(|| ("singleton".to_string(), 0.0));
        statement.execute(params![
            &note.id,
            i64::try_from(*stable_id).unwrap_or(i64::MAX),
            label,
            cohesion,
        ])?;
    }
    Ok(())
}

/// `scoped` says whether `notes` is a permission-filtered universe; without
/// one, tag and property counts read every note instead of binding each id.
fn build_graph_analytics_report(
    connection: &Connection,
    notes: &IndexedNoteSet,
    adjacency: &GraphAdjacency,
    scoped: bool,
) -> Result<GraphAnalyticsReport, GraphQueryError> {
    let (top_tags, top_properties) = if scoped {
        let allowed_ids = allowed_note_ids(notes);
        (
            tag_counts_for_ids(connection, &allowed_ids, Some(10))?,
            top_property_counts_for_ids(connection, &allowed_ids)?,
        )
    } else {
        (
            tag_counts(connection, Some(10))?,
            top_property_counts(connection)?,
        )
    };
    let resolved_note_links = adjacency.total_resolved_links();
    let orphan_notes = notes
        .notes
        .iter()
        .filter(|note| adjacency.is_orphan(&note.id))
        .count();
    let note_count = notes.notes.len();

    Ok(GraphAnalyticsReport {
        note_count,
        attachment_count: count_documents_by_extension_group(connection, "attachment")?,
        canvas_count: notes
            .notes
            .iter()
            .filter(|note| is_canvas_path(&note.path))
            .count(),
        excalidraw_count: notes
            .notes
            .iter()
            .filter(|note| is_excalidraw_path(&note.path))
            .count(),
        base_count: count_documents_by_extension_group(connection, "base")?,
        resolved_note_links,
        average_outbound_links: if note_count == 0 {
            0.0
        } else {
            count_as_f64(resolved_note_links) / count_as_f64(note_count)
        },
        orphan_notes,
        confidence: adjacency.confidence_breakdown(),
        top_tags,
        top_properties,
    })
}

fn open_existing_cache(paths: &VaultPaths) -> Result<Connection, GraphQueryError> {
    if !paths.cache_db().exists() {
        return Err(GraphQueryError::CacheMissing);
    }

    Ok(crate::open_cache_connection(paths)?)
}

fn load_indexed_notes(connection: &Connection) -> Result<IndexedNoteSet, GraphQueryError> {
    let mut alias_statement =
        connection.prepare("SELECT document_id, alias_text FROM aliases ORDER BY alias_text")?;
    let alias_rows = alias_statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut aliases_by_document = HashMap::new();
    for row in alias_rows {
        let (document_id, alias_text) = row?;
        aliases_by_document
            .entry(document_id)
            .or_insert_with(Vec::new)
            .push(alias_text);
    }

    // Canvases and `.excalidraw` drawings are graph nodes too: their file
    // references and element links are edges.
    let mut statement = connection.prepare(
        "SELECT id, path, filename FROM documents
         WHERE extension IN ('md', 'canvas', 'excalidraw')
         ORDER BY path",
    )?;
    let rows = statement.query_map([], |row| {
        let id: String = row.get(0)?;
        Ok(IndexedNote {
            aliases: aliases_by_document.remove(&id).unwrap_or_default(),
            id,
            path: row.get(1)?,
            filename: row.get(2)?,
        })
    })?;

    let notes = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(GraphQueryError::from)?;
    Ok(IndexedNoteSet::build(notes))
}

/// A text column borrowed from the row, without allocating.
fn row_text<'row>(
    row: &'row rusqlite::Row<'_>,
    column: usize,
) -> Result<&'row str, rusqlite::Error> {
    row.get_ref(column)?.as_str().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

/// Resolve `identifier` among every indexed note, as callers that check
/// permissions on the resolved note itself do, reading only candidate rows.
/// Resolve among every note and canvas, as link queries do: a canvas is
/// named by its path or its file name with `.canvas`.
fn resolve_among_every_note(
    connection: &Connection,
    identifier: &str,
) -> Result<ResolvedNote, GraphQueryError> {
    IndexedNoteSet::build(load_resolution_candidates(
        connection, identifier, None, true,
    )?)
    .resolve(identifier)
}

/// Resolve a note or canvas the way `note links`, `note backlinks` and
/// `graph path` do: notes as [`resolve_note_reference`] does, and canvases
/// by path or by file name with `.canvas`.
pub fn resolve_graph_node_reference(
    paths: &VaultPaths,
    identifier: &str,
) -> Result<NoteReference, GraphQueryError> {
    let connection = open_existing_cache(paths)?;
    let note = resolve_among_every_note(&connection, identifier)?;
    Ok(NoteReference {
        id: note.id,
        path: note.path,
        matched_by: note.matched_by,
    })
}

/// The candidate query of [`load_resolution_candidates`]. Its five `?`
/// parameters follow the scope's own.
fn resolution_candidate_sql(cte: &str, clause: &str, include_canvases: bool) -> String {
    let extensions = if include_canvases {
        "IN ('md', 'canvas')"
    } else {
        "= 'md'"
    };
    // `+` keeps SQLite from walking the extension index over every note and
    // testing each against the candidates: the plan must start from the few
    // candidate IDs. (At 100K notes the extension scan cost about 20 ms per
    // resolution, and `note info` resolves three times.)
    format!(
        "{cte}SELECT documents.id, documents.path, documents.filename FROM documents
         WHERE +documents.extension {extensions}{clause} AND documents.id IN (
             SELECT id FROM documents WHERE path = ? COLLATE NOCASE
             UNION SELECT id FROM documents
                 WHERE path = ? COLLATE NOCASE AND path GLOB '*.md'
             UNION SELECT id FROM documents WHERE filename = ? COLLATE NOCASE
             UNION SELECT id FROM documents WHERE filename = ? COLLATE NOCASE
             UNION SELECT document_id FROM aliases WHERE alias_text = ? COLLATE NOCASE)
         ORDER BY documents.path"
    )
}

/// The indexed notes through which `identifier` can resolve, in `path` order:
/// those whose path, path without `.md`, file name, file name with `.md`, or
/// alias equals it ignoring ASCII case. These are exactly the entries
/// [`IndexedNoteSet::resolve`] consults, so resolving among them equals
/// resolving among every note, including ambiguity and tie-breaking, while
/// reading only the candidates' rows through the schema v35 indexes.
fn load_resolution_candidates(
    connection: &Connection,
    identifier: &str,
    scope: Option<&crate::permissions::PermissionSql>,
    include_canvases: bool,
) -> Result<Vec<IndexedNote>, GraphQueryError> {
    let lower = identifier.to_ascii_lowercase();
    let with_extension = format!("{lower}.md");
    // `name.md` also resolves a note whose file name is `name`, and
    // `name.canvas` a canvas.
    let without_extension = lower
        .strip_suffix(".md")
        .or_else(|| lower.strip_suffix(".canvas").filter(|_| include_canvases))
        .map(ToOwned::to_owned);
    let (cte, clause) = scope.map_or((String::new(), String::new()), |scope| {
        (scope.cte.clone(), scope.clause.clone())
    });
    let sql = resolution_candidate_sql(&cte, &clause, include_canvases);
    let mut values: Vec<Option<String>> =
        scope.map_or_default(|scope| scope.params.iter().cloned().map(Some).collect());
    values.extend([
        Some(lower.clone()),
        Some(with_extension),
        Some(lower.clone()),
        without_extension,
        Some(lower),
    ]);
    let mut statement = connection.prepare(&sql)?;
    let mut notes = statement
        .query_map(params_from_iter(values.iter()), |row| {
            Ok(IndexedNote {
                id: row.get(0)?,
                path: row.get(1)?,
                filename: row.get(2)?,
                aliases: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut aliases = connection
        .prepare("SELECT alias_text FROM aliases WHERE document_id = ?1 ORDER BY alias_text")?;
    for note in &mut notes {
        note.aliases = aliases
            .query_map([&note.id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
    }
    Ok(notes)
}

fn filtered_note_set(
    connection: &Connection,
    filter: Option<&PermissionFilter>,
) -> Result<IndexedNoteSet, GraphQueryError> {
    let notes = load_indexed_notes(connection)?;
    let Some(filter) = filter else {
        return Ok(notes);
    };
    Ok(IndexedNoteSet::build(
        notes
            .notes
            .into_iter()
            .filter(|note| filter.is_allowed(&note.path))
            .collect(),
    ))
}

fn allowed_note_ids(notes: &IndexedNoteSet) -> HashSet<String> {
    notes.notes.iter().map(|note| note.id.clone()).collect()
}

fn filtered_graph_adjacency(
    connection: &Connection,
    notes: &IndexedNoteSet,
) -> Result<GraphAdjacency, GraphQueryError> {
    GraphAdjacency::load_for(connection, notes)
}

fn is_canvas_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("canvas"))
}

/// A `.excalidraw` drawing file; `.excalidraw.md` drawings are notes.
fn is_excalidraw_path(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("excalidraw"))
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn strip_markdown_extension(path: &str) -> &str {
    path.strip_suffix(".md").unwrap_or(path)
}

fn resolution_status(link_kind: &str, has_resolved_target: bool) -> ResolutionStatus {
    if link_kind == "external" {
        ResolutionStatus::External
    } else if has_resolved_target {
        ResolutionStatus::Resolved
    } else {
        ResolutionStatus::Unresolved
    }
}

fn load_context(
    paths: &VaultPaths,
    relative_path: &str,
    byte_offset: usize,
    source_cache: &mut HashMap<String, Option<String>>,
) -> Option<LineContext> {
    let source = if let Some(source) = source_cache.get(relative_path) {
        source.clone()
    } else {
        let source = fs::read_to_string(paths.vault_root().join(relative_path)).ok();
        source_cache.insert(relative_path.to_string(), source.clone());
        source
    };

    source.and_then(|text| line_context(&text, byte_offset))
}

fn line_context(source: &str, byte_offset: usize) -> Option<LineContext> {
    let clamped = byte_offset.min(source.len());
    if !source.is_char_boundary(clamped) {
        return None;
    }

    let prefix = &source[..clamped];
    let line_start = prefix.rfind('\n').map_or(0, |index| index + 1);
    let line_end = source[clamped..]
        .find('\n')
        .map_or(source.len(), |index| clamped + index);
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = source[line_start..clamped].chars().count() + 1;

    Some(LineContext {
        line,
        column,
        text: source[line_start..line_end]
            .trim_end_matches('\r')
            .to_string(),
    })
}

struct OutgoingLinkRow {
    raw_text: String,
    link_kind: String,
    display_text: Option<String>,
    target_path_candidate: Option<String>,
    target_heading: Option<String>,
    target_block: Option<String>,
    byte_offset: usize,
    resolved_target_path: Option<String>,
}

struct BacklinkRow {
    source_path: String,
    raw_text: String,
    link_kind: String,
    display_text: Option<String>,
    byte_offset: usize,
}

fn count_documents_by_extension_group(
    connection: &Connection,
    group: &str,
) -> Result<usize, GraphQueryError> {
    let sql = match group {
        "attachment" => {
            "SELECT COUNT(*) FROM documents
             WHERE extension NOT IN ('md', 'base', 'canvas', 'excalidraw')"
        }
        "base" => "SELECT COUNT(*) FROM documents WHERE extension = 'base'",
        _ => unreachable!(),
    };
    let count: i64 = connection.query_row(sql, [], |row| row.get(0))?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

fn tag_counts(
    connection: &Connection,
    limit: Option<usize>,
) -> Result<Vec<NamedCount>, GraphQueryError> {
    let sql = match limit {
        Some(limit) => format!(
            "
            SELECT tags.tag_text, COUNT(DISTINCT tags.document_id) AS usage_count
            FROM tags
            JOIN documents ON documents.id = tags.document_id
            WHERE documents.extension = 'md'
            GROUP BY tags.tag_text
            ORDER BY usage_count DESC, tags.tag_text ASC
            LIMIT {limit}
            "
        ),
        None => "
            SELECT tags.tag_text, COUNT(DISTINCT tags.document_id) AS usage_count
            FROM tags
            JOIN documents ON documents.id = tags.document_id
            WHERE documents.extension = 'md'
            GROUP BY tags.tag_text
            ORDER BY usage_count DESC, tags.tag_text ASC
            "
        .to_string(),
    };
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok(NamedCount {
            name: row.get(0)?,
            count: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(GraphQueryError::from)
}

fn tag_counts_for_ids(
    connection: &Connection,
    allowed_ids: &HashSet<String>,
    limit: Option<usize>,
) -> Result<Vec<NamedCount>, GraphQueryError> {
    if allowed_ids.is_empty() {
        return Ok(Vec::new());
    }
    let limit_sql = limit.map_or_else(String::new, |limit| format!(" LIMIT {limit}"));
    let sql = format!(
        "
        SELECT tags.tag_text, COUNT(DISTINCT tags.document_id) AS usage_count
        FROM tags
        JOIN documents ON documents.id = tags.document_id
        WHERE documents.extension = 'md'
          AND tags.document_id IN (SELECT value FROM json_each(?1))
        GROUP BY tags.tag_text
        ORDER BY usage_count DESC, tags.tag_text ASC{limit_sql}
        "
    );
    let id_list = json_id_list(allowed_ids);
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([&id_list], |row| {
        Ok(NamedCount {
            name: row.get(0)?,
            count: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(GraphQueryError::from)
}

/// `ids` as one JSON array parameter, sorted for a stable statement input;
/// one id per placeholder exceeds the database's variable limit in large vaults.
fn json_id_list(ids: &HashSet<String>) -> String {
    let mut ids = ids.iter().collect::<Vec<_>>();
    ids.sort();
    serde_json::to_string(&ids).unwrap_or_default()
}

/// [`top_property_counts_for_ids`] over every note.
fn top_property_counts(connection: &Connection) -> Result<Vec<NamedCount>, GraphQueryError> {
    let mut statement = connection.prepare(
        "SELECT key, COUNT(*) AS total_usage
         FROM property_values
         WHERE document_id IN (SELECT id FROM documents WHERE extension = 'md')
         GROUP BY key
         ORDER BY total_usage DESC, key ASC
         LIMIT 10",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(NamedCount {
            name: row.get(0)?,
            count: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(GraphQueryError::from)
}

fn top_property_counts_for_ids(
    connection: &Connection,
    allowed_ids: &HashSet<String>,
) -> Result<Vec<NamedCount>, GraphQueryError> {
    if allowed_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = "
        SELECT key, COUNT(*) AS total_usage
        FROM property_values
        WHERE document_id IN (SELECT value FROM json_each(?1))
        GROUP BY key
        ORDER BY total_usage DESC, key ASC
        LIMIT 10
        ";
    let id_list = json_id_list(allowed_ids);
    let mut statement = connection.prepare(sql)?;
    let rows = statement.query_map([&id_list], |row| {
        Ok(NamedCount {
            name: row.get(0)?,
            count: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(usize::MAX),
        })
    })?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(GraphQueryError::from)
}

#[cfg(test)]
fn shortest_path(
    adjacency: &HashMap<String, Vec<String>>,
    start: &str,
    goal: &str,
) -> Option<Vec<String>> {
    if start == goal {
        return Some(vec![start.to_string()]);
    }

    let mut queue = VecDeque::from([start.to_string()]);
    let mut visited = HashSet::from([start.to_string()]);
    let mut predecessor = HashMap::<String, String>::new();
    while let Some(current) = queue.pop_front() {
        for neighbor in adjacency.get(&current).into_iter().flatten() {
            if !visited.insert(neighbor.clone()) {
                continue;
            }
            predecessor.insert(neighbor.clone(), current.clone());
            if neighbor == goal {
                let mut path = vec![goal.to_string()];
                let mut cursor = goal;
                while let Some(previous) = predecessor.get(cursor) {
                    path.push(previous.clone());
                    if previous == start {
                        break;
                    }
                    cursor = previous;
                }
                path.reverse();
                return Some(path);
            }
            queue.push_back(neighbor.clone());
        }
    }

    None
}

fn count_as_f64(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        resolve_permission_profile, scan_vault, PermissionGuard, ProfilePermissionGuard, ScanMode,
    };
    use std::path::Path;
    use tempfile::TempDir;

    #[test]
    #[allow(clippy::too_many_lines)] // One guard fixture covers scope, policy, ambiguity, and failure.
    fn guarded_resolution_preserves_tags_policy_and_visible_ambiguity() {
        struct Guard {
            profile: ProfilePermissionGuard,
            denied: std::cell::Cell<bool>,
            failed: std::cell::Cell<bool>,
            calls: std::cell::RefCell<Vec<String>>,
        }
        impl PermissionGuard for Guard {
            fn profile_name(&self) -> &'static str {
                "scoped"
            }
            fn grant(&self) -> &crate::permissions::PermissionGrant {
                self.profile.grant()
            }
            fn has_policy_hook(&self) -> bool {
                true
            }
            fn check_policy_decision(
                &self,
                action: &'static str,
                resource: Option<&str>,
            ) -> Result<(), PermissionError> {
                assert_eq!(action, "read");
                let path = resource.unwrap();
                self.calls.borrow_mut().push(path.into());
                if self.failed.get() {
                    return Err(PermissionError::PolicyHookFailed {
                        profile: "scoped".into(),
                        action,
                        resource: resource.map(str::to_string),
                        reason: "unavailable".into(),
                    });
                }
                if self.denied.get() && path == "Policy/Task.md" {
                    return Err(PermissionError::PathDenied {
                        profile: "scoped".into(),
                        action,
                        path: path.into(),
                    });
                }
                Ok(())
            }
        }
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        fs::write(paths.config_file(), "[permissions.profiles.scoped]\nread = { allow = [\"tag:visible\"], deny = [\"tag:secret\"] }\nwrite = { allow = [] }\n").unwrap();
        for (folder, tags) in [
            ("Hidden", "[]"),
            ("Denied", "[visible, secret]"),
            ("Policy", "[visible]"),
            ("Visible", "[visible]"),
        ] {
            fs::create_dir_all(temp.path().join(folder)).unwrap();
            fs::write(
                temp.path().join(folder).join("Task.md"),
                format!("---\ntags: {tags}\naliases: [Shared]\n---\nTask\n"),
            )
            .unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        let guard = Guard {
            profile: ProfilePermissionGuard::new(
                &paths,
                resolve_permission_profile(&paths, Some("scoped")).unwrap(),
            ),
            denied: std::cell::Cell::new(true),
            failed: std::cell::Cell::new(false),
            calls: std::cell::RefCell::default(),
        };
        // The policy decides each in-scope candidate; a path consults one note.
        for (identifier, consulted) in [
            ("Task", &["Policy/Task.md", "Visible/Task.md"][..]),
            ("task.md", &["Policy/Task.md", "Visible/Task.md"]),
            ("Shared", &["Policy/Task.md", "Visible/Task.md"]),
            ("visible/task", &["Visible/Task.md"]),
        ] {
            guard.calls.borrow_mut().clear();
            let resolved = resolve_note_reference_with_guard(&paths, identifier, &guard).unwrap();
            assert_eq!(resolved.path, "Visible/Task.md");
            assert_eq!(*guard.calls.borrow(), consulted, "{identifier}");
        }
        for identifier in ["Hidden/Task.md", "Denied/Task.md", "Policy/Task.md"] {
            assert!(matches!(
                resolve_note_reference_with_guard(&paths, identifier, &guard),
                Err(GraphQueryError::NoteNotFound { .. })
            ));
        }
        guard.denied.set(false);
        for identifier in ["Task", "Shared"] {
            let error = resolve_note_reference_with_guard(&paths, identifier, &guard).unwrap_err();
            let GraphQueryError::AmbiguousIdentifier { matches, .. } = error else {
                panic!("expected scoped ambiguity: {error}");
            };
            assert_eq!(matches, ["Policy/Task.md", "Visible/Task.md"]);
        }
        guard.failed.set(true);
        assert!(matches!(
            resolve_note_reference_with_guard(&paths, "Task", &guard),
            Err(GraphQueryError::Permission(
                PermissionError::PolicyHookFailed { .. }
            ))
        ));
    }

    /// Indexed resolution reads only candidate rows; it must answer exactly as
    /// resolving among every note does, including case variants, `.md` forms,
    /// ambiguity, ties, non-ASCII names, and scoped universes.
    #[test]
    fn indexed_note_resolution_equals_resolving_among_every_note() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        fs::write(
            paths.config_file(),
            "[permissions.profiles.scoped]\nread = { allow = [\"folder:Public/**\"] }\n",
        )
        .unwrap();
        let mut files = vec![
            ("Public/Alpha.md", "---\naliases: [Shared, ÉTÉ]\n---\n"),
            ("Hidden/Alpha.md", "---\naliases: [shared]\n---\n"),
            ("Public/Beta.md", "---\naliases: [Alpha]\n---\n"),
            ("Public/Gamma.md", "---\naliases: [Beta]\n---\n"),
            ("Public/Upper.MD", "upper\n"),
            ("Public/md.md", "md\n"),
            ("Public/Name.md.md", "double\n"),
            ("Public/été.md", "accent\n"),
            ("Public/Dotted.Name.md", "dotted\n"),
        ];
        // Case variants of one path need a case-sensitive filesystem.
        fs::create_dir_all(temp.path().join("Public")).unwrap();
        fs::write(temp.path().join("Public/case.md"), "lower\n").unwrap();
        if !temp.path().join("Public/CASE.md").exists() {
            files.push(("Public/CASE.md", "upper\n"));
        }
        for (path, contents) in &files {
            let target = temp.path().join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, contents).unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        let connection = open_existing_cache(&paths).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("scoped")).unwrap(),
        );
        let filter = guard.read_filter();
        let identifiers = [
            "Alpha",
            "alpha.md",
            "ALPHA",
            "Public/Alpha",
            "public/alpha.md",
            "Hidden/Alpha.md",
            "Shared",
            "SHARED",
            "Beta",
            "beta.md",
            "Gamma",
            "Upper",
            "upper.md",
            "Public/Upper",
            "public/upper.md",
            "md",
            "md.md",
            "Name",
            "name.md",
            "Name.md.md",
            "Public/Name.md",
            "été",
            "ÉTÉ",
            "Été",
            "été.md",
            "Dotted.Name",
            "dotted.name.md",
            "case",
            "CASE",
            "Public/case.md",
            "public/CASE.md",
            "missing",
            "",
            ".md",
        ];
        let outcome = |result: Result<NoteReference, GraphQueryError>| match result {
            Ok(reference) => format!("{} {:?}", reference.path, reference.matched_by),
            Err(error) => error.to_string(),
        };
        for identifier in identifiers {
            for scoped in [false, true] {
                let scope = scoped.then_some(&filter);
                let every_note = filtered_note_set(&connection, scope)
                    .unwrap()
                    .resolve(identifier)
                    .map(|note| NoteReference {
                        id: note.id,
                        path: note.path,
                        matched_by: note.matched_by,
                    });
                let indexed = resolve_note_reference_with_filter(&paths, identifier, scope);
                assert_eq!(
                    outcome(indexed),
                    outcome(every_note),
                    "{identifier:?} scoped={scoped}"
                );
            }
            let guarded = resolve_note_reference_with_guard(&paths, identifier, &guard);
            let filtered = resolve_note_reference_with_filter(&paths, identifier, Some(&filter));
            assert_eq!(outcome(guarded), outcome(filtered), "{identifier:?} guard");
        }
        // The lookups read candidate rows through the case-insensitive indexes.
        let plan = connection
            .prepare("EXPLAIN QUERY PLAN SELECT id FROM documents WHERE path = ?1 COLLATE NOCASE")
            .unwrap()
            .query_map(["x"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join(" ");
        assert!(plan.contains("idx_documents_path_nocase"), "{plan}");
    }

    #[test]
    fn note_resolution_starts_from_its_candidates_not_every_note() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        fs::write(
            paths.config_file(),
            "[permissions.profiles.scoped]\nread = { allow = [\"folder:Public/**\"] }\n",
        )
        .unwrap();
        fs::create_dir_all(temp.path().join("Public")).unwrap();
        for index in 0..50 {
            fs::write(temp.path().join(format!("Public/Note{index}.md")), "Note\n").unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        // No `ANALYZE` statistics, as in a vault's cache: SQLite's default
        // estimates are what led it to walk the extension index.
        let connection = open_existing_cache(&paths).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            crate::resolve_permission_profile(&paths, Some("scoped")).unwrap(),
        );
        let scoped = guard
            .read_filter()
            .document_scope_sql("_resolve_permission");
        assert!(!scoped.clause.is_empty(), "the scope restricts reads");
        for (cte, clause, params) in [
            (String::new(), String::new(), Vec::new()),
            (scoped.cte, scoped.clause, scoped.params),
        ] {
            let sql = format!(
                "EXPLAIN QUERY PLAN {}",
                resolution_candidate_sql(&cte, &clause, false)
            );
            let mut values = params.into_iter().map(Some).collect::<Vec<_>>();
            values.extend(std::iter::repeat_n(Some("note1".to_string()), 5));
            let plan = connection
                .prepare(&sql)
                .unwrap()
                .query_map(params_from_iter(values.iter()), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join(" | ");
            // The outer loop reads the candidates by ID; a scope may still
            // compute its allowed set in a subquery of its own.
            assert!(
                plan.starts_with(
                    "SEARCH documents USING INDEX sqlite_autoindex_documents_1 (id=?)"
                ),
                "{plan}"
            );
        }
        assert_eq!(
            resolve_note_reference(&paths, "Note1").unwrap().path,
            "Public/Note1.md"
        );
    }

    #[test]
    fn scoped_note_resolution_excludes_hidden_filename_and_alias_candidates() {
        let temp = TempDir::new().unwrap();
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).unwrap();
        fs::write(
            paths.config_file(),
            "[permissions.profiles.scoped]\nread = { allow = [\"folder:Public/**\"] }\n",
        )
        .unwrap();
        for folder in ["Public", "Hidden"] {
            fs::create_dir_all(temp.path().join(folder)).unwrap();
            fs::write(
                temp.path().join(folder).join("Task.md"),
                "---\naliases: [Shared]\n---\nTask\n",
            )
            .unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("scoped")).unwrap(),
        );
        for identifier in ["Task", "Shared"] {
            assert!(matches!(
                resolve_note_reference(&paths, identifier),
                Err(GraphQueryError::AmbiguousIdentifier { .. })
            ));
            let resolved =
                resolve_note_reference_with_filter(&paths, identifier, Some(&guard.read_filter()))
                    .unwrap();
            assert_eq!(resolved.path, "Public/Task.md");
        }
        assert!(matches!(
            resolve_note_reference_with_filter(
                &paths,
                "Hidden/Task.md",
                Some(&guard.read_filter())
            ),
            Err(GraphQueryError::NoteNotFound { .. })
        ));
    }

    #[test]
    fn streamed_confidence_equals_the_analytics_breakdown() {
        let temp = TempDir::new().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).expect("config dir");
        fs::write(temp.path().join("A.md"), "[[B]] [[B]] [[B]] [[C]]\n").unwrap();
        fs::write(temp.path().join("B.md"), "[[A]] [[C]] [[C]]\n").unwrap();
        fs::write(temp.path().join("C.md"), "[[A]]\n").unwrap();
        fs::write(temp.path().join("D.md"), "[[missing]] [[A]]\n").unwrap();
        scan_vault(&paths, ScanMode::Full).expect("scan");
        // Give the links of one pair conflicting confidences in order, so
        // the pair rule decides; and mark another pair inferred.
        let connection = Connection::open(paths.cache_db()).unwrap();
        connection
            .execute_batch(
                "UPDATE links SET confidence = 'AMBIGUOUS', confidence_score = 0.4
                 WHERE id = (SELECT links.id FROM links JOIN documents ON documents.id = links.source_document_id
                             WHERE documents.path = 'A.md' ORDER BY links.byte_offset LIMIT 1);
                 UPDATE links SET confidence = 'INFERRED', confidence_score = 0.9
                 WHERE id = (SELECT links.id FROM links JOIN documents ON documents.id = links.source_document_id
                             WHERE documents.path = 'A.md' ORDER BY links.byte_offset LIMIT 1 OFFSET 2);
                 UPDATE links SET confidence = 'INFERRED', confidence_score = 0.5
                 WHERE source_document_id = (SELECT id FROM documents WHERE path = 'B.md');",
            )
            .unwrap();
        drop(connection);
        let streamed = query_graph_confidence(&paths).unwrap();
        assert_eq!(streamed, query_graph_analytics(&paths).unwrap().confidence);
        assert!(
            streamed.inferred > 0 && streamed.extracted > 0,
            "{streamed:?}"
        );
    }

    /// The indexed confidence query counts exactly the links the former
    /// whole-table condition did, self-links once, without scanning `links`.
    #[test]
    fn note_link_confidence_reads_indexed_links_and_counts_them_like_a_scan() {
        let temp = TempDir::new().expect("temp dir");
        let vault_root = temp.path().join("vault");
        copy_fixture_vault("ambiguous-links", &vault_root);
        fs::write(vault_root.join("Self.md"), "[[Self]] [[Self]] [[Root]]\n").expect("self note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan");
        let connection = open_existing_cache(&paths).expect("cache");
        let note_paths = connection
            .prepare("SELECT path FROM documents WHERE extension = 'md'")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut scan = connection
            .prepare(
                "SELECT links.confidence, COUNT(*) FROM links
                 JOIN documents AS source ON source.id = links.source_document_id
                 LEFT JOIN documents AS target ON target.id = links.resolved_target_id
                 WHERE source.path = ?1 OR target.path = ?1 GROUP BY links.confidence",
            )
            .unwrap();
        let mut counted = 0;
        for path in &note_paths {
            let mut expected = GraphConfidenceBreakdown::default();
            for row in scan
                .query_map([path], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?))
                })
                .unwrap()
            {
                let (label, count) = row.unwrap();
                match label.as_str() {
                    "EXTRACTED" => expected.extracted += count,
                    "INFERRED" => expected.inferred += count,
                    _ => expected.ambiguous += count,
                }
            }
            counted += expected.extracted + expected.inferred + expected.ambiguous;
            let indexed = query_note_link_confidence_with_filter(&paths, path, None).unwrap();
            assert_eq!(indexed, expected, "{path}");
        }
        let self_note = query_note_link_confidence_with_filter(&paths, "Self.md", None).unwrap();
        assert_eq!(
            self_note.extracted + self_note.inferred + self_note.ambiguous,
            3
        );
        assert!(counted > 0, "the fixture must have links");
        let plan = connection
            .prepare(
                "EXPLAIN QUERY PLAN SELECT links.id FROM links
                 JOIN documents AS note ON note.id = links.resolved_target_id WHERE note.path = ?1",
            )
            .unwrap()
            .query_map(["Root.md"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join(" ");
        assert!(!plan.contains("SCAN links"), "{plan}");
    }

    #[test]
    fn note_link_confidence_excludes_unreadable_backlink_sources() {
        let temp = TempDir::new().expect("temp dir");
        let paths = VaultPaths::new(temp.path());
        fs::create_dir_all(paths.vulcan_dir()).expect("config dir");
        fs::write(
            paths.config_file(),
            "[permissions.profiles.public]\nread = { allow = [\"note:Target.md\", \"note:Public.md\"] }\n",
        )
        .expect("config");
        fs::write(temp.path().join("Target.md"), "# Target\n[[Public]]\n").expect("target note");
        fs::write(temp.path().join("Public.md"), "[[Target]]\n").expect("public note");
        fs::write(temp.path().join("Private.md"), "[[Target]]\n").expect("private note");
        scan_vault(&paths, ScanMode::Full).expect("scan");

        let all = query_note_link_confidence_with_filter(&paths, "Target.md", None)
            .expect("unfiltered confidence");
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("public")).expect("public profile"),
        );
        let filtered =
            query_note_link_confidence_with_filter(&paths, "Target.md", Some(&guard.read_filter()))
                .expect("filtered confidence");
        let total = |counts: GraphConfidenceBreakdown| {
            counts.extracted + counts.inferred + counts.ambiguous
        };
        assert_eq!(total(all), 3);
        assert_eq!(total(filtered), 2);
        assert!(query_note_link_confidence_with_filter(
            &paths,
            "Private.md",
            Some(&guard.read_filter())
        )
        .is_err());
    }

    #[test]
    fn query_links_resolves_path_filename_and_alias() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let by_path = query_links(&paths, "Home.md").expect("path query should succeed");
        let by_filename = query_links(&paths, "Bob").expect("filename query should succeed");
        let by_alias = query_links(&paths, "Start").expect("alias query should succeed");

        assert_eq!(by_path.note_path, "Home.md");
        assert_eq!(by_path.matched_by, NoteMatchKind::Path);
        assert_eq!(by_filename.note_path, "People/Bob.md");
        assert_eq!(by_filename.matched_by, NoteMatchKind::Filename);
        assert_eq!(by_alias.note_path, "Home.md");
        assert_eq!(by_alias.matched_by, NoteMatchKind::Alias);
        assert_eq!(by_alias.links.len(), 2);
        assert_eq!(
            by_alias
                .links
                .iter()
                .map(|link| link.resolved_target_path.clone())
                .collect::<Vec<_>>(),
            vec![
                Some("Projects/Alpha.md".to_string()),
                Some("People/Bob.md".to_string())
            ]
        );
    }

    #[test]
    fn query_backlinks_returns_sources_with_context() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = query_backlinks(&paths, "Projects/Alpha").expect("query should succeed");

        assert_eq!(report.note_path, "Projects/Alpha.md");
        assert_eq!(
            report
                .backlinks
                .iter()
                .map(|link| (
                    link.source_path.clone(),
                    link.context.as_ref().map(|context| context.line)
                ))
                .collect::<Vec<_>>(),
            vec![
                ("Home.md".to_string(), Some(10)),
                ("People/Bob.md".to_string(), Some(8))
            ]
        );
    }

    #[test]
    fn canvases_are_backlinks_and_graph_nodes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = query_backlinks(&paths, "Projects/Alpha").expect("query should succeed");
        assert_eq!(report.backlinks.len(), 1);
        let backlink = &report.backlinks[0];
        assert_eq!(backlink.source_path, "Boards/Plan.canvas");
        assert_eq!(backlink.link_kind, "canvas_file_ref");
        assert_eq!(backlink.raw_text, "Projects/Alpha.md#Goals");
        let context = backlink.context.as_ref().expect("context");
        assert_eq!(
            (context.line, context.text.as_str()),
            (5, "Plan.canvas: informs")
        );
        let beta = query_backlinks(&paths, "Projects/Beta").expect("query should succeed");
        assert_eq!(
            beta.backlinks[0].context.as_ref().map(|c| c.text.as_str()),
            Some("Plan.canvas")
        );

        let analytics = query_graph_analytics(&paths).expect("analytics should succeed");
        assert_eq!(analytics.canvas_count, 2);
        // Home, Alpha, Beta, and the two canvases.
        assert_eq!(analytics.note_count, 5);
        // The backdrop image is the only attachment.
        assert_eq!(analytics.attachment_count, 1);
        // Home links the canvas, which links Alpha and Beta.
        assert_eq!(analytics.resolved_note_links, 3);
        let hubs = query_graph_hubs(&paths).expect("hubs should succeed");
        assert_eq!(hubs.notes[0].document_path, "Boards/Plan.canvas");
        // The note listing leaves canvases out; they have their own.
        let listed = list_note_identities(&paths).expect("notes should list");
        assert!(
            listed.iter().all(|note| !note.path.ends_with(".canvas")),
            "{listed:?}"
        );
        assert_eq!(listed.len(), 3);
        let path = query_graph_path(&paths, "Home", "Projects/Beta").expect("path");
        assert_eq!(
            path.path,
            vec![
                "Home.md".to_string(),
                "Boards/Plan.canvas".to_string(),
                "Projects/Beta.md".to_string()
            ]
        );
    }

    #[test]
    fn link_queries_and_paths_name_canvases_by_path_or_file_name() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        // A note sharing the canvas's bare name keeps that name.
        std::fs::write(vault_root.join("Plan.md"), "# Plan\n").unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        for identifier in ["Boards/Plan.canvas", "plan.canvas"] {
            let links = query_links(&paths, identifier).expect("canvas links");
            assert_eq!(links.note_path, "Boards/Plan.canvas");
            assert_eq!(links.links.len(), 4);
        }
        let backlinks = query_backlinks(&paths, "Plan.canvas").expect("canvas backlinks");
        assert_eq!(backlinks.backlinks[0].source_path, "Home.md");
        assert_eq!(
            resolve_graph_node_reference(&paths, "Plan").unwrap().path,
            "Plan.md"
        );
        assert!(resolve_note_reference(&paths, "Plan.canvas").is_err());
        let path = query_graph_path(&paths, "Plan.canvas", "Projects/Alpha").expect("path");
        assert_eq!(
            path.path,
            vec![
                "Boards/Plan.canvas".to_string(),
                "Projects/Alpha.md".to_string()
            ]
        );
        assert_eq!(
            query_graph_path(&paths, "Plan", "Projects/Alpha")
                .expect("path")
                .from_path,
            "Plan.md"
        );
    }

    #[test]
    fn links_in_canvas_text_nodes_are_backlinks_with_their_line_as_context() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("canvas", &vault_root);
        std::fs::write(
            vault_root.join("Boards/Links.canvas"),
            concat!(
                "{\"nodes\":[{\"id\":\"t\",\"type\":\"text\",",
                "\"text\":\"# Notes\\nBeta \\\"next\\\": [[Beta]]\\nmore\",",
                "\"x\":0,\"y\":0,\"width\":1,\"height\":1}],\"edges\":[]}"
            ),
        )
        .unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let beta = query_backlinks(&paths, "Projects/Beta").expect("query should succeed");
        let texts = beta
            .backlinks
            .iter()
            .map(|backlink| {
                (
                    backlink.source_path.as_str(),
                    backlink.link_kind.as_str(),
                    backlink.context.as_ref().map(|c| c.text.as_str()),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            texts,
            [
                (
                    "Boards/Links.canvas",
                    "wikilink",
                    Some("Links.canvas: Beta \"next\": [[Beta]]")
                ),
                ("Boards/Plan.canvas", "canvas_file_ref", Some("Plan.canvas")),
            ]
        );
    }

    #[test]
    fn excalidraw_drawings_are_backlinks_and_graph_nodes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("excalidraw", &vault_root);
        std::fs::write(
            vault_root.join("Board.md"),
            "# Board\n\nSee [[Drawings/Sketch.excalidraw]].\n",
        )
        .expect("note should be written");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let report = query_backlinks(&paths, "Projects/Beta").expect("query should succeed");
        let sketch = report
            .backlinks
            .iter()
            .find(|backlink| backlink.source_path == "Drawings/Sketch.excalidraw")
            .expect("the drawing should link Beta");
        assert_eq!(sketch.raw_text, "[[Beta]]");
        assert_eq!(
            sketch.context.as_ref().map(|c| c.text.as_str()),
            Some("Sketch.excalidraw")
        );

        let analytics = query_graph_analytics(&paths).expect("analytics should succeed");
        // Sketch and Broken; the .excalidraw.md drawings are notes.
        assert_eq!(analytics.excalidraw_count, 2);
        assert_eq!(analytics.canvas_count, 0);
        // Board, Home, Alpha, Beta, the two drawing notes and the two drawings.
        assert_eq!(analytics.note_count, 8);
        // The backdrop image is the only attachment.
        assert_eq!(analytics.attachment_count, 1);

        let listed = list_note_identities(&paths).expect("notes should list");
        assert!(
            listed
                .iter()
                .all(|note| !note.path.ends_with(".excalidraw")),
            "{listed:?}"
        );
        assert_eq!(listed.len(), 6);

        let path = query_graph_path(&paths, "Board", "Projects/Beta").expect("path");
        assert_eq!(
            path.path,
            vec![
                "Board.md".to_string(),
                "Drawings/Sketch.excalidraw".to_string(),
                "Projects/Beta.md".to_string()
            ]
        );
    }

    #[test]
    fn ambiguous_identifiers_are_reported() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("ambiguous-links", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let error = query_links(&paths, "Topic").expect_err("query should fail");

        match error {
            GraphQueryError::AmbiguousIdentifier { matches, .. } => assert_eq!(
                matches,
                vec![
                    "Archive/Topic.md".to_string(),
                    "Projects/Topic.md".to_string()
                ]
            ),
            other => panic!("expected ambiguous identifier error, got {other:?}"),
        }
    }

    /// Stage timings of the whole-graph reports on an existing vault:
    /// `VULCAN_GRAPH_BENCH_VAULT=<vault> cargo test --release -p vulcan-core
    /// --lib graph_report_stage_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "diagnostic benchmark over a caller-supplied vault"]
    fn graph_report_stage_benchmark() {
        let vault = std::env::var("VULCAN_GRAPH_BENCH_VAULT").expect("VULCAN_GRAPH_BENCH_VAULT");
        let paths = VaultPaths::new(vault);
        let connection = open_existing_cache(&paths).unwrap();
        let mut clock = std::time::Instant::now();
        let mut lap = |stage: &str| {
            println!("{stage}: {} ms", clock.elapsed().as_millis());
            clock = std::time::Instant::now();
        };
        let notes = load_indexed_notes(&connection).unwrap();
        lap("load notes");
        let adjacency = GraphAdjacency::load_for(&connection, &notes).unwrap();
        lap("load adjacency");
        let orphans = notes
            .notes
            .iter()
            .filter(|note| adjacency.is_orphan(&note.id))
            .count();
        let confidence = adjacency.confidence_breakdown();
        lap("orphans and confidence");
        let tags = tag_counts(&connection, Some(10)).unwrap();
        lap("top tags");
        let properties = top_property_counts(&connection).unwrap();
        lap("top properties");
        let hubs = build_graph_hubs_report(&notes, &adjacency);
        lap("hubs report");
        let first = &notes.notes[0].path;
        let last = &notes.notes[notes.notes.len() - 1].path;
        let path = build_graph_path_report(&notes, &adjacency, first, last);
        lap("path report");
        println!(
            "{} notes, {orphans} orphans, {confidence:?}, {} tags, {} properties, {} hubs, path ok {}",
            notes.notes.len(),
            tags.len(),
            properties.len(),
            hubs.notes.len(),
            path.is_ok()
        );
    }

    /// Resolved note-to-note links in path order, then by position: every link
    /// between one pair of notes is contiguous.
    const NOTE_EDGES_SQL: &str = "
        SELECT source.id, target.id, links.confidence, links.confidence_score
        FROM links
        JOIN documents AS source ON source.id = links.source_document_id
        JOIN documents AS target ON target.id = links.resolved_target_id
        WHERE source.extension = 'md' AND target.extension = 'md'
        ORDER BY source.path, target.path, links.byte_offset
    ";

    /// The former adjacency, with owned ids: the reference the compact one
    /// must describe.
    #[derive(Debug, PartialEq)]
    struct ReferenceAdjacency {
        edges: Vec<(String, String)>,
        counts: HashMap<String, (usize, usize)>,
        confidence: HashMap<(String, String), (LinkConfidence, f64)>,
    }

    impl GraphAdjacency {
        fn as_reference(&self) -> ReferenceAdjacency {
            let mut reference = ReferenceAdjacency {
                edges: Vec::new(),
                counts: HashMap::new(),
                confidence: HashMap::new(),
            };
            for ((source, target), &confidence) in self.edge_ids().zip(&self.edge_confidence) {
                reference
                    .counts
                    .entry(source.to_string())
                    .or_insert((0, 0))
                    .1 += 1;
                reference
                    .counts
                    .entry(target.to_string())
                    .or_insert((0, 0))
                    .0 += 1;
                reference
                    .confidence
                    .insert((source.to_string(), target.to_string()), confidence);
                reference
                    .edges
                    .push((source.to_string(), target.to_string()));
            }
            reference
        }
    }

    // The former loader, joined and sorted by path in SQL, then filtered to
    // the universe: the reference `GraphAdjacency::load_for` must equal.
    fn reference_load(connection: &Connection) -> ReferenceAdjacency {
        let mut edges = Vec::new();
        let mut counts = HashMap::<String, (usize, usize)>::new();
        let mut statement = connection.prepare(NOTE_EDGES_SQL).unwrap();
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    LinkConfidence::from_db(&row.get::<_, String>(2)?),
                    row.get::<_, f64>(3)?,
                ))
            })
            .unwrap();
        let mut confidence = HashMap::new();
        for row in rows {
            let (source_id, target_id, edge_confidence, confidence_score) = row.unwrap();
            counts.entry(source_id.clone()).or_insert((0, 0)).1 += 1;
            counts.entry(target_id.clone()).or_insert((0, 0)).0 += 1;
            confidence
                .entry((source_id.clone(), target_id.clone()))
                .and_modify(|existing: &mut (LinkConfidence, f64)| {
                    prefer_edge_confidence(existing, (edge_confidence, confidence_score));
                })
                .or_insert((edge_confidence, confidence_score));
            edges.push((source_id, target_id));
        }

        ReferenceAdjacency {
            edges,
            counts,
            confidence,
        }
    }

    fn reference_filter(
        adjacency: ReferenceAdjacency,
        allowed_ids: &HashSet<String>,
    ) -> ReferenceAdjacency {
        let mut edges = Vec::new();
        let mut counts = HashMap::<String, (usize, usize)>::new();
        let mut confidence = HashMap::new();
        for (source_id, target_id) in adjacency.edges {
            if !(allowed_ids.contains(&source_id) && allowed_ids.contains(&target_id)) {
                continue;
            }
            counts.entry(source_id.clone()).or_insert((0, 0)).1 += 1;
            counts.entry(target_id.clone()).or_insert((0, 0)).0 += 1;
            if let Some(edge_confidence) = adjacency
                .confidence
                .get(&(source_id.clone(), target_id.clone()))
                .copied()
            {
                confidence.insert((source_id.clone(), target_id.clone()), edge_confidence);
            }
            edges.push((source_id, target_id));
        }
        ReferenceAdjacency {
            edges,
            counts,
            confidence,
        }
    }

    #[test]
    fn unscoped_tag_and_property_counts_equal_counting_every_note_id() {
        let temp = TempDir::new().unwrap();
        let vault_root = temp.path().join("vault");
        copy_fixture_vault("mixed-properties", &vault_root);
        fs::write(vault_root.join("data.base"), "views: []\n").unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let connection = open_existing_cache(&paths).unwrap();
        let every_id = allowed_note_ids(&filtered_note_set(&connection, None).unwrap());
        let properties = top_property_counts(&connection).unwrap();
        assert!(!properties.is_empty());
        assert_eq!(
            properties,
            top_property_counts_for_ids(&connection, &every_id).unwrap()
        );
        assert_eq!(
            tag_counts(&connection, Some(10)).unwrap(),
            tag_counts_for_ids(&connection, &every_id, Some(10)).unwrap()
        );
    }

    #[test]
    fn indexed_adjacency_equals_the_joined_path_ordered_load() {
        let temp = TempDir::new().unwrap();
        let vault_root = temp.path().join("vault");
        copy_fixture_vault("ambiguous-links", &vault_root);
        fs::write(
            vault_root.join("Self.md"),
            "[[Self]] [[Root]] [[Root]] ![[pic.png]]\n",
        )
        .unwrap();
        fs::write(vault_root.join("pic.png"), [0_u8; 4]).unwrap();
        fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[permissions.profiles.scoped]\nread = { allow = [\"folder:Projects/**\", \"note:Self.md\", \"note:Root.md\"] }\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let connection = open_existing_cache(&paths).unwrap();
        // Mixed confidence within one pair exercises the ordered fold.
        connection
            .execute_batch(
                "UPDATE links SET confidence = 'AMBIGUOUS', confidence_score = 0.2
                 WHERE id IN (SELECT links.id FROM links JOIN documents AS s
                              ON s.id = links.source_document_id
                              WHERE s.path = 'Self.md' ORDER BY byte_offset LIMIT 2);",
            )
            .unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("scoped")).unwrap(),
        );
        let filter = guard.read_filter();
        for scope in [None, Some(&filter)] {
            let notes = filtered_note_set(&connection, scope).unwrap();
            let expected = reference_filter(reference_load(&connection), &allowed_note_ids(&notes));
            let indexed = GraphAdjacency::load_for(&connection, &notes).unwrap();
            assert!(!expected.edges.is_empty());
            assert_eq!(
                indexed.as_reference(),
                expected,
                "scoped={}",
                scope.is_some()
            );
            // Paths by note index explore targets as the directed map did.
            for from in &notes.notes {
                for to in &notes.notes {
                    assert_eq!(
                        indexed.shortest_path_ids(&from.id, &to.id),
                        shortest_path(&indexed.directed(), &from.id, &to.id),
                        "{} -> {}",
                        from.path,
                        to.path
                    );
                }
            }
            // A restriction to a subset equals loading the subset.
            let subset = IndexedNoteSet::build(notes.notes.iter().skip(1).cloned().collect());
            assert_eq!(
                indexed.restricted_to(&subset).as_reference(),
                GraphAdjacency::load_for(&connection, &subset)
                    .unwrap()
                    .as_reference()
            );
        }
    }

    #[test]
    fn hub_confidence_breakdowns_match_a_per_note_count_over_every_edge() {
        let note = |id: &str| IndexedNote {
            id: id.to_string(),
            path: format!("{id}.md"),
            filename: id.to_string(),
            aliases: Vec::new(),
        };
        let notes = ["a", "b", "c", "lonely"].map(note);
        let set = IndexedNoteSet::build(notes.to_vec());
        let extracted = (LinkConfidence::Extracted, 1.0);
        let adjacency = GraphAdjacency::from_sorted_links(
            &set,
            note_index(&set),
            [
                (0, 1, extracted.0, extracted.1),
                (0, 1, extracted.0, extracted.1),
                (0, 2, LinkConfidence::Inferred, 0.5),
                (1, 0, LinkConfidence::Ambiguous, 0.2),
                (2, 2, extracted.0, extracted.1),
            ]
            .into_iter(),
        );
        for score in adjacency.hubs(&notes, 0) {
            let id = score.document_path.trim_end_matches(".md");
            // Every edge touching the note, a self-link once.
            let mut expected = GraphConfidenceBreakdown::default();
            for (source, target) in adjacency.edge_ids() {
                if source == id || target == id {
                    expected.add(adjacency.edge_confidence(source, target).0);
                }
            }
            assert_eq!(score.confidence, expected, "{id}");
        }
        let a = &adjacency.hubs(&notes, 0)[0];
        assert_eq!(
            (
                a.confidence.extracted,
                a.confidence.inferred,
                a.confidence.ambiguous
            ),
            (2, 1, 1)
        );
    }

    #[test]
    fn graph_analysis_reports_paths_hubs_components_and_stats() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let path_report =
            query_graph_path(&paths, "Bob", "Home").expect("path query should succeed");
        assert_eq!(
            path_report.path,
            vec![
                "People/Bob.md".to_string(),
                "Projects/Alpha.md".to_string(),
                "Home.md".to_string()
            ]
        );
        assert_eq!(path_report.hops.len(), 2);
        assert_eq!(path_report.hops[0].confidence, LinkConfidence::Extracted);

        let hubs = query_graph_hubs(&paths).expect("hub query should succeed");
        assert_eq!(hubs.notes[0].document_path, "Projects/Alpha.md");
        assert_eq!(hubs.notes[0].total, 4);
        assert_eq!(hubs.notes[0].confidence.extracted, 4);

        let moc = query_graph_moc_candidates(&paths).expect("moc query should succeed");
        assert_eq!(moc.notes[0].document_path, "Home.md");
        assert!(moc.notes[0]
            .reasons
            .iter()
            .any(|reason| reason.contains("index note")));

        let dead_ends = query_graph_dead_ends(&paths).expect("dead-end query should succeed");
        assert!(dead_ends.notes.is_empty());

        let components = query_graph_components(&paths).expect("component query should succeed");
        assert_eq!(components.components.len(), 1);
        assert_eq!(components.components[0].size, 3);

        let analytics = query_graph_analytics(&paths).expect("analytics query should succeed");
        assert_eq!(analytics.note_count, 3);
        assert_eq!(analytics.attachment_count, 0);
        assert_eq!(analytics.base_count, 0);
        assert_eq!(analytics.resolved_note_links, 5);
        assert_eq!(analytics.confidence.extracted, 5);
        assert_eq!(analytics.orphan_notes, 0);
        assert!(analytics
            .top_properties
            .iter()
            .any(|property| property.name == "status"));
    }

    #[test]
    fn graph_communities_split_dense_topics_and_persist_clusters() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        fs::write(
            vault_root.join("A1.md"),
            "---\ntags: [alpha]\n---\n# A1\n[[A2]] [[A3]] [[B1]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("A2.md"),
            "---\ntags: [alpha]\n---\n# A2\n[[A1]] [[A3]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("A3.md"),
            "---\ntags: [alpha]\n---\n# A3\n[[A1]] [[A2]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("B1.md"),
            "---\ntags: [beta]\n---\n# B1\n[[B2]] [[B3]] [[A1]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("B2.md"),
            "---\ntags: [beta]\n---\n# B2\n[[B1]] [[B3]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("B3.md"),
            "---\ntags: [beta]\n---\n# B3\n[[B1]] [[B2]]\n",
        )
        .expect("write note");
        fs::write(
            vault_root.join("Orphan.md"),
            "---\ntags: [alpha]\n---\n# Orphan\n",
        )
        .expect("write note");
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let report = query_graph_communities(&paths, true).expect("communities should compute");

        assert_eq!(report.communities.len(), 2);
        assert!(report
            .communities
            .iter()
            .any(|community| community.label == "alpha"));
        assert!(report
            .communities
            .iter()
            .any(|community| community.label == "beta"));
        assert!(report
            .orphans
            .iter()
            .any(|orphan| orphan.document_path == "Orphan.md" && orphan.tag_overlap > 0.0));
        assert!(report
            .bridges
            .iter()
            .any(|bridge| bridge.document_path == "A1.md"));

        let connection = Connection::open(paths.cache_db()).expect("cache should open");
        let persisted: i64 = connection
            .query_row("SELECT COUNT(*) FROM graph_clusters", [], |row| row.get(0))
            .expect("cluster count should query");
        assert_eq!(persisted, 7);
    }

    #[test]
    fn graph_communities_handle_empty_single_and_disconnected_graphs() {
        let empty = IndexedNoteSet::build(Vec::new());
        let empty_adjacency = GraphAdjacency::default();
        assert!(detect_graph_communities(&empty, &empty_adjacency).is_empty());

        let single = IndexedNoteSet::build(vec![IndexedNote {
            id: "single".to_string(),
            path: "Single.md".to_string(),
            filename: "Single".to_string(),
            aliases: Vec::new(),
        }]);
        let single_assignments = detect_graph_communities(&single, &GraphAdjacency::default());
        assert_eq!(single_assignments.get("single"), Some(&1));

        let disconnected = IndexedNoteSet::build(vec![
            IndexedNote {
                id: "a".to_string(),
                path: "A.md".to_string(),
                filename: "A".to_string(),
                aliases: Vec::new(),
            },
            IndexedNote {
                id: "b".to_string(),
                path: "B.md".to_string(),
                filename: "B".to_string(),
                aliases: Vec::new(),
            },
            IndexedNote {
                id: "c".to_string(),
                path: "C.md".to_string(),
                filename: "C".to_string(),
                aliases: Vec::new(),
            },
        ]);
        let disconnected_assignments =
            detect_graph_communities(&disconnected, &GraphAdjacency::default());
        assert_eq!(
            disconnected_assignments
                .values()
                .copied()
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
    }

    #[test]
    #[ignore = "benchmark-style regression test; run manually with --ignored --nocapture"]
    fn graph_communities_benchmark_large_synthetic_graph() {
        let notes = (0..500)
            .map(|index| IndexedNote {
                id: format!("n{index}"),
                path: format!("N{index}.md"),
                filename: format!("N{index}"),
                aliases: Vec::new(),
            })
            .collect::<Vec<_>>();
        let note_set = IndexedNoteSet::build(notes);
        let mut links = Vec::new();
        for community in 0..10u32 {
            let base = community * 50;
            for offset in 0..50 {
                for step in 1..=4 {
                    links.push((
                        base + offset,
                        base + ((offset + step) % 50),
                        LinkConfidence::Extracted,
                        1.0,
                    ));
                }
            }
        }
        links.sort_by_key(|&(source, target, ..)| (source, target));
        let adjacency =
            GraphAdjacency::from_sorted_links(&note_set, note_index(&note_set), links.into_iter());
        let started = std::time::Instant::now();
        let assignments = detect_graph_communities(&note_set, &adjacency);
        let elapsed = started.elapsed();
        assert_eq!(assignments.len(), 500);
        assert!(
            elapsed.as_millis() < 500,
            "community detection took {elapsed:?}"
        );
    }

    #[test]
    fn list_note_identities_includes_paths_and_aliases() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let identities = list_note_identities(&paths).expect("listing identities should succeed");

        assert_eq!(identities.len(), 3);
        assert!(identities.iter().any(|identity| {
            identity.path == "Home.md"
                && identity.filename == "Home"
                && identity.aliases == vec!["Start".to_string()]
        }));
    }

    #[test]
    fn list_tags_returns_distinct_tag_counts() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let tags = list_tags(&paths).expect("tag listing should succeed");

        assert_eq!(
            tags,
            vec![
                NamedCount {
                    name: "dashboard".to_string(),
                    count: 1,
                },
                NamedCount {
                    name: "index".to_string(),
                    count: 1,
                },
                NamedCount {
                    name: "people/team".to_string(),
                    count: 1,
                },
                NamedCount {
                    name: "project".to_string(),
                    count: 1,
                },
                NamedCount {
                    name: "work".to_string(),
                    count: 1,
                },
            ]
        );
    }

    #[test]
    fn list_tagged_note_identities_resolves_inline_and_frontmatter_tags() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);

        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let dashboard = list_tagged_note_identities(&paths, "dashboard")
            .expect("dashboard tag listing should succeed");
        let people_team = list_tagged_note_identities(&paths, "people/team")
            .expect("people/team tag listing should succeed");

        assert_eq!(
            dashboard,
            vec![NoteIdentity {
                path: "Home.md".to_string(),
                filename: "Home".to_string(),
                aliases: vec!["Start".to_string()],
            }]
        );
        assert_eq!(
            people_team,
            vec![NoteIdentity {
                path: "People/Bob.md".to_string(),
                filename: "Bob".to_string(),
                aliases: vec!["Robert".to_string()],
            }]
        );
    }

    fn copy_fixture_vault(name: &str, destination: &Path) {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);

        copy_dir_recursive(&source, destination);
        std::fs::create_dir_all(destination.join(".vulcan"))
            .expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &Path, destination: &Path) {
        std::fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in std::fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
            let target = destination.join(entry.file_name());

            if file_type.is_dir() {
                copy_dir_recursive(&entry.path(), &target);
            } else if file_type.is_file() {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).expect("parent directory should exist");
                }
                std::fs::copy(entry.path(), target).expect("file should be copied");
            }
        }
    }
}
