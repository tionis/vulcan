//! Order chains (algorithms A.3.4, vector set 3, C65 and C66): what the
//! order terms of the notes two values reference imply about note edges.
//!
//! Each constraint reads `u + a ≤ v + b` (strict: `<`) between root edges
//! `start:<note>` and `end:<note>`. It is an arc `v → u` of weight `b − a`,
//! so the least path weight from `y` to `x` bounds `x − y` from above:
//! `x + dx ≤ y + dy` is proven when that weight is at most `dy − dx`.

use super::{reference_name, Comparison, Edge, Term, Terms, TimeContext, TimeValue};
use std::collections::{BTreeMap, BTreeSet};

/// A path weight and its number of strict steps (each an infinitesimal less).
#[derive(Debug, Clone, Copy)]
struct Dist {
    w: f64,
    strict: usize,
}

impl Dist {
    /// Whether `self` is tighter than `other`: less weight, or as much with
    /// more strict steps.
    #[allow(clippy::float_cmp)] // Equal weights are an exact tie.
    fn tighter(self, other: Option<&Self>) -> bool {
        other.is_none_or(|other| {
            self.w < other.w || (self.w == other.w && self.strict > other.strict)
        })
    }

    fn step(self, arc: &Arc) -> Self {
        Self {
            w: self.w + arc.w,
            strict: self.strict + usize::from(arc.strict),
        }
    }
}

#[derive(Debug, Clone)]
struct Arc {
    to: String,
    w: f64,
    strict: bool,
}

/// The constraints of one chain: arcs between edge keys, the connected
/// group of every edge, and the groups holding a contradictory cycle.
#[derive(Debug, Default)]
struct Graph {
    arcs: BTreeMap<String, Vec<Arc>>,
    nodes: BTreeSet<String>,
    group: BTreeMap<String, String>,
    broken: BTreeSet<String>,
}

fn key(edge: &Edge) -> String {
    format!("{}:{}", if edge.start { "start" } else { "end" }, edge.note)
}

impl Graph {
    /// `u + a ≤ v + b`, strict where marked.
    fn leq(&mut self, u: (&str, f64), v: (&str, f64), strict: bool) {
        self.nodes.insert(u.0.to_string());
        self.nodes.insert(v.0.to_string());
        self.arcs.entry(v.0.to_string()).or_default().push(Arc {
            to: u.0.to_string(),
            w: v.1 - u.1,
            strict,
        });
    }

    /// The constraints between a note's edge and its span value's terms.
    fn constrain(&mut self, node: &str, terms: &Terms) {
        let edge = |term: &Term| (key(&term.edge), term.x);
        if let Some(exact) = terms.as_exact() {
            let (other, x) = edge(&exact);
            self.leq((node, 0.0), (&other, x), false);
            self.leq((&other, x), (node, 0.0), false);
            return;
        }
        if let Some(upper) = &terms.upper {
            let (other, x) = edge(upper);
            self.leq((node, 0.0), (&other, x), upper.strict);
        }
        if let Some(lower) = &terms.lower {
            let (other, x) = edge(lower);
            self.leq((&other, x), (node, 0.0), lower.strict);
        }
    }

    /// Connected groups (undirected), and the groups holding a
    /// contradictory cycle: Bellman-Ford from a virtual source joined to
    /// every edge still tightens after |V| rounds.
    fn mark_broken(&mut self) {
        fn find(group: &mut BTreeMap<String, String>, x: &str) -> String {
            let mut root = x.to_string();
            while let Some(parent) = group.get(&root).filter(|parent| **parent != root) {
                root = parent.clone();
            }
            group.insert(x.to_string(), root.clone());
            root
        }
        for node in &self.nodes {
            self.group.insert(node.clone(), node.clone());
        }
        for (from, arcs) in &self.arcs {
            for arc in arcs {
                let (a, b) = (find(&mut self.group, from), find(&mut self.group, &arc.to));
                self.group.insert(a, b);
            }
        }
        for node in &self.nodes {
            let root = find(&mut self.group, node);
            self.group.insert(node.clone(), root);
        }
        let mut dist: BTreeMap<String, Dist> = self
            .nodes
            .iter()
            .map(|node| (node.clone(), Dist { w: 0.0, strict: 0 }))
            .collect();
        for round in 0..=self.nodes.len() {
            let mut touched = BTreeSet::new();
            for (from, arcs) in &self.arcs {
                for arc in arcs {
                    let candidate = dist[from].step(arc);
                    if candidate.tighter(dist.get(&arc.to)) {
                        dist.insert(arc.to.clone(), candidate);
                        touched.insert(arc.to.clone());
                    }
                }
            }
            if touched.is_empty() {
                return;
            }
            if round == self.nodes.len() {
                for node in touched {
                    self.broken.insert(self.group[&node].clone());
                }
            }
        }
    }

    fn broken_at(&self, node: &str) -> bool {
        self.group
            .get(node)
            .is_some_and(|group| self.broken.contains(group))
    }

    /// The least path from `source` to every edge of its group (which has
    /// no contradictory cycle), ties towards more strict steps.
    fn distances(&self, source: &str) -> BTreeMap<String, Dist> {
        let mut dist = BTreeMap::from([(source.to_string(), Dist { w: 0.0, strict: 0 })]);
        for _ in 0..=self.nodes.len() {
            let mut changed = false;
            let current: Vec<(String, Dist)> =
                dist.iter().map(|(node, d)| (node.clone(), *d)).collect();
            for (from, d) in current {
                for arc in self.arcs.get(&from).into_iter().flatten() {
                    let candidate = d.step(arc);
                    if candidate.tighter(dist.get(&arc.to)) {
                        dist.insert(arc.to.clone(), candidate);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        dist
    }
}

impl TimeContext<'_> {
    /// The notes a chain may pass through: those reachable from `roots` by
    /// the references in span values (relative refs, and era edges' own
    /// values), so an answer over an op's closure equals the answer over
    /// the collection (C63, C65).
    fn chain_notes(&self, roots: &[&str]) -> Vec<String> {
        fn refs(
            context: &TimeContext<'_>,
            value: Option<&TimeValue>,
            out: &mut Vec<String>,
            eras: &mut BTreeSet<String>,
        ) {
            match value {
                Some(TimeValue::Relative { reference, .. }) => {
                    out.push(reference_name(reference).to_string());
                }
                Some(TimeValue::Era { era, edge })
                    if matches!(edge, super::EraEdge::Start | super::EraEdge::End)
                        && eras.insert(era.clone()) =>
                {
                    if let Some(found) = context.eras.get(era) {
                        let value = if *edge == super::EraEdge::Start {
                            found.span.from.as_ref()
                        } else {
                            found.span.to.as_ref()
                        };
                        refs(context, value, out, eras);
                    }
                }
                _ => {}
            }
        }
        let mut seen = BTreeSet::new();
        let mut todo: Vec<String> = roots.iter().map(|root| (*root).to_string()).collect();
        while let Some(name) = todo.pop() {
            if seen.contains(&name) {
                continue;
            }
            let Some(entity) = self.entities.get(&name) else {
                continue;
            };
            seen.insert(name);
            let mut eras = BTreeSet::new();
            refs(self, entity.span.from.as_ref(), &mut todo, &mut eras);
            refs(self, entity.span.to.as_ref(), &mut todo, &mut eras);
        }
        seen.into_iter().collect()
    }

    /// The constraints of the notes of a chain on this timeline.
    fn chain_graph(&self, names: &[String]) -> Graph {
        let mut graph = Graph::default();
        for name in names {
            let entity = &self.entities[name];
            if entity
                .timeline
                .as_deref()
                .is_some_and(|timeline| timeline != self.code)
            {
                continue;
            }
            let (start, end) = (format!("start:{name}"), format!("end:{name}"));
            graph.leq((&start, 0.0), (&end, 0.0), false);
            // An event without an end lasts its start (A.3.2, C17).
            if entity.span.to.is_none() && entity.type_name == "event" {
                graph.leq((&end, 0.0), (&start, 0.0), false);
            }
            if let Some(from) = &entity.span.from {
                graph.constrain(&start, &self.terms(from));
            }
            if let Some(to) = &entity.span.to {
                graph.constrain(&end, &self.terms(to));
            }
        }
        graph.mark_broken();
        graph
    }

    /// Whether `x ≤ y` follows from the span terms of the notes the two
    /// reference (`None`: not proven), and whether strictly.
    fn order_leq(&self, x: &Term, y: &Term) -> Option<bool> {
        let k = y.x - x.x;
        if x.edge == y.edge {
            return (k >= 0.0).then_some(k > 0.0);
        }
        let names = self.chain_notes(&[&x.edge.note, &y.edge.note]);
        let graph = self.chain_graph(&names);
        let (from, to) = (key(&y.edge), key(&x.edge));
        if graph.broken_at(&from) || graph.broken_at(&to) {
            return None;
        }
        if graph.nodes.contains(&from) && graph.nodes.contains(&to) {
            if let Some(dist) = graph.distances(&from).get(&to) {
                if dist.w <= k {
                    return Some(dist.w < k || dist.strict > 0);
                }
            }
        }
        // `start:N ≤ end:N` holds without a graph.
        (x.edge.start && !y.edge.start && x.edge.note == y.edge.note && k >= 0.0).then_some(k > 0.0)
    }

    /// `x` proven before `y`: by the proof's strictness or either term's.
    pub(super) fn order_before(&self, x: Option<&Term>, y: Option<&Term>) -> bool {
        let (Some(x), Some(y)) = (x, y) else {
            return false;
        };
        self.order_leq(x, y)
            .is_some_and(|strict| strict || x.strict || y.strict)
    }

    /// `x` proven at or before `y`.
    pub(super) fn order_not_after(&self, x: Option<&Term>, y: Option<&Term>) -> bool {
        let (Some(x), Some(y)) = (x, y) else {
            return false;
        };
        self.order_leq(x, y).is_some()
    }

    /// `holds` by order terms alone (C66): `no` when the validity ends at
    /// or before the query starts, or starts after it ends; `yes` when it
    /// starts at or before the query and ends after it; else `None`.
    pub(super) fn holds_by_terms(
        &self,
        from: Option<&TimeValue>,
        to: Option<&TimeValue>,
        at: &TimeValue,
    ) -> Option<Comparison> {
        let q = self.terms(at);
        if q.lower.is_none() && q.upper.is_none() {
            return None;
        }
        let terms = |value: Option<&TimeValue>| value.map_or_default(|value| self.terms(value));
        let (from_terms, to_terms) = (terms(from), terms(to));
        if to.is_some() && self.order_not_after(to_terms.upper.as_ref(), q.lower.as_ref()) {
            return Some(Comparison::No);
        }
        if from.is_some() && self.order_before(q.upper.as_ref(), from_terms.lower.as_ref()) {
            return Some(Comparison::No);
        }
        let start_ok =
            from.is_none() || self.order_not_after(from_terms.upper.as_ref(), q.lower.as_ref());
        let end_ok = to.is_none() || self.order_before(q.upper.as_ref(), to_terms.lower.as_ref());
        (start_ok && end_ok).then_some(Comparison::Yes)
    }
}
