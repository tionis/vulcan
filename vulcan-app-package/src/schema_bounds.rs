//! Static bounds on packaged JSON Schemas, checked before any schema
//! compiler sees them (SPEC §3.2, §4). Compilers recurse through `$ref`
//! targets, so a long reference chain can exhaust the stack of whatever
//! thread validates a package. This walk is iterative, with its own stack:
//! it rejects a package whose longest path of keyword nesting plus `$ref`
//! hops exceeds the depth limit, or that holds more `$ref` members than the
//! reference limit, across every schema document the manifest reaches.
//!
//! It fails closed: a `$ref` the walk cannot resolve is an error, never a
//! cut. The bounded profile therefore narrows reference syntax to relative
//! references with no scheme, no authority, no query, and no
//! percent-encoding in the path (a relative package path, optionally with a
//! fragment, or only a fragment), and rejects dynamic references
//! (`$dynamicRef`, `$dynamicAnchor`, `$recursiveRef`, `$recursiveAnchor`)
//! and embedded resources (`$id` below a document root, or a root `$id`
//! naming another document). `$anchor` references are resolved, and an
//! anchor name declared twice in one document is rejected. Every
//! string `$ref` member counts and must resolve, even inside `const` or
//! `default`, so the measure errs towards rejecting.
//!
//! Each document is first flattened, iteratively, into an arena of nodes
//! (parent, member key, children, `$ref`), bounded in JSON depth and node
//! count, so the walk never materializes pointer strings; a pointer is
//! built only for an error message.

// Node indices and counts are bounded by the per-document node limit
// (checked before a node is added), far below `u32::MAX`.
#![allow(clippy::cast_possible_truncation)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde_json::Value;

use super::error::{AppPackageError, AppPackageErrorCode};
use super::packaged_schema::PACKAGE_SCHEMA_BASE;
use super::path::validate_package_path;

const DYNAMIC_KEYWORDS: [&str; 4] = [
    "$dynamicRef",
    "$dynamicAnchor",
    "$recursiveRef",
    "$recursiveAnchor",
];

/// One node of one document: (document index, node index), packed.
type NodeId = u64;

fn node_id(document: u32, node: u32) -> NodeId {
    (u64::from(document) << 32) | u64::from(node)
}

fn split_id(id: NodeId) -> (usize, usize) {
    // Both halves came from u32 values.
    ((id >> 32) as usize, (id & 0xffff_ffff) as usize)
}

/// A flattened document. Node 0 is the root; each node's children are the
/// contiguous range `first_child..first_child + child_count`.
struct Document {
    path: String,
    parent: Vec<u32>,
    /// Member name for object members; empty for array items and the root.
    key: Vec<Box<str>>,
    is_array: Vec<bool>,
    first_child: Vec<u32>,
    child_count: Vec<u32>,
    /// The string `$ref` member of an object node, if any.
    reference: HashMap<u32, String>,
    anchors: HashMap<String, u32>,
}

impl Document {
    fn children(&self, node: usize) -> std::ops::Range<u32> {
        self.first_child[node]..self.first_child[node] + self.child_count[node]
    }

    /// The JSON pointer of a node, for error messages only.
    fn pointer(&self, mut node: usize) -> String {
        let mut tokens = Vec::new();
        while node != 0 {
            let parent = self.parent[node] as usize;
            if self.is_array[parent] {
                tokens.push((node as u32 - self.first_child[parent]).to_string());
            } else {
                tokens.push(escape_token(&self.key[node]));
            }
            node = parent;
        }
        tokens
            .iter()
            .rev()
            .fold(String::new(), |mut pointer, token| {
                pointer.push('/');
                pointer.push_str(token);
                pointer
            })
    }

    /// Follow an unescaped JSON pointer from the root.
    fn lookup(&self, tokens: &[String]) -> Option<u32> {
        let mut node = 0_usize;
        for token in tokens {
            let children = self.children(node);
            node = if self.is_array[node] {
                if token != "0" && token.starts_with('0') {
                    return None;
                }
                let index: u32 = token.parse().ok()?;
                (index < self.child_count[node]).then_some(children.start + index)? as usize
            } else {
                children
                    .clone()
                    .find(|child| &*self.key[*child as usize] == token)? as usize
            };
        }
        u32::try_from(node).ok()
    }
}

struct Walker<'a> {
    payloads: &'a BTreeMap<String, Vec<u8>>,
    documents: Vec<Document>,
    by_path: HashMap<String, u32>,
    max_depth: usize,
    max_nodes: usize,
    max_refs: usize,
    refs: usize,
}

fn profile_error(location: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::PayloadSchema, message).at(location.to_owned())
}

fn limit_error(location: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::LimitExceeded, message).at(location.to_owned())
}

fn escape_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Resolve a relative package path against the document it appears in.
/// Returns `None` for anything outside the narrowed reference syntax: a
/// scheme or authority, a leading `/`, a query, percent-encoding, or a path
/// that escapes the package or is not canonical.
fn resolve_relative_path(current: &str, path: &str) -> Option<String> {
    if path.is_empty() {
        return Some(current.to_owned());
    }
    if path.starts_with('/') || path.contains([':', '%', '?', '\\']) {
        return None;
    }
    let joined = match current.rsplit_once('/') {
        Some((directory, _)) => format!("{directory}/{path}"),
        None => path.to_owned(),
    };
    let mut segments: Vec<&str> = Vec::new();
    for segment in joined.split('/') {
        match segment {
            "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    let resolved = segments.join("/");
    validate_package_path(resolved.as_bytes()).ok()?;
    Some(resolved)
}

impl Walker<'_> {
    /// Flatten a document once, bounding its depth and node count and
    /// enforcing the profile. Returns its index.
    fn load(&mut self, path: &str) -> Result<u32, AppPackageError> {
        if let Some(index) = self.by_path.get(path) {
            return Ok(*index);
        }
        let bytes = self.payloads.get(path).ok_or_else(|| {
            profile_error(path, "`$ref` names a file that is not a packaged schema")
        })?;
        let value: Value = serde_json::from_slice(bytes)
            .map_err(|error| profile_error(path, format!("schema is not JSON: {error}")))?;
        let mut document = Document {
            path: path.to_owned(),
            parent: vec![0],
            key: vec![Box::from("")],
            is_array: vec![false],
            first_child: vec![0],
            child_count: vec![0],
            reference: HashMap::new(),
            anchors: HashMap::new(),
        };
        // Breadth-first, so each node's children get contiguous indices.
        let mut queue: VecDeque<(&Value, u32, usize)> = VecDeque::from([(&value, 0, 1)]);
        while let Some((node, index, depth)) = queue.pop_front() {
            if depth > self.max_depth {
                return Err(limit_error(
                    path,
                    format!("schema JSON nesting exceeds depth {}", self.max_depth),
                ));
            }
            let first = u32::try_from(document.parent.len()).expect("bounded node count");
            let slot = index as usize;
            document.first_child[slot] = first;
            let push = |document: &mut Document, key: &str| {
                document.parent.push(index);
                document.key.push(Box::from(key));
                document.is_array.push(false);
                document.first_child.push(0);
                document.child_count.push(0);
            };
            match node {
                Value::Object(members) => {
                    for keyword in DYNAMIC_KEYWORDS {
                        if members.contains_key(keyword) {
                            return Err(profile_error(
                                path,
                                format!("{keyword} is outside the bounded schema profile"),
                            ));
                        }
                    }
                    if let Some(Value::String(id)) = members.get("$id") {
                        let id = id.split('#').next().unwrap_or_default();
                        let own = index == 0
                            && (id == format!("{PACKAGE_SCHEMA_BASE}{path}")
                                || resolve_relative_path(path, id).as_deref() == Some(path));
                        if !own {
                            return Err(profile_error(
                                path,
                                "embedded or redirecting `$id` is outside the bounded schema profile",
                            ));
                        }
                    }
                    if let Some(Value::String(anchor)) = members.get("$anchor") {
                        if document.anchors.insert(anchor.clone(), index).is_some() {
                            return Err(profile_error(
                                path,
                                format!("`$anchor` {anchor:?} is declared more than once"),
                            ));
                        }
                    }
                    if let Some(Value::String(reference)) = members.get("$ref") {
                        document.reference.insert(index, reference.clone());
                    }
                    self.check_node_count(path, document.parent.len() + members.len())?;
                    for (offset, (key, child)) in members.iter().enumerate() {
                        push(&mut document, key);
                        queue.push_back((child, first + offset as u32, depth + 1));
                    }
                    document.child_count[slot] = members.len() as u32;
                }
                Value::Array(items) => {
                    document.is_array[slot] = true;
                    self.check_node_count(path, document.parent.len() + items.len())?;
                    for (offset, child) in items.iter().enumerate() {
                        push(&mut document, "");
                        queue.push_back((child, first + offset as u32, depth + 1));
                    }
                    document.child_count[slot] = items.len() as u32;
                }
                _ => {}
            }
        }
        let index = u32::try_from(self.documents.len()).expect("bounded document count");
        self.documents.push(document);
        self.by_path.insert(path.to_owned(), index);
        Ok(index)
    }

    fn check_node_count(&self, path: &str, count: usize) -> Result<(), AppPackageError> {
        if count > self.max_nodes {
            return Err(limit_error(
                path,
                format!(
                    "schema document has more than {} JSON values",
                    self.max_nodes
                ),
            ));
        }
        Ok(())
    }

    /// The node a `$ref` in `document` points at. Anything unresolvable is
    /// an error: the walk must see every edge the compiler will follow.
    fn resolve(&mut self, document: u32, node: u32) -> Result<Option<NodeId>, AppPackageError> {
        let source = &self.documents[document as usize];
        let Some(reference) = source.reference.get(&node).cloned() else {
            return Ok(None);
        };
        let source_path = source.path.clone();
        let location = format!("{source_path}#{}", source.pointer(node as usize));
        let unresolvable = |why: &str| {
            profile_error(
                &location,
                format!("`$ref` {reference:?} {why}; the bounded profile allows only relative package paths and fragments"),
            )
        };
        self.refs += 1;
        if self.refs > self.max_refs {
            return Err(limit_error(
                &source_path,
                format!(
                    "packaged schemas hold more than {} `$ref` members",
                    self.max_refs
                ),
            ));
        }
        let (path, fragment) = reference
            .split_once('#')
            .unwrap_or((reference.as_str(), ""));
        let target_path = resolve_relative_path(&source_path, path)
            .ok_or_else(|| unresolvable("is not a relative package path"))?;
        if !self.payloads.contains_key(&target_path) {
            return Err(unresolvable("names a file that is not a packaged schema"));
        }
        let target = self.load(&target_path)?;
        let fragment =
            percent_decode(fragment).ok_or_else(|| unresolvable("has a malformed fragment"))?;
        let loaded = &self.documents[target as usize];
        let node = if fragment.is_empty() {
            Some(0)
        } else if fragment.starts_with('/') {
            let tokens: Vec<String> = fragment
                .split('/')
                .skip(1)
                .map(|token| token.replace("~1", "/").replace("~0", "~"))
                .collect();
            loaded.lookup(&tokens)
        } else {
            loaded.anchors.get(&fragment).copied()
        };
        let node = node.ok_or_else(|| unresolvable("points at nothing"))?;
        Ok(Some(node_id(target, node)))
    }

    /// Longest path of nesting plus `$ref` hops from a document root,
    /// iteratively. Cycles are cut where they close; every node is expanded
    /// once.
    fn walk(
        &mut self,
        root: NodeId,
        heights: &mut HashMap<NodeId, usize>,
    ) -> Result<(), AppPackageError> {
        struct Frame {
            node: NodeId,
            next: u32,
            end: u32,
            reference: Option<NodeId>,
            height: usize,
        }
        if heights.contains_key(&root) {
            return Ok(());
        }
        let mut on_stack: HashSet<NodeId> = HashSet::new();
        let mut stack: Vec<Frame> = Vec::new();
        let mut pending = Some(root);
        loop {
            if let Some(node) = pending.take() {
                if stack.len() + 1 > self.max_depth {
                    return Err(self.too_deep(node));
                }
                let (document, index) = split_id(node);
                let range = self.documents[document].children(index);
                let reference = self.resolve(document as u32, index as u32)?;
                on_stack.insert(node);
                stack.push(Frame {
                    node,
                    next: range.start,
                    end: range.end,
                    reference,
                    height: 1,
                });
            }
            let Some(top) = stack.last_mut() else { break };
            let (document, _) = split_id(top.node);
            let child = if top.next < top.end {
                top.next += 1;
                Some(node_id(document as u32, top.next - 1))
            } else {
                top.reference.take()
            };
            if let Some(child) = child {
                if let Some(height) = heights.get(&child) {
                    let height = height + 1;
                    top.height = top.height.max(height);
                    if stack.len() - 1 + height > self.max_depth {
                        return Err(self.too_deep(child));
                    }
                } else if !on_stack.contains(&child) {
                    pending = Some(child);
                }
            } else {
                let frame = stack.pop().expect("non-empty stack");
                on_stack.remove(&frame.node);
                if let Some(parent) = stack.last_mut() {
                    parent.height = parent.height.max(frame.height + 1);
                }
                heights.insert(frame.node, frame.height);
            }
        }
        Ok(())
    }

    fn too_deep(&self, node: NodeId) -> AppPackageError {
        let (document, index) = split_id(node);
        let document = &self.documents[document];
        limit_error(
            &format!("{}#{}", document.path, document.pointer(index)),
            format!(
                "schema nesting plus `$ref` chain exceeds depth {}",
                self.max_depth
            ),
        )
    }
}

/// Check the bounded profile and the depth, node, and reference limits for
/// every schema document reachable from `roots`.
///
/// # Errors
///
/// [`AppPackageErrorCode::LimitExceeded`] when a limit is exceeded;
/// [`AppPackageErrorCode::PayloadSchema`] for JSON or profile violations,
/// including any `$ref` the walk cannot resolve.
pub fn check_schema_bounds(
    payloads: &BTreeMap<String, Vec<u8>>,
    roots: &BTreeSet<&str>,
    max_depth: usize,
    max_nodes: usize,
    max_refs: usize,
) -> Result<(), AppPackageError> {
    let mut walker = Walker {
        payloads,
        documents: Vec::new(),
        by_path: HashMap::new(),
        max_depth,
        max_nodes,
        max_refs,
        refs: 0,
    };
    let mut heights = HashMap::new();
    for root in roots {
        let document = walker.load(root)?;
        walker.walk(node_id(document, 0), &mut heights)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
