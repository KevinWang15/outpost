//! Builds a hierarchical filesystem-first directory tree from discovered history items,
//! rolling up disk sizes, file counts, and semantic DB indexing stats at every directory level.

use crate::model::{HistoryItem, TreeNode, TreeNodeKind, TreeStats};
use std::collections::BTreeMap;
use std::path::{Component, Path};

#[derive(Default)]
struct DirBuilder {
    name: String,
    path: String,
    dirs: BTreeMap<String, DirBuilder>,
    files: Vec<HistoryItem>,
}

/// Build a clean filesystem tree rooted at each store root (e.g. `/root/.codex`, `/root/.claude`,
/// `/root/.gemini`, etc.), preserving real directory structure underneath while collapsing
/// trivial single-directory wrappers that have no sibling files.
pub fn build_filesystem_tree(items: &[HistoryItem], dir_prefix: &str) -> Vec<TreeNode> {
    let mut roots: BTreeMap<String, DirBuilder> = BTreeMap::new();

    for item in items {
        let home = item.home.trim_end_matches(['/', '\\']);
        let base_home = if home.is_empty() { "/" } else { home };
        let root_key = match item.machine_label.as_deref() {
            Some(lbl) if !lbl.is_empty() => format!("[{lbl}] {base_home}"),
            _ => base_home.to_owned(),
        };

        let root_builder = roots.entry(root_key.clone()).or_insert_with(|| DirBuilder {
            name: root_key.clone(),
            path: root_key.clone(),
            dirs: BTreeMap::new(),
            files: Vec::new(),
        });

        let norm_home = base_home.replace('\\', "/");
        let norm_path = item.path.replace('\\', "/");
        let rel = Path::new(&norm_path)
            .strip_prefix(Path::new(&norm_home))
            .ok();

        let segments: Vec<String> = match rel {
            Some(r) => r
                .components()
                .filter_map(|c| match c {
                    Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect(),
            None => vec![
                Path::new(&norm_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| item.path.clone()),
            ],
        };

        let sep = if base_home.contains('\\') { '\\' } else { '/' };
        if segments.len() <= 1 {
            root_builder.files.push(item.clone());
        } else {
            let mut cur = root_builder;
            let mut cur_path = root_key.clone();
            for seg in &segments[..segments.len() - 1] {
                if !cur_path.ends_with('/') && !cur_path.ends_with('\\') {
                    cur_path.push(sep);
                }
                cur_path.push_str(seg);
                let next_path = cur_path.clone();
                cur = cur.dirs.entry(seg.clone()).or_insert_with(|| DirBuilder {
                    name: seg.clone(),
                    path: next_path,
                    dirs: BTreeMap::new(),
                    files: Vec::new(),
                });
            }
            cur.files.push(item.clone());
        }
    }

    let mut nodes: Vec<TreeNode> = roots
        .into_values()
        .map(|builder| finalize_dir(builder, true, dir_prefix))
        .collect();

    sort_nodes_by_size_desc(&mut nodes);
    nodes
}

fn finalize_dir(builder: DirBuilder, is_root: bool, dir_prefix: &str) -> TreeNode {
    let mut children: Vec<TreeNode> = Vec::new();
    let mut stats = TreeStats::default();
    let mut tool_set: Option<Option<(String, String)>> = None;

    let mut track_tool = |t: Option<&str>, label: Option<&str>| {
        let candidate = t.map(|id| (id.to_owned(), label.unwrap_or(id).to_owned()));
        match (&tool_set, candidate) {
            (None, c) => tool_set = Some(c),
            (Some(Some((cur, _))), Some((next, _))) if cur == &next => {}
            _ => tool_set = Some(None),
        }
    };

    for sub in builder.dirs.into_values() {
        let child = finalize_dir(sub, false, dir_prefix);
        stats.merge(&child.stats);
        track_tool(child.tool.as_deref(), child.tool_label.as_deref());
        children.push(child);
    }

    for item in builder.files {
        let mut leaf_stats = TreeStats::default();
        leaf_stats.add_item(&item);
        stats.merge(&leaf_stats);
        track_tool(Some(&item.tool), Some(&item.tool_label));
        let norm_item_path = item.path.replace('\\', "/");
        let leaf_name = Path::new(&norm_item_path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| item.path.clone());
        children.push(TreeNode {
            id: item.id.clone(),
            name: leaf_name,
            path: item.path.clone(),
            kind: TreeNodeKind::File,
            tool: Some(item.tool.clone()),
            tool_label: Some(item.tool_label.clone()),
            stats: leaf_stats,
            item: Some(item),
            children: Vec::new(),
        });
    }

    // Compact single-child intermediate directory chains (except store roots) such as
    // `<uuid>/.system_generated/logs` -> `<uuid>/.system_generated/logs` for snappy browsing.
    if !is_root && children.len() == 1 && children[0].kind == TreeNodeKind::Directory {
        let mut only = children.pop().unwrap();
        only.name = format!("{}/{}", builder.name, only.name);
        return only;
    }

    sort_nodes_by_size_desc(&mut children);

    let (tool, tool_label) = match tool_set.flatten() {
        Some((t, l)) => (Some(t), Some(l)),
        None => (None, None),
    };

    TreeNode {
        id: format!("{dir_prefix}:{}", builder.path),
        name: builder.name,
        path: builder.path,
        kind: TreeNodeKind::Directory,
        tool,
        tool_label,
        stats,
        item: None,
        children,
    }
}

fn sort_nodes_by_size_desc(nodes: &mut [TreeNode]) {
    nodes.sort_by(|a, b| {
        b.stats
            .total_disk_bytes
            .cmp(&a.stats.total_disk_bytes)
            .then_with(|| b.stats.db_estimated_bytes.cmp(&a.stats.db_estimated_bytes))
            .then_with(|| a.name.cmp(&b.name))
    });
}
