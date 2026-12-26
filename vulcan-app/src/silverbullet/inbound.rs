//! The inbound transforms that need the whole pull rather than one page
//! (roadmap SB.5.2): `$anchor`s become Obsidian block ids where the
//! semantics match, and wiki links that Obsidian would resolve differently
//! from SilverBullet are rewritten to the file SilverBullet reaches.
//!
//! They run only for pull routes whose `local_root` lies outside every
//! `[silverbullet]` scope. Inside a scope Vulcan reads pulled pages by
//! SilverBullet's own rules (`vulcan_core::silverbullet`), so nothing needs
//! rewriting, and mirror routes keep links and anchors as written so their
//! pages come back from the vault unchanged. Whatever cannot be converted
//! is kept as written and reported, in the plan as in the run.

use super::SpaceDiagnostic;
use crate::publication::{apply_link_replacements, LinkReplacement};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use vulcan_core::config::LinkResolutionMode;
use vulcan_core::parser::{
    parse_document, parse_document_in_dialect, LinkKind, MarkdownDialect, RawLink,
};
use vulcan_core::resolver::{ResolverDocument, ResolverIndex, ResolverLink};
use vulcan_core::silverbullet::{
    compare_with_obsidian, is_wiki_syntax, page_constructs, page_targets, AnchorHost,
    PageConstructs, RefDetail, SpaceDocument, SpaceLinks, SpaceScope, SpaceScopes, SpaceTarget,
};
use vulcan_core::VaultConfig;

/// What the run knows of one file of the pulled folder.
pub(super) enum PulledFile<'a> {
    /// A page fetched in this run, as the space holds it.
    Fetched(&'a str),
    /// A page this run does not fetch, as the vault holds it now.
    Local(&'a str),
    /// An attachment, or a page that is not UTF-8.
    Other,
}

/// The `$anchor`s of one page that became block ids, and those kept.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct AnchorConversion {
    pub text: String,
    pub converted: BTreeSet<String>,
    /// `(name, why it stayed)`.
    pub kept: Vec<(String, &'static str)>,
}

/// Turns each inline `$name` that ends a paragraph or list item into the
/// Obsidian block id `^name`, which names the same block: SilverBullet
/// anchors the block holding the `$name`, Obsidian the block a trailing
/// `^id` ends. Anchors elsewhere in a line, in headers or tables, in
/// frontmatter or data blocks, inside baked sections, with characters block
/// ids lack (`_`, `/`, `:`), or declared twice in the page stay as written.
pub(super) fn convert_anchors(text: &str) -> AnchorConversion {
    let anchors = page_targets(text).anchors;
    let baked = page_constructs(text).baked_sections;
    let mut counts = HashMap::<&str, usize>::new();
    for anchor in &anchors {
        *counts.entry(anchor.name.as_str()).or_default() += 1;
    }
    let mut conversion = AnchorConversion::default();
    let mut replacements = Vec::new();
    for anchor in &anchors {
        let start = anchor.byte_offset;
        let end = start + 1 + anchor.name.len();
        let line_start = text[..start].rfind('\n').map_or(0, |at| at + 1);
        let line_end = text[end..].find('\n').map_or(text.len(), |at| end + at);
        let before = &text[line_start..start];
        let lead = before.trim_start();
        let why = match anchor.host {
            AnchorHost::Frontmatter => Some("a frontmatter `$ref` names the page"),
            AnchorHost::DataBlock => Some("a data block's `$ref` names an object"),
            AnchorHost::Inline if baked.iter().any(|section| section.body.contains(&start)) => {
                Some("inside a baked section")
            }
            AnchorHost::Inline if lead.starts_with('#') => Some("in a header"),
            AnchorHost::Inline if lead.starts_with('|') => Some("in a table"),
            AnchorHost::Inline
                if !text[end..line_end].trim().is_empty()
                    || !before.ends_with([' ', '\t'])
                    || is_bare_marker(lead.trim_end()) =>
            {
                Some("not at the end of a paragraph or item")
            }
            AnchorHost::Inline
                if !anchor
                    .name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-') =>
            {
                Some("block ids hold only letters, digits, and `-`")
            }
            AnchorHost::Inline if counts[anchor.name.as_str()] > 1 => {
                Some("declared more than once in the page")
            }
            AnchorHost::Inline => None,
        };
        if let Some(why) = why {
            conversion.kept.push((anchor.name.clone(), why));
        } else {
            conversion.converted.insert(anchor.name.clone());
            replacements.push(LinkReplacement {
                start,
                end: start + 1,
                text: "^".to_string(),
            });
        }
    }
    conversion.text = apply_link_replacements(text, replacements);
    conversion
}

/// Whether the text before an anchor is only a list marker or quote, so
/// the anchor would be the block's whole content.
fn is_bare_marker(lead: &str) -> bool {
    let lead = lead.trim_start_matches(['>', ' ']);
    lead.is_empty()
        || matches!(lead, "-" | "*" | "+")
        || lead
            .strip_suffix(['.', ')'])
            .is_some_and(|number| number.chars().all(|digit| digit.is_ascii_digit()))
        || ["- [ ]", "- [x]", "* [ ]", "* [x]"].contains(&lead)
}

/// The pull-wide link model of one run.
pub(super) struct InboundLinks {
    config: VaultConfig,
    mode: LinkResolutionMode,
    space: SpaceLinks,
    obsidian: ResolverIndex,
    /// Each pulled page's anchors that are (or become) block ids.
    block_ids: HashMap<String, BTreeSet<String>>,
}

impl InboundLinks {
    /// The link model of a pull of `remote_root` into `local_root`, or
    /// `None` when `local_root` lies in a `[silverbullet]` scope, where the
    /// vault reads the pages as SilverBullet does. `files` lists every file
    /// of the folder as `(vault path, what the run knows of it)`;
    /// `indexed` holds the vault's indexed documents (none without a
    /// cache), whose resolution Obsidian links get.
    pub(super) fn build(
        config: VaultConfig,
        local_root: &str,
        remote_root: Option<&str>,
        files: &[(String, PulledFile<'_>)],
        indexed: Vec<ResolverDocument>,
    ) -> Option<Self> {
        let folder = local_root.trim_matches('/').to_string();
        let probe = if folder.is_empty() {
            "probe.md".to_string()
        } else {
            format!("{folder}/probe.md")
        };
        if SpaceScopes::from_config(&config).scope_of(&probe).is_some() {
            return None;
        }
        let mut block_ids = HashMap::new();
        let mut anchors = Vec::new();
        for (path, file) in files {
            let names = match file {
                PulledFile::Fetched(text) => {
                    anchors.extend(
                        page_targets(text)
                            .anchors
                            .into_iter()
                            .map(|anchor| (path.clone(), anchor.name)),
                    );
                    convert_anchors(text).converted
                }
                PulledFile::Local(text) => {
                    anchors.extend(
                        page_targets(text)
                            .anchors
                            .into_iter()
                            .map(|anchor| (path.clone(), anchor.name)),
                    );
                    let ids = parse_document(text, &config)
                        .block_refs
                        .into_iter()
                        .map(|block| block.block_id_text)
                        .collect::<BTreeSet<_>>();
                    anchors.extend(ids.iter().map(|id| (path.clone(), id.clone())));
                    ids
                }
                PulledFile::Other => continue,
            };
            block_ids.insert(path.clone(), names);
        }
        let space = SpaceLinks::build(
            SpaceScopes::new(vec![SpaceScope {
                folder,
                space_folder: remote_root
                    .unwrap_or_default()
                    .trim_matches('/')
                    .to_string(),
                route: None,
            }]),
            files
                .iter()
                .map(|(path, _)| SpaceDocument { id: path, path }),
            anchors
                .iter()
                .map(|(path, name)| (path.as_str(), name.as_str())),
        );
        let mut documents = indexed
            .into_iter()
            .map(|document| (document.path.clone(), document))
            .collect::<BTreeMap<_, _>>();
        for (path, _) in files {
            documents
                .entry(path.clone())
                .or_insert_with(|| ResolverDocument {
                    id: path.clone(),
                    path: path.clone(),
                    filename: file_stem(path).to_string(),
                    aliases: Vec::new(),
                });
        }
        let documents = documents
            .into_values()
            .map(|document| ResolverDocument {
                id: document.path.clone(),
                ..document
            })
            .collect::<Vec<_>>();
        Some(Self {
            mode: config.link_resolution,
            config,
            space,
            obsidian: ResolverIndex::build(&documents),
            block_ids,
        })
    }

    /// The vault path Obsidian resolution takes `target` to from `source`.
    fn obsidian(&self, source: &str, target: Option<&str>, kind: LinkKind) -> Option<String> {
        self.obsidian
            .resolve(
                &ResolverLink {
                    source_document_id: source.to_string(),
                    source_path: source.to_string(),
                    target_path_candidate: target.map(str::to_string),
                    link_kind: kind,
                },
                self.mode,
            )
            .resolved_target_id
            .filter(|_| target.is_some())
    }

    /// Converts the anchors of the page bound for `local_path`, then
    /// rewrites its links, reporting both.
    pub(super) fn transform(
        &self,
        remote_path: &str,
        local_path: &str,
        text: &str,
        diagnostics: &mut Vec<SpaceDiagnostic>,
    ) -> String {
        let anchors = convert_anchors(text);
        let report = |kind: &str, message: String| SpaceDiagnostic {
            path: remote_path.to_string(),
            kind: kind.to_string(),
            message,
        };
        if !anchors.converted.is_empty() {
            diagnostics.push(report(
                "anchor",
                format!(
                    "converted {} `$anchor`(s) to block ids: {}",
                    anchors.converted.len(),
                    list(anchors.converted.iter().map(|name| format!("${name}")))
                ),
            ));
        }
        if !anchors.kept.is_empty() {
            diagnostics.push(report(
                "anchor-kept",
                format!(
                    "kept {} `$anchor`(s) as written, which Obsidian does not link to: {}",
                    anchors.kept.len(),
                    list(
                        anchors
                            .kept
                            .iter()
                            .map(|(name, why)| format!("${name} ({why})"))
                    )
                ),
            ));
        }
        let text = anchors.text;
        // Links as SilverBullet reads them: without math, so `$` never
        // swallows a link.
        let parsed = parse_document_in_dialect(&text, &self.config, MarkdownDialect::SilverBullet);
        let constructs = page_constructs(&text);
        let mut replacements = Vec::new();
        let mut kept = Vec::new();
        for link in &parsed.links {
            match self.rewrite_link(local_path, link, &constructs) {
                Ok(Some(replacement)) => replacements.push(replacement),
                Ok(None) => {}
                Err(why) => kept.push(why),
            }
        }
        if !replacements.is_empty() {
            diagnostics.push(report(
                "link",
                format!(
                    "rewrote {} link(s) to the file SilverBullet reaches, which Obsidian resolves differently",
                    replacements.len()
                ),
            ));
        }
        if !kept.is_empty() {
            diagnostics.push(report(
                "link-kept",
                format!(
                    "kept {} link(s) that resolve differently in Obsidian: {}",
                    kept.len(),
                    kept.join("; ")
                ),
            ));
        }
        apply_link_replacements(&text, replacements)
    }

    /// The rewrite of one link of the page bound for `local_path`: `None`
    /// when Obsidian reads it as SilverBullet does (or neither resolves
    /// it), the reason it stays as written when it cannot be translated.
    fn rewrite_link(
        &self,
        local_path: &str,
        link: &RawLink,
        constructs: &PageConstructs,
    ) -> Result<Option<LinkReplacement>, String> {
        if !matches!(
            link.link_kind,
            LinkKind::Wikilink | LinkKind::Embed | LinkKind::Markdown
        ) || constructs.in_directive(link.byte_offset)
        {
            return Ok(None);
        }
        let Some(resolution) = self.space.resolve_raw(local_path, link) else {
            return Ok(None);
        };
        let obsidian = self.obsidian(
            local_path,
            link.target_path_candidate.as_deref(),
            link.link_kind,
        );
        let SpaceTarget::Resolved { vault_path, .. } = &resolution.target else {
            if let Some(disagreement) = compare_with_obsidian(&resolution, obsidian.as_deref()) {
                return Err(disagreement.message(&link.raw_text));
            }
            return Ok(None);
        };
        let reference = resolution.reference.as_ref();
        let detail = match reference.and_then(|reference| reference.detail.as_ref()) {
            None => String::new(),
            Some(RefDetail::Header(header)) => format!("#{header}"),
            Some(RefDetail::Anchor(name))
                if self
                    .block_ids
                    .get(vault_path)
                    .is_some_and(|ids| ids.contains(name)) =>
            {
                format!("#^{name}")
            }
            Some(RefDetail::Anchor(name)) => {
                return Err(format!(
                    "`{}` names `${name}`, which stays an anchor Obsidian does not link to",
                    link.raw_text
                ));
            }
            Some(RefDetail::Position(_) | RefDetail::LineColumn { .. }) => {
                return Err(format!(
                    "`{}` names a position in the page, which Obsidian links cannot",
                    link.raw_text
                ));
            }
        };
        let anchored = matches!(
            reference.and_then(|reference| reference.detail.as_ref()),
            Some(RefDetail::Anchor(_))
        );
        if !anchored && obsidian.as_deref() == Some(vault_path.as_str()) {
            return Ok(None);
        }
        let in_baked = constructs
            .baked_sections
            .iter()
            .any(|section| section.body.contains(&link.byte_offset));
        if in_baked || !is_wiki_syntax(&link.raw_text) || link.raw_text.contains("\\|") {
            let why = if in_baked {
                "inside a baked section"
            } else if link.raw_text.contains("\\|") {
                "an escaped `|` in a table"
            } else {
                "a Markdown link"
            };
            return Err(format!(
                "`{}` reaches {vault_path} in SilverBullet but {} in Obsidian; kept as written ({why})",
                link.raw_text,
                obsidian.as_deref().unwrap_or("nothing")
            ));
        }
        let embed = link.raw_text.starts_with('!');
        let inner = link
            .raw_text
            .trim_start_matches('!')
            .strip_prefix("[[")
            .and_then(|inner| inner.strip_suffix("]]"))
            .unwrap_or_default();
        let (destination, alias) = match inner.split_once('|') {
            Some((destination, alias)) => (destination, Some(alias)),
            None => (inner, None),
        };
        let written_page = destination
            .trim_start_matches('^')
            .split(['#', '$', '@'])
            .next()
            .unwrap_or_default();
        let page = self.page_text(local_path, vault_path, written_page, link.link_kind);
        // The written target shows as before, but a `$` would open
        // math in Obsidian: `Page$name` shows as `Page#name`.
        let alias = match (alias, embed) {
            (Some(alias), _) => format!("|{alias}"),
            (None, false) => {
                format!("|{}", destination.replace('$', "#").trim_start_matches('#'))
            }
            (None, true) => String::new(),
        };
        Ok(Some(LinkReplacement {
            start: link.byte_offset,
            end: link.byte_offset + link.raw_text.len(),
            text: format!("{}[[{page}{detail}{alias}]]", if embed { "!" } else { "" }),
        }))
    }
    /// The page part of a rewritten link from `local_path` to `vault_path`:
    /// empty for the page itself; the page as written, else its bare name,
    /// when Obsidian takes either there; else the full vault path, which it
    /// always does.
    fn page_text(
        &self,
        local_path: &str,
        vault_path: &str,
        written_page: &str,
        kind: LinkKind,
    ) -> String {
        if vault_path == local_path {
            return String::new();
        }
        let full = vault_path.strip_suffix(".md").unwrap_or(vault_path);
        let bare = full.rsplit_once('/').map_or(full, |(_, name)| name);
        [written_page, bare]
            .into_iter()
            .find(|candidate| {
                !candidate.is_empty()
                    && self.obsidian(local_path, Some(candidate), kind).as_deref()
                        == Some(vault_path)
            })
            .unwrap_or(full)
            .to_string()
    }
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit_once('/').map_or(path, |(_, name)| name);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

fn list(items: impl Iterator<Item = String>) -> String {
    items.collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_ending_blocks_become_block_ids_and_the_rest_stay() {
        let text = "---\n$ref: page-anchor\n---\n\
            A paragraph $para\n\
            - item $item-1\n\
            - [ ] task $task\n\
            # Header $head\n\
            Mid $mid line\n\
            Under_score $under_score\n\
            Twice $twice\n\
            Again $twice\n\
            - $bare\n\
            `$code` stays\n\
            <!--#lua query-->\nbaked $baked\n<!--/lua-->\n";
        let conversion = convert_anchors(text);
        assert_eq!(
            conversion.converted,
            ["item-1", "para", "task"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );
        assert!(conversion
            .text
            .contains("A paragraph ^para\n- item ^item-1\n- [ ] task ^task\n"));
        assert!(conversion.text.contains("# Header $head\nMid $mid line\n"));
        assert!(conversion.text.contains("baked $baked\n"));
        let kept = conversion
            .kept
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            kept,
            [
                "page-anchor",
                "head",
                "mid",
                "under_score",
                "twice",
                "twice",
                "bare",
                "baked"
            ]
        );
        // Unchanged text, nothing reported.
        assert_eq!(convert_anchors("plain\n").text, "plain\n");
    }

    fn model(files: &[(&str, PulledFile<'_>)], indexed: &[&str]) -> InboundLinks {
        let files = files
            .iter()
            .map(|(path, file)| {
                (
                    (*path).to_string(),
                    match file {
                        PulledFile::Fetched(text) => PulledFile::Fetched(text),
                        PulledFile::Local(text) => PulledFile::Local(text),
                        PulledFile::Other => PulledFile::Other,
                    },
                )
            })
            .collect::<Vec<_>>();
        let indexed = indexed
            .iter()
            .map(|path| ResolverDocument {
                id: format!("id-{path}"),
                path: (*path).to_string(),
                filename: file_stem(path).to_string(),
                aliases: Vec::new(),
            })
            .collect();
        InboundLinks::build(
            VaultConfig::default(),
            "Imported",
            Some("Garden"),
            &files,
            indexed,
        )
        .expect("outside every scope")
    }

    #[test]
    fn links_only_silverbullet_resolves_are_rewritten_and_agreeing_ones_stay() {
        let index =
            "[[Garden/Projects/Plan]] [[Plan]] [[Notes]] [[Notes|n]] ![[Garden/media/img.png]]\n\
            [[Plan$goal]] [[$goal]] [[Plan$mid]] [[Plan@12]] [[Plan#Steps]] [[Gone]]\n\
            [up](../Elsewhere.md) ${query[[Plan]]}\n";
        let plan = "# Steps\nThe goal $goal\nA $mid anchor\n";
        let files = [
            ("Imported/Index.md", PulledFile::Fetched(index)),
            ("Imported/Projects/Plan.md", PulledFile::Fetched(plan)),
            ("Imported/Notes.md", PulledFile::Local("notes\n")),
            ("Imported/media/img.png", PulledFile::Other),
        ];
        // Outside the folder, an old `Garden/Projects/Plan.md` is what
        // Obsidian takes the full space path to; names stay unique enough.
        let links = model(
            &files,
            &[
                "Archive/Notes.md",
                "Elsewhere.md",
                "Garden/Projects/Plan.md",
            ],
        );
        let mut diagnostics = Vec::new();
        let output = links.transform(
            "Garden/Index.md",
            "Imported/Index.md",
            index,
            &mut diagnostics,
        );
        // A folder-qualified link matches only paths that end with it (the
        // shared rule since 1.8), so Obsidian finds no `Garden/media/img.png`
        // and the embed is rewritten to the file SilverBullet reaches.
        assert_eq!(
            output,
            "[[Plan|Garden/Projects/Plan]] [[Plan]] [[Notes]] [[Notes|n]] ![[img.png]]\n\
            [[Plan#^goal|Plan#goal]] [[Plan#^goal|goal]] [[Plan$mid]] [[Plan@12]] [[Plan#Steps]] [[Gone]]\n\
            [up](../Elsewhere.md) ${query[[Plan]]}\n"
        );
        let kinds = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kinds, ["link", "link-kept"]);
        assert!(diagnostics[1].message.contains("`[[Plan$mid]]`"));
        assert!(diagnostics[1].message.contains("`[[Plan@12]]`"));
        assert!(diagnostics[1].message.contains("`[up](../Elsewhere.md)`"));

        let mut diagnostics = Vec::new();
        let plan_out = links.transform(
            "Garden/Projects/Plan.md",
            "Imported/Projects/Plan.md",
            plan,
            &mut diagnostics,
        );
        assert_eq!(plan_out, "# Steps\nThe goal ^goal\nA $mid anchor\n");
        assert_eq!(diagnostics[0].kind, "anchor");
        assert_eq!(diagnostics[1].kind, "anchor-kept");
    }

    #[test]
    fn scoped_local_roots_need_no_link_model() {
        let mut config = VaultConfig::default();
        config.silverbullet.spaces = vec!["Imported".to_string()];
        assert!(InboundLinks::build(config, "Imported", None, &[], Vec::new()).is_none());
    }
}
