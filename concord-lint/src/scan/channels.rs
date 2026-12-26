use std::collections::{BTreeMap, BTreeSet};

use syn::visit::Visit;

/// The channel constructors that build a channel without a size limit, as full
/// paths, with the detail a finding reports. `tokio::sync::mpsc::unbounded_channel`
/// keeps the detail the rule reported before (an existing baseline key stays
/// valid); the others share `channel without a size limit`.
fn table() -> Vec<(Vec<String>, &'static str)> {
    [
        ("tokio::sync::mpsc::unbounded_channel", "raw tokio channel"),
        (
            "futures::channel::mpsc::unbounded",
            "channel without a size limit",
        ),
        (
            "futures_channel::mpsc::unbounded",
            "channel without a size limit",
        ),
        ("std::sync::mpsc::channel", "channel without a size limit"),
        (
            "crossbeam::channel::unbounded",
            "channel without a size limit",
        ),
        (
            "crossbeam_channel::unbounded",
            "channel without a size limit",
        ),
        ("flume::unbounded", "channel without a size limit"),
        ("async_channel::unbounded", "channel without a size limit"),
        ("smol::channel::unbounded", "channel without a size limit"),
    ]
    .iter()
    .map(|(path, detail)| (path.split("::").map(str::to_string).collect(), *detail))
    .collect()
}

fn is_relative_head(segment: &str) -> bool {
    matches!(segment, "crate" | "self" | "super")
}

/// The imports and local functions a file names, collected before the visits
/// that check calls: `unbounded` resolves a written path through them.
#[derive(Default)]
pub(super) struct Channels {
    uses: BTreeMap<String, Vec<Vec<String>>>,
    globs: Vec<Vec<String>>,
    local_fns: BTreeSet<String>,
}

impl Channels {
    pub(super) fn collect(file: &syn::File) -> Channels {
        let mut collector = Channels::default();
        collector.visit_file(file);
        collector
    }

    /// Whether a call to `path` with `args` arguments builds a channel without
    /// a size limit, and the detail to report when it does.
    pub(super) fn unbounded(&self, path: &syn::Path, args: usize) -> Option<&'static str> {
        if args != 0 {
            return None;
        }
        let table = table();
        let written: Vec<String> = path
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        let first_in_uses = written
            .first()
            .is_some_and(|name| self.uses.contains_key(name));
        let mut candidates: Vec<Vec<String>> = vec![written.clone()];
        if let Some(head) = written.first() {
            if let Some(mapped) = self.uses.get(head) {
                for full in mapped {
                    let mut candidate = full.clone();
                    candidate.extend(written[1..].iter().cloned());
                    candidates.push(candidate);
                }
            }
        }
        // Expand the first segment again through the uses, at most four times.
        let mut round = 0;
        while round < 4 {
            round += 1;
            let mut grown = Vec::new();
            for candidate in &candidates {
                let head = match candidate.first() {
                    Some(head) => head.clone(),
                    None => continue,
                };
                if let Some(mapped) = self.uses.get(&head) {
                    for full in mapped {
                        if full.first() == Some(&head) {
                            continue;
                        }
                        let mut next = full.clone();
                        next.extend(candidate[1..].iter().cloned());
                        if !candidates.contains(&next) {
                            grown.push(next);
                        }
                    }
                }
            }
            if grown.is_empty() {
                break;
            }
            candidates.extend(grown);
        }
        for candidate in &candidates {
            if let Some((_, detail)) = table.iter().find(|(full, _)| full == candidate) {
                return Some(detail);
            }
            // A relative path (crate/self/super, or a first segment this file
            // does not import) matches as a tail of a table path: this covers
            // `mpsc` arriving through `use super::*`.
            let relative = candidate
                .first()
                .is_some_and(|segment| is_relative_head(segment))
                || !first_in_uses;
            if relative {
                let tail: Vec<String> = candidate
                    .iter()
                    .skip_while(|segment| is_relative_head(segment))
                    .cloned()
                    .collect();
                if tail.len() >= 2 {
                    if let Some((_, detail)) = table.iter().find(|(full, _)| full.ends_with(&tail))
                    {
                        return Some(detail);
                    }
                }
            }
        }
        // A bare name that no use maps and no local function defines arrives
        // through a glob import, or is `unbounded_channel` from any glob.
        if written.len() == 1 {
            let name = &written[0];
            if !self.uses.contains_key(name)
                && !self.local_fns.contains(name)
                && !self.globs.is_empty()
            {
                for (full, detail) in &table {
                    if full.last() == Some(name)
                        && (self.globs.iter().any(|glob| {
                            glob.len() + 1 == full.len()
                                && glob.as_slice() == &full[..full.len() - 1]
                        }) || name == "unbounded_channel")
                    {
                        return Some(detail);
                    }
                }
            }
        }
        None
    }
}

impl<'ast> Visit<'ast> for Channels {
    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        self.walk_use_tree(&item.tree, &mut Vec::new());
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.local_fns.insert(item.sig.ident.to_string());
        syn::visit::visit_item_fn(self, item);
    }
}

impl Channels {
    fn walk_use_tree(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.walk_use_tree(&path.tree, prefix);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let name = name.ident.to_string();
                // `use a::b::{self}` parses as a `Name` leaf with the ident
                // `self`: the module it names is the path before it, under
                // that path's last segment.
                if name == "self" && !prefix.is_empty() {
                    let module = prefix.last().cloned().expect("prefix is not empty");
                    self.uses.entry(module).or_default().push(prefix.clone());
                } else {
                    let mut full = prefix.clone();
                    full.push(name.clone());
                    self.uses.entry(name).or_default().push(full);
                }
            }
            syn::UseTree::Rename(rename) => {
                // `{self as q}` names the path before the leaf under the alias.
                let full = if rename.ident == "self" && !prefix.is_empty() {
                    prefix.clone()
                } else {
                    let mut full = prefix.clone();
                    full.push(rename.ident.to_string());
                    full
                };
                self.uses
                    .entry(rename.rename.to_string())
                    .or_default()
                    .push(full);
            }
            syn::UseTree::Glob(_) => {
                self.globs.push(prefix.clone());
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.walk_use_tree(item, prefix);
                }
            }
        }
    }
}
