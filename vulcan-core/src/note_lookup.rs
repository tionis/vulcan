//! The notes an expression can reach by link (QRY.3,
//! `docs/specs/query-architecture.md` §4.2).
//!
//! Evaluation resolves links by path, basename, and alias over stored
//! fields, and reads a linked note's file object (tags, links, inlinks,
//! tasks, lists) only when an expression dereferences it. The eager map
//! implements [`NoteLookup`] with every note hydrated; [`LazyNoteLookup`]
//! hydrates dereferenced notes on demand.

use crate::properties::{NoteRecord, PropertyError};
use std::borrow::Cow;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, OnceLock};

/// Link-reachable notes for expression evaluation.
pub trait NoteLookup {
    /// A note by lookup key (unique basename, or `/path` for duplicates),
    /// with at least its stored fields and aliases.
    fn note(&self, key: &str) -> Option<&NoteRecord>;

    /// Every note, with at least stored fields and aliases.
    fn notes(&self) -> Box<dyn Iterator<Item = &NoteRecord> + '_>;

    /// `note` with its file-object fields hydrated.
    fn hydrated<'a>(&'a self, note: &'a NoteRecord) -> Cow<'a, NoteRecord> {
        Cow::Borrowed(note)
    }

    /// Every readable note's path.
    fn paths(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(self.notes().map(|note| note.document_path.as_str()))
    }

    /// The note at `path`, if readable.
    fn note_at(&self, path: &str) -> Option<&NoteRecord> {
        self.notes().find(|note| note.document_path == path)
    }

    /// The note a link `target` written in `source_path` names: an exact path,
    /// then a lookup key, then the nearest basename or alias match.
    fn resolve(&self, source_path: &str, target: &str) -> Option<&NoteRecord> {
        self.note_at(self.resolve_path(source_path, target)?)
    }

    /// Whether [`Self::resolve_path`] looks at candidate identities only.
    /// When not, a caller resolving many links builds an [`IdentityIndex`]
    /// from [`Self::notes`] once ([`IdentityIndex::from_notes`]).
    fn indexes_identities(&self) -> bool {
        false
    }

    /// The path of the note [`Self::resolve`] returns, from identity facts
    /// where the lookup indexes them, so no note record need load.
    fn resolve_path(&self, source_path: &str, target: &str) -> Option<&str> {
        resolve_identity(
            || {
                self.notes().map(|note| NoteIdentity {
                    path: &note.document_path,
                    file_name: &note.file_name,
                    aliases: &note.aliases,
                })
            },
            |key| self.note(key).map(|note| note.document_path.as_str()),
            source_path,
            target,
        )
    }
}

/// What link resolution reads about a note: identity facts only, never
/// hydrated fields.
#[derive(Clone, Copy)]
pub struct NoteIdentity<'a> {
    pub path: &'a str,
    pub file_name: &'a str,
    pub aliases: &'a [String],
}

/// The path a link `target` written in `source_path` resolves to among
/// `identities`: for a `./` or `../` target, only the path it names relative
/// to the source (as the link index resolves it); otherwise an exact path
/// (with or without `.md`), then a lookup key,
/// then the basename or alias match nearest to the source folder (basenames
/// before aliases, then folder distance, then path).
pub fn resolve_identity<'a, I: Iterator<Item = NoteIdentity<'a>>>(
    identities: impl Fn() -> I,
    by_key: impl Fn(&str) -> Option<&'a str>,
    source_path: &str,
    target: &str,
) -> Option<&'a str> {
    let target = target.trim();
    let target_no_ext = target.trim_end_matches(".md");
    let target_basename = target_no_ext.rsplit('/').next().unwrap_or(target_no_ext);

    if target.starts_with("./") || target.starts_with("../") {
        let joined = crate::resolver::explicit_relative_path(source_path, target)?;
        let joined_no_ext = joined.trim_end_matches(".md");
        return identities()
            .find(|identity| identity.path == joined)
            .or_else(|| {
                identities().find(|identity| identity.path.trim_end_matches(".md") == joined_no_ext)
            })
            .map(|identity| identity.path);
    }

    if let Some(identity) = identities()
        .find(|identity| identity.path == target)
        .or_else(|| {
            identities().find(|identity| identity.path.trim_end_matches(".md") == target_no_ext)
        })
    {
        return Some(identity.path);
    }
    if let Some(path) = by_key(target_no_ext) {
        return Some(path);
    }

    let source_folder = source_path
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder);
    identities()
        .filter_map(|identity| {
            // Path-qualified targets may match a folder suffix, but never an
            // unrelated note that merely shares the basename.
            let basename_matches = identity.file_name == target_basename
                && (!target_no_ext.contains('/')
                    || identity
                        .path
                        .trim_end_matches(".md")
                        .ends_with(&format!("/{target_no_ext}")));
            let rank = if basename_matches {
                0_usize
            } else if identity
                .aliases
                .iter()
                .any(|alias| alias == target || alias == target_basename)
            {
                1
            } else {
                return None;
            };
            Some((
                rank,
                folder_distance(source_folder, identity.path),
                identity.path,
            ))
        })
        .min()
        .map(|(_, _, path)| path)
}

fn folder_distance(source_folder: &str, note_path: &str) -> usize {
    let note_folder = note_path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let source_parts: Vec<&str> = source_folder
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let note_parts: Vec<&str> = note_folder
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    let common_prefix = source_parts
        .iter()
        .zip(&note_parts)
        .take_while(|(left, right)| left == right)
        .count();
    source_parts.len() + note_parts.len() - (common_prefix * 2)
}

/// A lookup whose links written in `[silverbullet]` space folders resolve
/// the way SilverBullet resolves them, over another lookup that has no
/// configuration (the eager note map). Everything else is delegated.
pub struct SpaceAwareLookup<'a> {
    inner: &'a dyn NoteLookup,
    index: IdentityIndex,
}

impl<'a> SpaceAwareLookup<'a> {
    /// `inner` with SilverBullet resolution, or `None` when the vault has
    /// no space folders (or no cache to read anchors from), where `inner`
    /// already resolves every link correctly.
    #[must_use]
    pub fn wrap(
        inner: &'a dyn NoteLookup,
        config: &crate::VaultConfig,
        paths: &crate::VaultPaths,
    ) -> Option<Self> {
        if !crate::silverbullet::SpaceScopes::configured(config) || !paths.cache_db().exists() {
            return None;
        }
        let database = crate::CacheDatabase::open(paths).ok()?;
        let index = IdentityIndex::from_notes(inner).with_spaces(config, database.connection());
        index.space.is_some().then_some(Self { inner, index })
    }
}

impl NoteLookup for SpaceAwareLookup<'_> {
    fn note(&self, key: &str) -> Option<&NoteRecord> {
        self.inner.note(key)
    }

    fn notes(&self) -> Box<dyn Iterator<Item = &NoteRecord> + '_> {
        self.inner.notes()
    }

    fn hydrated<'b>(&'b self, note: &'b NoteRecord) -> Cow<'b, NoteRecord> {
        self.inner.hydrated(note)
    }

    fn paths(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        self.inner.paths()
    }

    fn note_at(&self, path: &str) -> Option<&NoteRecord> {
        self.inner.note_at(path)
    }

    fn indexes_identities(&self) -> bool {
        true
    }

    fn resolve_path(&self, source_path: &str, target: &str) -> Option<&str> {
        let path = self.index.resolve(source_path, target)?;
        // A path the inner lookup holds, borrowed from it.
        self.inner
            .note_at(path)
            .map(|note| note.document_path.as_str())
    }
}

impl<S: BuildHasher> NoteLookup for HashMap<String, NoteRecord, S> {
    fn note(&self, key: &str) -> Option<&NoteRecord> {
        self.get(key)
    }

    fn notes(&self) -> Box<dyn Iterator<Item = &NoteRecord> + '_> {
        Box::new(self.values())
    }
}

/// Loads stored-field records for the given paths (`None`: every readable
/// note, in one scan), in any order.
pub type StoredNoteLoader<'a> =
    Box<dyn Fn(Option<&[&str]>) -> Result<Vec<Arc<NoteRecord>>, PropertyError> + 'a>;

/// Hydrates stored-field records (tags, links, inlinks, tasks, lists),
/// returning them in any order.
pub type NoteHydrator<'a> =
    Box<dyn Fn(Vec<Arc<NoteRecord>>) -> Result<Vec<Arc<NoteRecord>>, PropertyError> + 'a>;

/// Distinct notes loaded one at a time before the rest load in one batch;
/// bounds a query that touches many notes to the cost of an eager load.
const LAZY_LOAD_LIMIT: usize = 32;

/// One readable note's identity facts and lookup key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedIdentity {
    pub path: String,
    /// Unique basename, or `/path` when basenames collide.
    pub key: String,
    pub file_name: String,
    pub aliases: Vec<String>,
    /// The `note_query` row version (schema v28); 0 when unknown.
    pub row_version: i64,
    /// The cache document id; empty when unknown.
    pub document_id: String,
}

/// Give each identity its lookup key: its basename when no other identity
/// shares it, `/path` otherwise.
pub fn assign_lookup_keys(identities: &mut [IndexedIdentity]) {
    let mut counts = HashMap::<String, usize>::new();
    for identity in identities.iter() {
        *counts.entry(identity.file_name.clone()).or_default() += 1;
    }
    for identity in identities.iter_mut() {
        identity.key = if counts[&identity.file_name] > 1 {
            format!("/{}", identity.path)
        } else {
            identity.file_name.clone()
        };
    }
}

/// A readable universe's identity facts, indexed by path and lookup key.
/// Immutable, so hosts can share one across requests (QRY.6).
#[derive(Debug, Default)]
pub struct IdentityIndex {
    identities: Vec<IndexedIdentity>,
    by_path: HashMap<String, usize>,
    by_key: HashMap<String, usize>,
    /// Identities by basename, in path order.
    by_basename: HashMap<String, Vec<usize>>,
    /// Identities by alias, in path order.
    by_alias: HashMap<String, Vec<usize>>,
    /// SilverBullet resolution for sources in `[silverbullet]` space
    /// folders; see [`Self::with_spaces`].
    space: Option<crate::silverbullet::SpaceLinks>,
}

impl IdentityIndex {
    #[must_use]
    pub fn new(identities: Vec<IndexedIdentity>) -> Self {
        let by_path = identities
            .iter()
            .enumerate()
            .map(|(index, identity)| (identity.path.clone(), index))
            .collect();
        let by_key = identities
            .iter()
            .enumerate()
            .map(|(index, identity)| (identity.key.clone(), index))
            .collect();
        let mut by_basename = HashMap::<String, Vec<usize>>::new();
        let mut by_alias = HashMap::<String, Vec<usize>>::new();
        for (index, identity) in identities.iter().enumerate() {
            by_basename
                .entry(identity.file_name.clone())
                .or_default()
                .push(index);
            for alias in &identity.aliases {
                let indexes = by_alias.entry(alias.clone()).or_default();
                if indexes.last() != Some(&index) {
                    indexes.push(index);
                }
            }
        }
        Self {
            identities,
            by_path,
            by_key,
            by_basename,
            by_alias,
            space: None,
        }
    }

    /// Resolves links written in notes inside `[silverbullet]` space folders
    /// the way SilverBullet does, over these identities and the anchors the
    /// cache stores. Unchanged for a vault without space folders, or when
    /// the anchors cannot be read.
    #[must_use]
    pub fn with_spaces(
        mut self,
        config: &crate::VaultConfig,
        connection: &rusqlite::Connection,
    ) -> Self {
        if !crate::silverbullet::SpaceScopes::configured(config) {
            return self;
        }
        let documents = self
            .identities
            .iter()
            .map(|identity| crate::resolver::ResolverDocument {
                id: identity.path.clone(),
                path: identity.path.clone(),
                filename: identity.file_name.clone(),
                aliases: Vec::new(),
            })
            .collect::<Vec<_>>();
        self.space = crate::silverbullet::space_links_from_cache(connection, config, &documents)
            .ok()
            .flatten();
        self
    }

    /// Whether links written in `source_path` follow SilverBullet's rules.
    fn in_space(&self, source_path: &str) -> bool {
        self.space
            .as_ref()
            .is_some_and(|space| space.covers(source_path))
    }

    /// SilverBullet's answer for a link written in a space note: the path
    /// of the note it reaches, if any.
    fn resolve_in_space(&self, source_path: &str, target: &str) -> Option<&str> {
        let space = self.space.as_ref()?;
        let raw_text = format!("[[{target}]]");
        let resolution = space.resolve(&crate::silverbullet::SpaceLinkInput {
            source_path,
            link_kind: crate::parser::LinkKind::Wikilink,
            raw_text: &raw_text,
            target: Some(target),
            heading: None,
            block: None,
        })?;
        resolution
            .resolved_vault_path()
            .and_then(|path| self.by_path.get_key_value(path))
            .map(|(path, _)| path.as_str())
    }

    /// The identities of `lookup`'s notes, keyed as
    /// [`crate::properties::build_note_lookup_index`] keys a note map.
    #[must_use]
    pub fn from_notes(lookup: &(impl NoteLookup + ?Sized)) -> Self {
        let mut identities = lookup
            .notes()
            .map(|note| IndexedIdentity {
                path: note.document_path.clone(),
                key: String::new(),
                file_name: note.file_name.clone(),
                aliases: note.aliases.clone(),
                row_version: 0,
                document_id: note.document_id.clone(),
            })
            .collect::<Vec<_>>();
        identities.sort_by(|left, right| left.path.cmp(&right.path));
        assign_lookup_keys(&mut identities);
        Self::new(identities)
    }

    /// [`resolve_identity`] over these identities, looking only at the
    /// candidates its rules can pick: the paths a target names, its lookup
    /// key, and the identities sharing its basename or having it as an
    /// alias. Same result, without a scan of every identity.
    #[must_use]
    pub fn resolve(&self, source_path: &str, target: &str) -> Option<&str> {
        if self.in_space(source_path) {
            return self.resolve_in_space(source_path, target);
        }
        let target = target.trim();
        let target_no_ext = target.trim_end_matches(".md");
        let target_basename = target_no_ext.rsplit('/').next().unwrap_or(target_no_ext);
        let path_of = |index: usize| self.identities[index].path.as_str();
        // The first identity in path order whose path is `path`, else whose
        // path without `.md` suffixes is `no_ext`.
        let exact = |path: &str, no_ext: &str| -> Option<usize> {
            self.by_path.get(path).copied().or_else(|| {
                [
                    no_ext.to_string(),
                    format!("{no_ext}.md"),
                    format!("{no_ext}.md.md"),
                ]
                .iter()
                .filter_map(|candidate| self.by_path.get(candidate).copied())
                .min()
            })
        };

        if target.starts_with("./") || target.starts_with("../") {
            let joined = crate::resolver::explicit_relative_path(source_path, target)?;
            let joined_no_ext = joined.trim_end_matches(".md");
            return exact(&joined, joined_no_ext).map(path_of);
        }
        if let Some(index) = exact(target, target_no_ext) {
            return Some(path_of(index));
        }
        if let Some(index) = self.by_key.get(target_no_ext) {
            return Some(path_of(*index));
        }

        let source_folder = source_path
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);
        let empty = Vec::new();
        let basename_candidates = self.by_basename.get(target_basename).unwrap_or(&empty);
        let alias_candidates = self
            .by_alias
            .get(target)
            .into_iter()
            .chain(self.by_alias.get(target_basename))
            .flatten();
        basename_candidates
            .iter()
            .chain(alias_candidates)
            .filter_map(|index| {
                let identity = &self.identities[*index];
                let basename_matches = identity.file_name == target_basename
                    && (!target_no_ext.contains('/')
                        || identity
                            .path
                            .trim_end_matches(".md")
                            .ends_with(&format!("/{target_no_ext}")));
                let rank = if basename_matches {
                    0_usize
                } else if identity
                    .aliases
                    .iter()
                    .any(|alias| alias == target || alias == target_basename)
                {
                    1
                } else {
                    return None;
                };
                Some((
                    rank,
                    folder_distance(source_folder, &identity.path),
                    identity.path.as_str(),
                ))
            })
            .min()
            .map(|(_, _, path)| path)
    }

    /// The identity of the note at `path`, if readable.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&IndexedIdentity> {
        self.by_path.get(path).map(|index| &self.identities[*index])
    }

    /// The position of the note at `path` in path order, if readable.
    #[must_use]
    pub fn position(&self, path: &str) -> Option<usize> {
        self.by_path.get(path).copied()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.identities.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.identities.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &IndexedIdentity> {
        self.identities.iter()
    }

    /// The identities in path order.
    #[must_use]
    pub fn identities(&self) -> &[IndexedIdentity] {
        &self.identities
    }
}

/// An order of every retained record: positions (indexes into the
/// records) in the frontend's order, ties by path. `class` is the one sort
/// key class besides `0` that the keys have (see [`RecordOrdering`]).
#[derive(Clone)]
pub(crate) struct OrderIndex {
    pub order: Arc<[u32]>,
    pub class: u8,
}

/// What a source and predicate match among the retained records, as
/// bitsets over positions. Positions outside the source stay undecided, so
/// a changed source decides only the positions it adds.
#[derive(Clone)]
pub(crate) struct MatchIndex {
    /// The source's members; `None` without a source.
    pub source: Option<Arc<[u64]>>,
    /// Positions the predicate decided.
    pub decided: Arc<[u64]>,
    /// Decided positions it matched.
    pub predicate: Arc<[u64]>,
    /// Source members it matched: the plan's rows.
    pub matched: Arc<[u64]>,
    /// Identities changed since the source was selected, so link sources
    /// may resolve differently for unchanged records too.
    pub identities_changed: bool,
}

/// How a frontend orders records. `update` re-places only the records at
/// `changed` positions, the others being the same as when `previous` was
/// built; `None` declines (the order is then rebuilt).
pub(crate) trait RecordOrdering {
    fn build(&self, records: &[Arc<NoteRecord>]) -> Option<OrderIndex>;
    fn update(
        &self,
        previous: &OrderIndex,
        records: &[Arc<NoteRecord>],
        changed: &[usize],
    ) -> Option<OrderIndex>;
}

/// What a plan matches; see [`RecordOrdering`] for `update`.
pub(crate) trait RecordMatcher {
    fn build(&self, records: &[Arc<NoteRecord>]) -> Option<MatchIndex>;
    fn update(
        &self,
        previous: &MatchIndex,
        records: &[Arc<NoteRecord>],
        changed: &[usize],
    ) -> Option<MatchIndex>;
}

/// How a lookup obtained an index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexOrigin {
    /// Cached with these records.
    Reused,
    /// Carried from the previous records, re-deciding changed positions.
    Updated,
    Built,
}

impl IndexOrigin {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Reused => "reused",
            Self::Updated => "updated",
            Self::Built => "built",
        }
    }
}

/// One index slot: computed once per records set; concurrent requests for
/// the key wait for the first. `None` inside means the index declined.
type IndexSlot<T> = Arc<OnceLock<Option<(T, IndexOrigin)>>>;

/// Indexes of one set of retained records, cached with them: orders and
/// match sets per key. A host keeps one per records set, so an index never
/// outlives the records it describes. A successor over the same positions
/// carries every index its predecessors built, with the positions changed
/// since, and updates one on first use instead of building it.
#[derive(Default)]
pub struct RecordIndexes {
    orders: Mutex<HashMap<String, IndexSlot<OrderIndex>>>,
    matches: Mutex<HashMap<String, IndexSlot<MatchIndex>>>,
    carried_orders: HashMap<String, Carried<OrderIndex>>,
    carried_matches: HashMap<String, Carried<MatchIndex>>,
}

/// An index of earlier records and the positions changed since, sorted.
type Carried<T> = (T, Arc<[usize]>);

/// Distinct indexes of each kind kept per records set; more clears them.
const MAX_RECORD_INDEXES: usize = 32;

/// Changed positions beyond which carrying an index stops: rebuilding it is
/// then as cheap as updating.
const MAX_CARRIED_CHANGES: usize = 4096;

/// Where a predecessor's record positions moved when identities changed:
/// each old position's new one, or `None` for a record that is gone.
pub struct PositionRemap {
    pub old_to_new: Vec<Option<usize>>,
    pub new_len: usize,
}

/// An index that follows records to their new positions.
trait Remapped: Sized {
    fn remapped(&self, remap: &PositionRemap) -> Self;
}

impl Remapped for OrderIndex {
    /// Gone records leave the order; new ones are changed positions the
    /// next update places.
    fn remapped(&self, remap: &PositionRemap) -> Self {
        Self {
            order: self
                .order
                .iter()
                .filter_map(|&position| remap.old_to_new.get(position as usize).copied().flatten())
                .filter_map(|position| u32::try_from(position).ok())
                .collect(),
            class: self.class,
        }
    }
}

/// `bits` over old positions, moved to the new positions.
fn remap_bits(bits: &[u64], remap: &PositionRemap) -> Arc<[u64]> {
    let mut moved = vec![0_u64; remap.new_len.div_ceil(64)];
    for (old, new) in remap.old_to_new.iter().enumerate() {
        if let Some(new) = *new {
            if bits
                .get(old / 64)
                .is_some_and(|word| word & (1 << (old % 64)) != 0)
            {
                moved[new / 64] |= 1 << (new % 64);
            }
        }
    }
    Arc::from(moved)
}

impl Remapped for MatchIndex {
    /// New records are undecided and outside the source until updated.
    fn remapped(&self, remap: &PositionRemap) -> Self {
        Self {
            source: self.source.as_deref().map(|bits| remap_bits(bits, remap)),
            decided: remap_bits(&self.decided, remap),
            predicate: remap_bits(&self.predicate, remap),
            matched: remap_bits(&self.matched, remap),
            identities_changed: true,
        }
    }
}

impl RecordIndexes {
    /// Indexes of records at the same positions as `previous`'s, where only
    /// the records at `changed` differ.
    #[must_use]
    pub fn carried_from(previous: &Self, changed: Vec<usize>) -> Self {
        Self::carried_through(previous, None, changed)
    }

    /// Indexes of records whose positions moved as `remap` says (identities
    /// changed), where the records at the new positions `changed`, including
    /// every new record, differ from the predecessor's.
    #[must_use]
    pub fn carried_through(
        previous: &Self,
        remap: Option<&PositionRemap>,
        mut changed: Vec<usize>,
    ) -> Self {
        changed.sort_unstable();
        changed.dedup();
        let changed = Arc::<[usize]>::from(changed);
        Self {
            orders: Mutex::default(),
            matches: Mutex::default(),
            carried_orders: carry(&previous.orders, &previous.carried_orders, remap, &changed),
            carried_matches: carry(
                &previous.matches,
                &previous.carried_matches,
                remap,
                &changed,
            ),
        }
    }
}

/// What a successor carries of one kind: the indexes `built` holds (changed
/// since by `changed`), else the ones it carried itself, with their changes
/// merged.
fn carry<T: Clone + Remapped>(
    built: &Mutex<HashMap<String, IndexSlot<T>>>,
    carried: &HashMap<String, Carried<T>>,
    remap: Option<&PositionRemap>,
    changed: &Arc<[usize]>,
) -> HashMap<String, Carried<T>> {
    let moved = |index: &T| remap.map_or_else(|| index.clone(), |remap| index.remapped(remap));
    let mut next = built
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(|(key, slot)| {
            let (index, _) = slot.get()?.as_ref()?;
            Some((key.clone(), (moved(index), Arc::clone(changed))))
        })
        .collect::<HashMap<_, _>>();
    // Carried lists are shared, so merge each distinct one once.
    let mut merged = HashMap::<*const usize, Option<Arc<[usize]>>>::new();
    for (key, (index, earlier)) in carried {
        if next.contains_key(key) {
            continue;
        }
        let union = merged
            .entry(earlier.as_ptr())
            .or_insert_with(|| {
                // Earlier changes at their new positions; gone records
                // need no decision.
                let mut union = earlier
                    .iter()
                    .filter_map(|&position| match remap {
                        Some(remap) => remap.old_to_new.get(position).copied().flatten(),
                        None => Some(position),
                    })
                    .chain(changed.iter().copied())
                    .collect::<Vec<_>>();
                union.sort_unstable();
                union.dedup();
                (union.len() <= MAX_CARRIED_CHANGES).then(|| Arc::from(union))
            })
            .clone();
        if let Some(union) = union {
            next.insert(key.clone(), (moved(index), union));
        }
    }
    next
}

/// The index under `key`: cached, else updated from the carried one, else
/// built. One request computes each key; concurrent ones wait for it.
fn cached<T: Clone>(
    map: &Mutex<HashMap<String, IndexSlot<T>>>,
    carried: &HashMap<String, Carried<T>>,
    key: &str,
    update: impl FnOnce(&T, &[usize]) -> Option<T>,
    build: impl FnOnce() -> Option<T>,
) -> Option<(T, IndexOrigin)> {
    let slot = {
        let mut map = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !map.contains_key(key) && map.len() >= MAX_RECORD_INDEXES {
            map.clear();
        }
        Arc::clone(map.entry(key.to_string()).or_default())
    };
    let mut computed = false;
    let value = slot.get_or_init(|| {
        computed = true;
        let updated = carried
            .get(key)
            .and_then(|(previous, changed)| update(previous, changed));
        match updated {
            Some(index) => Some((index, IndexOrigin::Updated)),
            None => build().map(|index| (index, IndexOrigin::Built)),
        }
    });
    value.as_ref().map(|(index, origin)| {
        (
            index.clone(),
            if computed {
                *origin
            } else {
                IndexOrigin::Reused
            },
        )
    })
}

/// A note lookup over identity facts (QRY.4): links resolve without loading
/// any note, stored fields load for the notes a query prefetches or reads,
/// and file objects hydrate only for the notes it dereferences. The
/// identities are the caller's readable universe. Records are shared, so a
/// host may hand out retained ones.
pub struct IndexedNoteLookup<'a> {
    index: Arc<IdentityIndex>,
    stored: Vec<OnceCell<Arc<NoteRecord>>>,
    hydrated: Vec<OnceCell<Arc<NoteRecord>>>,
    load_stored: StoredNoteLoader<'a>,
    hydrate: NoteHydrator<'a>,
    stored_misses: Cell<usize>,
    hydrated_misses: Cell<usize>,
    error: RefCell<Option<PropertyError>>,
    database: Option<std::rc::Rc<crate::CacheDatabase>>,
    retains_records: bool,
    /// Every universe note's stored record in identity order, when a host
    /// supplied them up front.
    all_stored: Option<Arc<[Arc<NoteRecord>]>>,
    /// Indexes cached with `all_stored`.
    indexes: Option<Arc<RecordIndexes>>,
}

impl<'a> IndexedNoteLookup<'a> {
    /// Share the cache connection the loaders use with planner queries.
    #[must_use]
    pub fn with_database(mut self, database: std::rc::Rc<crate::CacheDatabase>) -> Self {
        self.database = Some(database);
        self
    }

    /// The cache connection the loaders use, if shared.
    pub fn database(&self) -> Option<&crate::CacheDatabase> {
        self.database.as_deref()
    }

    #[must_use]
    pub fn new(
        identities: Vec<IndexedIdentity>,
        load_stored: StoredNoteLoader<'a>,
        hydrate: NoteHydrator<'a>,
    ) -> Self {
        Self::from_index(
            Arc::new(IdentityIndex::new(identities)),
            load_stored,
            hydrate,
        )
    }

    /// A lookup over a shared identity index.
    #[must_use]
    pub fn from_index(
        index: Arc<IdentityIndex>,
        load_stored: StoredNoteLoader<'a>,
        hydrate: NoteHydrator<'a>,
    ) -> Self {
        Self {
            stored: index.identities.iter().map(|_| OnceCell::new()).collect(),
            hydrated: index.identities.iter().map(|_| OnceCell::new()).collect(),
            index,
            load_stored,
            hydrate,
            stored_misses: Cell::new(0),
            hydrated_misses: Cell::new(0),
            error: RefCell::new(None),
            database: None,
            retains_records: false,
            all_stored: None,
            indexes: None,
        }
    }

    /// A lookup whose stored records are already loaded: `records` holds
    /// every identity's record in identity order. Hydration still loads on
    /// demand; the stored loader serves nothing the records cover.
    #[must_use]
    pub fn from_index_with_records(
        index: Arc<IdentityIndex>,
        records: Arc<[Arc<NoteRecord>]>,
        load_stored: StoredNoteLoader<'a>,
        hydrate: NoteHydrator<'a>,
    ) -> Self {
        debug_assert_eq!(index.len(), records.len());
        let mut lookup = Self::from_index(index, load_stored, hydrate);
        for (cell, record) in lookup.stored.iter().zip(records.iter()) {
            let _ = cell.set(Arc::clone(record));
        }
        lookup.all_stored = Some(records);
        lookup.retains_records = true;
        lookup
    }

    /// Every universe note's stored record in identity (path) order, when
    /// supplied up front.
    #[must_use]
    pub fn all_stored(&self) -> Option<&[Arc<NoteRecord>]> {
        self.all_stored.as_deref()
    }

    /// Cache indexes of the up-front records in `indexes`, which the host
    /// keeps with those records.
    #[must_use]
    pub fn with_record_indexes(mut self, indexes: Arc<RecordIndexes>) -> Self {
        if self.all_stored.is_some() {
            self.indexes = Some(indexes);
        }
        self
    }

    /// The up-front records' order that `key` names, cached with them;
    /// `None` without up-front records or an index cache, or when the
    /// ordering declined.
    pub(crate) fn record_order(
        &self,
        key: &str,
        ordering: &dyn RecordOrdering,
    ) -> Option<(OrderIndex, IndexOrigin)> {
        let records = self.all_stored.as_deref()?;
        let indexes = self.indexes.as_ref()?;
        cached(
            &indexes.orders,
            &indexes.carried_orders,
            key,
            |previous, changed| ordering.update(previous, records, changed),
            || ordering.build(records),
        )
    }

    /// The up-front records' match set that `key` names, cached with them;
    /// `None` without up-front records or an index cache, or when the
    /// matcher could not decide every record.
    pub(crate) fn record_matches(
        &self,
        key: &str,
        matcher: &dyn RecordMatcher,
    ) -> Option<(MatchIndex, IndexOrigin)> {
        let records = self.all_stored.as_deref()?;
        let indexes = self.indexes.as_ref()?;
        cached(
            &indexes.matches,
            &indexes.carried_matches,
            key,
            |previous, changed| matcher.update(previous, records, changed),
            || matcher.build(records),
        )
    }

    /// Mark the loaders as serving retained records, so loading the stored
    /// fields of every candidate is cheaper than reading their facts in SQL.
    #[must_use]
    pub fn with_retained_records(mut self) -> Self {
        self.retains_records = true;
        self
    }

    /// Whether the loaders serve retained records.
    #[must_use]
    pub fn retains_records(&self) -> bool {
        self.retains_records
    }

    /// The identity facts of the universe.
    #[must_use]
    pub fn identity_index(&self) -> &Arc<IdentityIndex> {
        &self.index
    }

    /// The first load failure, if any. Callers fail the evaluation: a note
    /// read without its fields would be a wrong answer.
    pub fn take_error(&self) -> Option<PropertyError> {
        self.error.borrow_mut().take()
    }

    fn record_error(&self, error: PropertyError) {
        self.error.borrow_mut().get_or_insert(error);
    }

    fn indexes<'b>(&self, paths: impl IntoIterator<Item = &'b str>) -> Vec<usize> {
        paths
            .into_iter()
            .filter_map(|path| self.index.by_path.get(path).copied())
            .collect()
    }

    /// Load the stored fields of the notes at `paths` in one batch.
    pub fn prefetch_stored<'b>(&self, paths: impl IntoIterator<Item = &'b str>) {
        let missing = self
            .indexes(paths)
            .into_iter()
            .filter(|index| self.stored[*index].get().is_none())
            .collect::<Vec<_>>();
        self.load_stored_batch(&missing);
    }

    /// Load and hydrate the notes at `paths` in one batch.
    pub fn prefetch_hydrated<'b>(&self, paths: impl IntoIterator<Item = &'b str>) {
        let missing = self
            .indexes(paths)
            .into_iter()
            .filter(|index| self.hydrated[*index].get().is_none())
            .collect::<Vec<_>>();
        self.hydrate_batch(&missing);
    }

    fn load_stored_batch(&self, indexes: &[usize]) {
        if indexes.is_empty() {
            return;
        }
        let paths = indexes
            .iter()
            .map(|index| self.index.identities[*index].path.as_str())
            .collect::<Vec<_>>();
        // Loading most of the universe scans it instead of listing paths.
        let wanted = (paths.len() * 2 < self.index.identities.len()).then_some(paths.as_slice());
        match (self.load_stored)(wanted) {
            Ok(records) => {
                for mut record in records {
                    if let Some(index) = self.index.by_path.get(&record.document_path) {
                        if self.stored[*index].get().is_some() {
                            continue;
                        }
                        let aliases = &self.index.identities[*index].aliases;
                        if record.aliases != *aliases {
                            Arc::make_mut(&mut record).aliases.clone_from(aliases);
                        }
                        let _ = self.stored[*index].set(record);
                    }
                }
            }
            Err(error) => self.record_error(error),
        }
    }

    fn hydrate_batch(&self, indexes: &[usize]) {
        if indexes.is_empty() {
            return;
        }
        let unloaded = indexes
            .iter()
            .copied()
            .filter(|index| self.stored[*index].get().is_none())
            .collect::<Vec<_>>();
        self.load_stored_batch(&unloaded);
        let records = indexes
            .iter()
            .filter_map(|index| self.stored[*index].get().cloned())
            .collect::<Vec<_>>();
        match (self.hydrate)(records) {
            Ok(records) => {
                for record in records {
                    if let Some(index) = self.index.by_path.get(&record.document_path) {
                        let _ = self.hydrated[*index].set(record);
                    }
                }
            }
            Err(error) => self.record_error(error),
        }
    }

    /// Load on a miss: one note, or after [`LAZY_LOAD_LIMIT`] misses every
    /// note still missing.
    fn on_miss(
        index: usize,
        misses: &Cell<usize>,
        cells: &[OnceCell<Arc<NoteRecord>>],
        load: impl Fn(&[usize]),
    ) {
        misses.set(misses.get() + 1);
        if misses.get() > LAZY_LOAD_LIMIT {
            let rest = (0..cells.len())
                .filter(|index| cells[*index].get().is_none())
                .collect::<Vec<_>>();
            load(&rest);
        } else {
            load(&[index]);
        }
    }

    fn stored_at(&self, index: usize) -> Option<&NoteRecord> {
        if self.stored[index].get().is_none() {
            Self::on_miss(index, &self.stored_misses, &self.stored, |indexes| {
                self.load_stored_batch(indexes);
            });
        }
        self.stored[index].get().map(AsRef::as_ref)
    }

    /// The note at `path` with its file object hydrated.
    pub fn hydrated_at(&self, path: &str) -> Option<&NoteRecord> {
        let index = *self.index.by_path.get(path)?;
        if self.hydrated[index].get().is_none() {
            Self::on_miss(index, &self.hydrated_misses, &self.hydrated, |indexes| {
                self.hydrate_batch(indexes);
            });
        }
        self.hydrated[index].get().map(AsRef::as_ref)
    }

    /// The shared stored-field record at `path`, loading it on a miss.
    pub fn note_arc_at(&self, path: &str) -> Option<Arc<NoteRecord>> {
        let index = *self.index.by_path.get(path)?;
        self.stored_at(index)?;
        self.stored[index].get().cloned()
    }

    /// The shared hydrated record at `path`, hydrating it on a miss.
    pub fn hydrated_arc_at(&self, path: &str) -> Option<Arc<NoteRecord>> {
        self.hydrated_at(path)?;
        self.hydrated[*self.index.by_path.get(path)?].get().cloned()
    }

    /// Every readable note keyed like `build_note_lookup_index`: hydrated
    /// where it was hydrated, stored fields otherwise. Loads any note not yet
    /// loaded.
    pub fn into_index(self) -> Result<HashMap<String, NoteRecord>, PropertyError> {
        let missing = (0..self.index.identities.len())
            .filter(|index| {
                self.stored[*index].get().is_none() && self.hydrated[*index].get().is_none()
            })
            .collect::<Vec<_>>();
        self.load_stored_batch(&missing);
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        Ok(self
            .index
            .identities
            .iter()
            .zip(self.stored.into_iter().zip(self.hydrated))
            .filter_map(|(identity, (stored, hydrated))| {
                hydrated
                    .into_inner()
                    .or_else(|| stored.into_inner())
                    .map(|note| {
                        (
                            identity.key.clone(),
                            Arc::try_unwrap(note).unwrap_or_else(|shared| (*shared).clone()),
                        )
                    })
            })
            .collect())
    }

    /// The hydrated notes only, keyed like [`Self::into_index`]; loads
    /// nothing more.
    pub fn into_hydrated_index(self) -> Result<HashMap<String, NoteRecord>, PropertyError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        Ok(self
            .index
            .identities
            .iter()
            .zip(self.hydrated)
            .filter_map(|(identity, hydrated)| {
                hydrated.into_inner().map(|note| {
                    (
                        identity.key.clone(),
                        Arc::try_unwrap(note).unwrap_or_else(|shared| (*shared).clone()),
                    )
                })
            })
            .collect())
    }

    /// Whether `path` is in the readable universe; loads nothing.
    pub fn contains(&self, path: &str) -> bool {
        self.index.by_path.contains_key(path)
    }

    /// The path a link `target` written in `source_path` names, from
    /// identity facts alone; see [`resolve_identity`].
    pub fn resolve_path(&self, source_path: &str, target: &str) -> Option<&str> {
        self.index.resolve(source_path, target)
    }

    /// Whether the note at `path` has been hydrated.
    pub fn is_hydrated(&self, path: &str) -> bool {
        self.index
            .by_path
            .get(path)
            .is_some_and(|index| self.hydrated[*index].get().is_some())
    }
}

impl NoteLookup for IndexedNoteLookup<'_> {
    fn note(&self, key: &str) -> Option<&NoteRecord> {
        self.stored_at(*self.index.by_key.get(key)?)
    }

    fn notes(&self) -> Box<dyn Iterator<Item = &NoteRecord> + '_> {
        let missing = (0..self.index.identities.len())
            .filter(|index| self.stored[*index].get().is_none())
            .collect::<Vec<_>>();
        self.load_stored_batch(&missing);
        Box::new(
            self.stored
                .iter()
                .filter_map(OnceCell::get)
                .map(AsRef::as_ref),
        )
    }

    fn hydrated<'b>(&'b self, note: &'b NoteRecord) -> Cow<'b, NoteRecord> {
        self.hydrated_at(&note.document_path)
            .map_or(Cow::Borrowed(note), Cow::Borrowed)
    }

    fn paths(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(
            self.index
                .identities
                .iter()
                .map(|identity| identity.path.as_str()),
        )
    }

    fn note_at(&self, path: &str) -> Option<&NoteRecord> {
        self.stored_at(*self.index.by_path.get(path)?)
    }

    fn resolve(&self, source_path: &str, target: &str) -> Option<&NoteRecord> {
        self.note_at(IndexedNoteLookup::resolve_path(self, source_path, target)?)
    }

    fn indexes_identities(&self) -> bool {
        true
    }

    fn resolve_path(&self, source_path: &str, target: &str) -> Option<&str> {
        IndexedNoteLookup::resolve_path(self, source_path, target)
    }
}

#[cfg(test)]
mod tests;
