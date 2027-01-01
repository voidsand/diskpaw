//! Prune the subtree for the canvas. Expand large directories first to spend the node budget on the largest areas.
//! Group omitted children under Other so their combined area still matches the parent.

use std::collections::BinaryHeap;

use serde::Serialize;

use super::{category, dir_total, extension, meta_size, size_of, SizeMode, META_NAME};
use crate::engine::volume::{VolumeIndex, F_HARDLINK, F_HIDDEN_META};

pub const DEFAULT_NODES: usize = 3000;
pub const MAX_NODES: usize = 5000;
/// Maximum depth relative to the root
const MAX_DEPTH: u8 = 12;
/// Group entries smaller than this fraction of the root.
const MIN_SHARE: u64 = 2000; // 0.05%

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_OTHER: u8 = 2;
pub const KIND_META: u8 = 3;

/// Columnar storage reduces IPC payloads. The root is at index 0 and parents precede children.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreemapData {
    /// Parent index, 0 for the root
    pub parent: Vec<u32>,
    /// Zero for Other and metadata nodes, which have no actions
    pub entry_id: Vec<u32>,
    pub size: Vec<u64>,
    pub kind: Vec<u8>,
    /// File category index (see `CATEGORIES`)
    pub category: Vec<u8>,
    pub name: Vec<String>,
}

impl TreemapData {
    pub fn len(&self) -> usize {
        self.size.len()
    }

    pub fn is_empty(&self) -> bool {
        self.size.is_empty()
    }

    fn push(
        &mut self,
        parent: u32,
        entry_id: u32,
        size: u64,
        kind: u8,
        category: u8,
        name: String,
    ) {
        self.parent.push(parent);
        self.entry_id.push(entry_id);
        self.size.push(size);
        self.kind.push(kind);
        self.category.push(category);
        self.name.push(name);
    }
}

/// `dir` must be a live directory.
pub fn build(v: &VolumeIndex, dir: u32, mode: SizeMode, max_nodes: usize) -> TreemapData {
    let max_nodes = max_nodes.clamp(1, MAX_NODES);
    let total = dir_total(v, dir, mode);
    let threshold = (total / MIN_SHARE).max(1);
    let mut data = TreemapData::default();
    let root_name = if dir == 0 {
        v.root.to_string_lossy().into_owned()
    } else {
        v.name(dir).to_string_lossy().into_owned()
    };
    data.push(0, dir, total, KIND_DIR, 0, root_name);

    // (size, node index, depth) expands the largest directory first.
    let mut queue = BinaryHeap::from([(total, 0u32, 0u8)]);
    while let Some((size, node, depth)) = queue.pop() {
        let id = data.entry_id[node as usize];
        let meta = meta_size(v, id, mode);
        let mut children: Vec<(u64, u32)> = v
            .children(id)
            .filter(|&c| v.hot(c).flags & (F_HIDDEN_META | F_HARDLINK) == 0)
            .map(|c| (size_of(v, c, mode), c))
            .filter(|&(s, _)| s >= threshold)
            .collect();
        children.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        // Reserve one slot each for Other and metadata.
        let room = max_nodes.saturating_sub(data.len() + 2);
        children.truncate(room);
        if children.is_empty() && meta < threshold {
            continue;
        }
        let mut shown = 0;
        for (child_size, child) in children {
            let is_dir = v.is_dir(child);
            let at = data.len() as u32;
            let kind = if is_dir { KIND_DIR } else { KIND_FILE };
            let class = if is_dir {
                0
            } else {
                category(extension(v.lower_name(child))) as u8
            };
            let name = v.name(child).to_string_lossy().into_owned();
            data.push(node, child, child_size, kind, class, name);
            shown += child_size;
            if is_dir && depth + 1 < MAX_DEPTH {
                queue.push((child_size, at, depth + 1));
            }
        }
        if meta >= threshold && data.len() < max_nodes {
            data.push(node, 0, meta, KIND_META, 0, META_NAME.into());
            shown += meta;
        }
        let other = size.saturating_sub(shown);
        if other > 0 && data.len() < max_nodes {
            data.push(node, 0, other, KIND_OTHER, 0, String::new());
        }
    }
    data
}
