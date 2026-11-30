//! Disk space map: scan a drive / folder on a background-mode worker (FindFirstFileEx with
//! large fetch, cancellable, streams progress, never follows reparse points), build a size
//! tree, list the largest files and find duplicates (≥ 50 MB, size then SHA-256).
//!
//! Files under [`FILE_NODE_MIN`] are folded into one "smaller files" node per folder, which
//! keeps a full-drive tree small. The GPUI view reads the state with [`with_state`] and awaits
//! [`SIGNAL`].

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::bigitems::{self, DupGroup, DUP_MIN};
use crate::fsutil::{self, cancelled, list, Cancel};
use crate::layout::{squarify, Rect};
use crate::proc;
use crate::safety;
use crate::signal::Signal;
use kinora_shell_core::{tr, trf};

/// Files smaller than this are grouped per folder.
pub const FILE_NODE_MIN: u64 = 1 << 20;
/// Entries in the "largest files" list.
pub const LARGEST: usize = 300;
/// "No parent".
pub const NONE: u32 = u32::MAX;

/// Bumped on every state change.
pub static SIGNAL: Signal = Signal::new();

/// Node kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    /// Folder.
    Dir,
    /// File (≥ [`FILE_NODE_MIN`]).
    File,
    /// The smaller files of a folder, folded together (`files` = how many).
    Rest,
}

/// One tree node.
#[derive(Clone, Debug)]
pub struct Node {
    /// Name (the full root path for the root).
    pub name: Box<str>,
    /// Size of everything below.
    pub size: u64,
    /// Number of files below.
    pub files: u64,
    /// Parent id ([`NONE`] for the root).
    pub parent: u32,
    /// Kind.
    pub kind: NodeKind,
    /// Children, largest first.
    pub children: Vec<u32>,
}

/// A scanned tree. Node 0 is the root.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    /// Nodes (a parent always comes before its children).
    pub nodes: Vec<Node>,
    /// Scanned folder.
    pub root: PathBuf,
    /// Cancelled before the end.
    pub partial: bool,
    /// Folders that could not be read.
    pub unreadable: u64,
    /// Largest files (size, node), largest first.
    pub largest: Vec<(u64, u32)>,
    /// Files ≥ 50 MB (duplicate candidates).
    pub dup_candidates: Vec<(u64, u32)>,
}

impl Tree {
    /// Node by id.
    pub fn node(&self, id: u32) -> &Node {
        &self.nodes[id as usize]
    }
    /// Full path of a node (a "smaller files" node maps to its folder).
    pub fn path(&self, id: u32) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = id;
        while cur != NONE {
            let n = self.node(cur);
            if cur == 0 {
                break;
            }
            if n.kind != NodeKind::Rest {
                parts.push(n.name.as_ref());
            }
            cur = n.parent;
        }
        let mut p = self.root.clone();
        for s in parts.iter().rev() {
            p.push(s);
        }
        p
    }
    /// Root → … → id.
    pub fn chain(&self, id: u32) -> Vec<u32> {
        let mut v = Vec::new();
        let mut cur = id;
        while cur != NONE && (cur as usize) < self.nodes.len() {
            v.push(cur);
            cur = self.node(cur).parent;
        }
        v.reverse();
        v
    }
    /// Is `id` (or an ancestor) `anc`?
    pub fn within(&self, id: u32, anc: u32) -> bool {
        let mut cur = id;
        while cur != NONE {
            if cur == anc {
                return true;
            }
            cur = self.node(cur).parent;
        }
        false
    }
    /// Detach a node (after it was recycled) and subtract its size from its ancestors.
    pub fn remove(&mut self, id: u32) {
        if id == 0 || id as usize >= self.nodes.len() {
            return;
        }
        let (size, files, parent) = {
            let n = self.node(id);
            (n.size, n.files, n.parent)
        };
        if parent != NONE {
            self.nodes[parent as usize].children.retain(|c| *c != id);
        }
        let mut cur = parent;
        while cur != NONE {
            let n = &mut self.nodes[cur as usize];
            n.size = n.size.saturating_sub(size);
            n.files = n.files.saturating_sub(files);
            cur = n.parent;
        }
        self.nodes[id as usize].parent = NONE;
        self.resort_children(parent);
        let removed: Vec<(u64, u32)> = std::mem::take(&mut self.largest);
        self.largest = removed.into_iter().filter(|(_, n)| *n != id && self.attached(*n)).collect();
        let d: Vec<(u64, u32)> = std::mem::take(&mut self.dup_candidates);
        self.dup_candidates = d.into_iter().filter(|(_, n)| *n != id && self.attached(*n)).collect();
    }
    /// Node of a path inside this tree (exact names, as scanned), `None` when not found.
    pub fn find(&self, p: &Path) -> Option<u32> {
        if self.nodes.is_empty() {
            return None;
        }
        let rel = p.strip_prefix(&self.root).ok()?;
        let mut cur = 0u32;
        for part in rel.components() {
            let name = part.as_os_str().to_string_lossy();
            cur = *self.node(cur).children.iter().find(|c| {
                let n = self.node(**c);
                n.kind != NodeKind::Rest && n.name.eq_ignore_ascii_case(&name)
            })?;
        }
        Some(cur)
    }

    /// A file was measured again (e.g. `hiberfil.sys` after a hibernation change): update its
    /// node, add it when it is new (under an already scanned folder) or detach it when it is
    /// gone (`size` = `None`). Folder sizes and the largest-files list follow.
    pub fn set_file_size(&mut self, path: &Path, size: Option<u64>) {
        match (self.find(path), size) {
            (Some(id), None) => self.remove(id),
            (Some(id), Some(new)) => {
                if self.node(id).kind != NodeKind::File {
                    return;
                }
                let old = self.node(id).size;
                let mut cur = id;
                while cur != NONE {
                    let n = &mut self.nodes[cur as usize];
                    n.size = (n.size + new).saturating_sub(old);
                    cur = n.parent;
                }
                for list in [&mut self.largest, &mut self.dup_candidates] {
                    for e in list.iter_mut() {
                        if e.1 == id {
                            e.0 = new;
                        }
                    }
                    list.sort_by_key(|e| Reverse(e.0));
                }
                self.dup_candidates.retain(|e| e.0 >= DUP_MIN);
                self.resort_children(self.node(id).parent);
            }
            (None, Some(new)) if new >= FILE_NODE_MIN => {
                let (Some(parent), Some(name)) = (path.parent().and_then(|p| self.find(p)), path.file_name()) else { return };
                if self.node(parent).kind != NodeKind::Dir || !self.attached(parent) {
                    return;
                }
                let id = self.nodes.len() as u32;
                self.nodes.push(Node { name: name.to_string_lossy().into(), size: new, files: 1, parent, kind: NodeKind::File, children: vec![] });
                self.nodes[parent as usize].children.push(id);
                let mut cur = parent;
                while cur != NONE {
                    let n = &mut self.nodes[cur as usize];
                    n.size += new;
                    n.files += 1;
                    cur = n.parent;
                }
                self.resort_children(parent);
                self.largest.push((new, id));
                self.largest.sort_by_key(|e| Reverse(e.0));
                self.largest.truncate(LARGEST);
                if new >= DUP_MIN {
                    self.dup_candidates.push((new, id));
                    self.dup_candidates.sort_by_key(|e| Reverse(e.0));
                }
            }
            _ => {}
        }
    }

    /// A folder that was only partly recycled was measured again: set its size and fix its
    /// ancestors (only ever shrinks).
    pub fn shrink_dir(&mut self, id: u32, bytes: u64) {
        if id as usize >= self.nodes.len() || self.node(id).kind != NodeKind::Dir || bytes >= self.node(id).size {
            return;
        }
        let delta = self.node(id).size - bytes;
        let mut cur = id;
        while cur != NONE {
            let n = &mut self.nodes[cur as usize];
            n.size = n.size.saturating_sub(delta);
            cur = n.parent;
        }
        self.resort_children(self.node(id).parent);
    }

    /// Sizes changed from `id` up to the root: keep every folder on the way largest first.
    fn resort_children(&mut self, id: u32) {
        let mut cur = id;
        while cur != NONE {
            let mut ch = std::mem::take(&mut self.nodes[cur as usize].children);
            ch.sort_by_key(|c| Reverse(self.nodes[*c as usize].size));
            self.nodes[cur as usize].children = ch;
            cur = self.nodes[cur as usize].parent;
        }
    }

    fn attached(&self, id: u32) -> bool {
        let mut cur = id;
        while cur != 0 {
            let p = self.node(cur).parent;
            if p == NONE {
                return false;
            }
            cur = p;
        }
        true
    }
}

/// Scan progress.
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    /// Files seen.
    pub files: u64,
    /// Folders seen.
    pub dirs: u64,
    /// Bytes seen.
    pub bytes: u64,
}

/// Build the size tree of `root` (blocking). Never follows reparse points.
pub fn scan_tree(root: &Path, cancel: Option<&Cancel>, progress: &mut dyn FnMut(Progress, &Path)) -> Tree {
    let root = fsutil::trim_sep(root);
    let mut t = Tree { root: root.clone(), ..Default::default() };
    t.nodes.push(Node { name: root.display().to_string().into(), size: 0, files: 0, parent: NONE, kind: NodeKind::Dir, children: vec![] });
    let mut pr = Progress::default();
    let mut stack: Vec<(PathBuf, u32)> = vec![(root.clone(), 0)];
    let mut last = Instant::now();
    if fsutil::attributes(&root).map(|a| a & fsutil::A_REPARSE != 0 && !fsutil::is_drive_root(&root)).unwrap_or(true) {
        return t; // a linked (or missing) root is never followed
    }
    while let Some((dir, id)) = stack.pop() {
        if cancelled(cancel) {
            t.partial = true;
            break;
        }
        pr.dirs += 1;
        let it = match list(&dir) {
            Ok(it) => it,
            Err(fsutil::ListError::Empty) => continue,
            Err(_) => {
                t.unreadable += 1;
                continue;
            }
        };
        let (mut rest_size, mut rest_count) = (0u64, 0u64);
        for e in it {
            if e.is_reparse() {
                continue; // junctions, symlinks, mount points: never followed or counted
            }
            if e.is_dir() {
                let nid = t.nodes.len() as u32;
                t.nodes.push(Node { name: e.name.to_string_lossy().into(), size: 0, files: 0, parent: id, kind: NodeKind::Dir, children: vec![] });
                t.nodes[id as usize].children.push(nid);
                stack.push((dir.join(&e.name), nid));
                continue;
            }
            pr.files += 1;
            pr.bytes += e.size;
            if e.size >= FILE_NODE_MIN {
                let nid = t.nodes.len() as u32;
                t.nodes.push(Node { name: e.name.to_string_lossy().into(), size: e.size, files: 1, parent: id, kind: NodeKind::File, children: vec![] });
                t.nodes[id as usize].children.push(nid);
            } else {
                rest_size += e.size;
                rest_count += 1;
            }
        }
        if rest_count > 0 {
            let nid = t.nodes.len() as u32;
            t.nodes.push(Node { name: "".into(), size: rest_size, files: rest_count, parent: id, kind: NodeKind::Rest, children: vec![] });
            t.nodes[id as usize].children.push(nid);
        }
        if pr.dirs % 64 == 0 && last.elapsed() > Duration::from_millis(120) {
            last = Instant::now();
            progress(pr, &dir);
        }
    }
    // sizes: children always come after their parent
    for i in (1..t.nodes.len()).rev() {
        let (s, f, p) = (t.nodes[i].size, t.nodes[i].files, t.nodes[i].parent);
        let pn = &mut t.nodes[p as usize];
        pn.size += s;
        pn.files += f;
    }
    for i in 0..t.nodes.len() {
        let mut ch = std::mem::take(&mut t.nodes[i].children);
        ch.sort_by_key(|c| Reverse(t.nodes[*c as usize].size));
        t.nodes[i].children = ch;
    }
    let mut files: Vec<(u64, u32)> = t.nodes.iter().enumerate().filter(|(_, n)| n.kind == NodeKind::File).map(|(i, n)| (n.size, i as u32)).collect();
    files.sort_by_key(|f| Reverse(f.0));
    t.dup_candidates = files.iter().copied().filter(|f| f.0 >= DUP_MIN).collect();
    files.truncate(LARGEST);
    t.largest = files;
    progress(pr, &root);
    t
}

/// One treemap tile.
#[derive(Clone, Copy, Debug)]
pub struct Tile {
    /// Node.
    pub id: u32,
    /// Where (in the coordinates of the rectangle passed to [`tiles`]).
    pub rect: Rect,
    /// Nesting depth (0 = child of the shown node).
    pub depth: u8,
    /// Kind.
    pub kind: NodeKind,
    /// Index of the depth-0 ancestor among the shown node's children (for colours).
    pub top: u16,
    /// Room for a label on top (folder header).
    pub header: bool,
}

/// Header height of labelled folder tiles.
pub const HEADER: f32 = 15.0;

/// Nested squarified layout of `node`'s children inside `r`, `max_depth` levels deep,
/// skipping tiles smaller than `min_side`, at most `max_tiles` tiles.
pub fn tiles(tree: &Tree, node: u32, r: Rect, max_depth: u8, min_side: f32, max_tiles: usize) -> Vec<Tile> {
    let mut out = Vec::new();
    #[allow(clippy::too_many_arguments)]
    fn go(tree: &Tree, node: u32, r: Rect, depth: u8, top: Option<u16>, max_depth: u8, min_side: f32, max_tiles: usize, out: &mut Vec<Tile>) {
        let ch: Vec<u32> = tree.node(node).children.iter().copied().filter(|c| tree.node(*c).size > 0).collect();
        let vals: Vec<f64> = ch.iter().map(|c| tree.node(*c).size as f64).collect();
        let rects = squarify(&vals, r);
        for (k, (c, rc)) in ch.iter().zip(rects).enumerate() {
            if out.len() >= max_tiles {
                return;
            }
            if rc.w < min_side || rc.h < min_side {
                continue;
            }
            let n = tree.node(*c);
            let t = top.unwrap_or(k.min(u16::MAX as usize) as u16);
            let header = n.kind == NodeKind::Dir && rc.w > 56.0 && rc.h > 40.0;
            out.push(Tile { id: *c, rect: rc, depth, kind: n.kind, top: t, header });
            if n.kind == NodeKind::Dir && depth + 1 < max_depth && rc.w > 20.0 && rc.h > 20.0 {
                let mut inner = rc.inset(2.0);
                if header {
                    inner.y += HEADER - 2.0;
                    inner.h = (inner.h - HEADER + 2.0).max(0.0);
                }
                go(tree, *c, inner, depth + 1, Some(t), max_depth, min_side, max_tiles, out);
            }
        }
    }
    go(tree, node, r, 0, None, max_depth, min_side, max_tiles, &mut out);
    out
}

// ---- shared state + commands ---------------------------------------------------------------------

/// Everything the disk map view shows.
#[derive(Default)]
pub struct MapState {
    /// A scan is running.
    pub scanning: bool,
    /// Folder being / last scanned.
    pub root: Option<PathBuf>,
    /// Live progress.
    pub progress: Progress,
    /// Folder being read.
    pub current: String,
    /// Finished tree.
    pub tree: Option<Tree>,
    /// Increments with every new tree (node ids are only valid within one).
    pub tree_gen: u64,
    /// Duplicate groups of the current tree.
    pub dups: Vec<DupGroup>,
    /// Duplicate search running.
    pub dup_running: bool,
    /// Duplicate search finished.
    pub dup_done: bool,
    /// Status line (translated).
    pub status: String,
    /// A recycle is running.
    pub recycling: bool,
    /// Result of the last recycle (see [`recycle_paths`]).
    pub last_batch: Option<BatchResult>,
    /// Increments when `last_batch` changes.
    pub batch_gen: u64,
    /// Hibernation state, read after each scan and hibernation change.
    pub hiber: Option<bigitems::HiberState>,
    /// A hibernation change is running.
    pub hiber_busy: bool,
}

static STATE: LazyLock<Mutex<MapState>> = LazyLock::new(|| Mutex::new(MapState::default()));
static CANCEL: LazyLock<Mutex<Arc<Cancel>>> = LazyLock::new(|| Mutex::new(Arc::new(Cancel::new(false))));

/// Read the state.
pub fn with_state<R>(f: impl FnOnce(&MapState) -> R) -> R {
    f(&STATE.lock())
}

fn update(f: impl FnOnce(&mut MapState)) {
    f(&mut STATE.lock());
    SIGNAL.bump();
}

fn new_cancel() -> Arc<Cancel> {
    let mut c = CANCEL.lock();
    c.store(true, Ordering::SeqCst); // stop anything older
    *c = Arc::new(Cancel::new(false));
    c.clone()
}

/// Cancel the running scan / duplicate search.
pub fn cancel() {
    CANCEL.lock().store(true, Ordering::SeqCst);
}

/// Scan `root` (drive or folder) on a background-mode worker.
pub fn scan(root: PathBuf) {
    if with_state(|s| s.scanning) {
        return;
    }
    let cancel = new_cancel();
    update(|s| {
        s.scanning = true;
        s.root = Some(root.clone());
        s.progress = Progress::default();
        s.current.clear();
        s.status = tr("Scanning…");
        s.dups.clear();
        s.dup_done = false;
        s.dup_running = false;
    });
    let _ = std::thread::Builder::new().name("kinora-diskmap".into()).spawn(move || {
        let _bg = proc::Background::enter();
        let t0 = Instant::now();
        let tree = scan_tree(&root, Some(&cancel), &mut |p, dir| {
            let d = dir.display().to_string();
            update(|s| {
                s.progress = p;
                s.current = d;
            })
        });
        let secs = t0.elapsed().as_secs_f32();
        let hiber = bigitems::hiber_state();
        update(|s| {
            s.hiber = Some(hiber);
            s.scanning = false;
            s.status = if tree.partial {
                tr("Cancelled")
            } else {
                trf!("%d files, %ls in %.1f s", tree.node(0).files, fsutil::fmt_size(tree.node(0).size), secs)
            };
            s.current.clear();
            s.tree = Some(tree);
            s.tree_gen += 1;
        });
    });
}

/// Find duplicates among the scanned files ≥ 50 MB (size, then SHA-256).
pub fn find_dups() {
    let (cands, gen) = with_state(|s| {
        let Some(t) = &s.tree else { return (None, 0) };
        let mut by: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
        for (size, id) in &t.dup_candidates {
            by.entry(*size).or_default().push(t.path(*id));
        }
        (Some(by), s.tree_gen)
    });
    let Some(by_size) = cands else { return };
    if with_state(|s| s.dup_running || s.scanning) {
        return;
    }
    let cancel = new_cancel();
    update(|s| {
        s.dups.clear();
        s.dup_running = true;
        s.dup_done = false;
        s.status = tr("Finding duplicates…");
    });
    let _ = std::thread::Builder::new().name("kinora-diskmap-dups".into()).spawn(move || {
        let _bg = proc::Background::enter();
        let mut found = Vec::new();
        bigitems::group_duplicates(by_size, Some(&cancel), &mut |g| found.push(g), &mut |p: &Path| {
            let d = p.display().to_string();
            update(|s| s.current = d)
        });
        found.sort_by_key(|g| Reverse(g.wasted()));
        let was_cancelled = cancel.load(Ordering::SeqCst);
        update(|s| {
            s.dup_running = false;
            s.current.clear();
            if s.tree_gen == gen {
                s.dup_done = !was_cancelled;
                s.status = if was_cancelled {
                    tr("Cancelled")
                } else if found.is_empty() {
                    tr("No duplicates found")
                } else {
                    trf!("%d duplicate groups, %ls wasted", found.len(), fsutil::fmt_size(found.iter().map(|g| g.wasted()).sum()))
                };
                s.dups = found;
            }
        });
    });
}

/// Path of a node of the current tree.
pub fn node_path(id: u32) -> Option<PathBuf> {
    with_state(|s| s.tree.as_ref().filter(|t| (id as usize) < t.nodes.len()).map(|t| t.path(id)))
}

/// Show a node in Explorer.
pub fn reveal(id: u32) {
    if let Some(p) = node_path(id) {
        fsutil::reveal(&p);
    }
}

// ---- what may be picked ---------------------------------------------------------------------------

/// Windows files (any folder, matched by name) that are never recycled, with a short English
/// reason.
pub const SYSTEM_FILES: &[(&str, &str)] = &[
    ("hiberfil.sys", "Windows hibernation file: use the Hibernation options"),
    ("pagefile.sys", "Windows page file (virtual memory), managed by Windows"),
    ("swapfile.sys", "Windows swap file, managed by Windows"),
    ("dumpstack.log.tmp", "In use by Windows"),
    ("dumpstack.log", "Windows crash log, managed by Windows"),
    ("bootmgr", "Windows boot file"),
    ("bootnxt", "Windows boot file"),
    ("bootsect.bak", "Windows boot file"),
];

/// Is this the system drive's `hiberfil.sys`?
pub fn is_hiber_file(p: &Path) -> bool {
    fsutil::lower(p) == fsutil::lower(&bigitems::hiber_path())
}

/// Why `p` can't be selected or recycled (English reason, translate with `tr`), `None` when
/// allowed: [`SYSTEM_FILES`] and [`safety::protected`]. Git-tracked files are checked when the
/// recycle runs (it needs `git`).
pub fn block_reason(p: &Path) -> Option<&'static str> {
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some((_, why)) = SYSTEM_FILES.iter().find(|(n, _)| *n == name) {
        return Some(why);
    }
    safety::protected(p)
}

/// Why a node can't be selected (English reason), `None` when it can.
pub fn node_block_reason(tree: &Tree, id: u32) -> Option<&'static str> {
    if id == 0 || id as usize >= tree.nodes.len() {
        return Some("The scanned folder itself");
    }
    if tree.node(id).kind == NodeKind::Rest {
        return Some("Group of smaller files");
    }
    block_reason(&tree.path(id))
}

/// Paths picked for "Delete selected" with their sizes. Picking a folder drops what was picked
/// inside it (it is covered), so sizes are never counted twice.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    items: BTreeMap<PathBuf, u64>,
}

impl Selection {
    /// Number of picked paths.
    pub fn len(&self) -> usize {
        self.items.len()
    }
    /// Nothing picked.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    /// Total size.
    pub fn total(&self) -> u64 {
        self.items.values().sum()
    }
    /// Is exactly `p` picked?
    pub fn contains(&self, p: &Path) -> bool {
        self.items.contains_key(p)
    }
    /// Is `p` inside a picked folder (not picked itself)?
    pub fn covered(&self, p: &Path) -> bool {
        p.ancestors().skip(1).any(|a| self.items.contains_key(a))
    }
    /// Picked or inside a picked folder.
    pub fn includes(&self, p: &Path) -> bool {
        self.contains(p) || self.covered(p)
    }
    /// Pick `p` (false when it is already covered by a picked folder). Anything picked
    /// inside `p` is dropped.
    pub fn add(&mut self, p: PathBuf, size: u64) -> bool {
        if self.covered(&p) {
            return false;
        }
        self.items.retain(|k, _| !(k.starts_with(&p) && k != &p));
        self.items.insert(p, size);
        true
    }
    /// Unpick `p`.
    pub fn remove(&mut self, p: &Path) {
        self.items.remove(p);
    }
    /// Pick / unpick.
    pub fn toggle(&mut self, p: PathBuf, size: u64) {
        if self.contains(&p) {
            self.remove(&p);
        } else {
            self.add(p, size);
        }
    }
    /// Unpick everything.
    pub fn clear(&mut self) {
        self.items.clear();
    }
    /// Keep only what `f` accepts.
    pub fn retain(&mut self, mut f: impl FnMut(&Path) -> bool) {
        self.items.retain(|k, _| f(k));
    }
    /// Picked paths (sorted).
    pub fn paths(&self) -> Vec<PathBuf> {
        self.items.keys().cloned().collect()
    }
    /// Picked paths with their sizes (for [`recycle_paths`]).
    pub fn items(&self) -> Vec<(PathBuf, u64)> {
        self.items.iter().map(|(p, s)| (p.clone(), *s)).collect()
    }
}

/// Would recycling the selection plus `extra` take every copy of a duplicate group? Returns
/// that group.
pub fn takes_every_copy<'a>(groups: &'a [DupGroup], sel: &Selection, extra: Option<&Path>) -> Option<&'a DupGroup> {
    groups.iter().find(|g| g.files.len() >= 2 && g.files.iter().all(|f| sel.includes(f) || extra.is_some_and(|e| f.starts_with(e))))
}

/// Can `p` be added without taking every copy of a duplicate group?
pub fn last_copy(groups: &[DupGroup], sel: &Selection, p: &Path) -> bool {
    !sel.includes(p) && takes_every_copy(groups, sel, Some(p)).is_some()
}

/// "Select all but the newest in each group": picks every copy except the one with the latest
/// write time (`mtime`), unpicks that one, skips copies `blocked` refuses. Returns how many
/// copies are picked now.
pub fn select_all_but_newest(groups: &[DupGroup], sel: &mut Selection, mtime: impl Fn(&Path) -> Option<u64>, blocked: impl Fn(&Path) -> bool) -> usize {
    let mut n = 0;
    for g in groups {
        let Some(keep) = g.newest(&mtime) else { continue };
        sel.remove(&g.files[keep]);
        for (i, f) in g.files.iter().enumerate() {
            if i == keep || blocked(f) {
                continue;
            }
            if sel.contains(f) || sel.add(f.clone(), g.size) {
                n += 1;
            }
        }
    }
    n
}

// ---- recycling ------------------------------------------------------------------------------------

/// Outcome of a "Delete selected" (or single-item) recycle.
#[derive(Clone, Debug, Default)]
pub struct BatchResult {
    /// Paths that are really gone now.
    pub moved: Vec<PathBuf>,
    /// Bytes of `moved` (as scanned).
    pub bytes: u64,
    /// Paths still there, with a translated reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// Why a path is still there after the recycle (English, best guess): opening it for delete
/// tells "in use" from "access denied".
fn why_not_moved(p: &Path) -> &'static str {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = fsutil::is_dir(p);
    let r = std::fs::OpenOptions::new()
        .access_mode(0x0001_0000) // DELETE
        .share_mode(0x7)
        .custom_flags(if dir { 0x0200_0000 } else { 0 }) // FILE_FLAG_BACKUP_SEMANTICS
        .open(p);
    match r.err().and_then(|e| e.raw_os_error()) {
        Some(32) | Some(33) => "In use by another program",
        Some(5) => "Access denied",
        _ if dir => "Could not be moved (a file inside may be in use)",
        _ => "Could not be moved",
    }
}

/// Recycle `items` (path, size as scanned) one by one on a worker, after the safety checks
/// ([`block_reason`], git-tracked files, never every copy of a duplicate group). Only paths
/// that no longer exist afterwards count as moved; the tree, the largest-files list and the
/// duplicate groups drop them. The result lands in [`MapState::last_batch`] and
/// [`MapState::batch_gen`] increments. The view confirms first.
pub fn recycle_paths(items: Vec<(PathBuf, u64)>) {
    if items.is_empty() || with_state(|s| s.recycling || s.scanning) {
        return;
    }
    let gen = with_state(|s| s.tree_gen);
    // Never every copy of a duplicate group, whatever the caller picked.
    let mut sel = Selection::default();
    for (p, sz) in &items {
        sel.add(p.clone(), *sz);
    }
    if let Some(g) = with_state(|s| takes_every_copy(&s.dups, &sel, None).map(|g| g.title())) {
        update(|s| s.status = trf!("Keep at least one copy: %ls", g));
        return;
    }
    let sizes: BTreeMap<PathBuf, u64> = items.into_iter().collect();
    let count = sizes.len();
    update(|s| {
        s.recycling = true;
        s.status = trf!("Moving %d items to the Recycle Bin…", count);
    });
    std::thread::spawn(move || {
        let _bg = proc::Background::enter();
        let mut res = BatchResult::default();
        for (path, size) in sizes {
            if let Some(why) = block_reason(&path) {
                res.failed.push((path, tr(why)));
                continue;
            }
            if let Err(why) = safety::check_user_delete(&path) {
                res.failed.push((path, tr(why)));
                continue;
            }
            fsutil::recycle(std::slice::from_ref(&path));
            if fsutil::exists(&path) {
                let why = why_not_moved(&path);
                fsutil::log_line(format!("not recycled ({why}): {}", path.display()));
                res.failed.push((path, tr(why)));
            } else {
                res.bytes += size;
                res.moved.push(path);
            }
        }
        fsutil::log_flush();
        // A folder that was only partly moved: measure it again so the map stays true.
        let remeasured: Vec<(PathBuf, u64)> = res.failed.iter().filter(|(p, _)| fsutil::is_real_dir(p)).map(|(p, _)| (p.clone(), fsutil::tree_size(p, None).0)).collect();
        update(|s| {
            s.recycling = false;
            if s.tree_gen == gen {
                if let Some(t) = s.tree.as_mut() {
                    for p in &res.moved {
                        if let Some(id) = t.find(p) {
                            t.remove(id);
                        }
                    }
                    for (p, bytes) in &remeasured {
                        if let Some(id) = t.find(p) {
                            t.shrink_dir(id, *bytes);
                        }
                    }
                }
                for g in &mut s.dups {
                    g.files.retain(|f| !res.moved.iter().any(|m| f.starts_with(m)));
                }
                s.dups.retain(|g| g.files.len() >= 2);
            }
            let moved = res.moved.len();
            s.status = match (moved, res.failed.len()) {
                (_, 0) if moved == 1 => trf!("Moved to the Recycle Bin: %ls", res.moved[0].display()),
                (_, 0) => trf!("Moved %d items (%ls) to the Recycle Bin", moved, fsutil::fmt_size(res.bytes)),
                (0, 1) => format!("{}: {}", res.failed[0].0.display(), res.failed[0].1),
                (0, f) => trf!("Nothing was moved: %d items could not be moved", f),
                (_, f) => trf!("Moved %d of %d items (%ls); %d could not be moved", moved, moved + f, fsutil::fmt_size(res.bytes), f),
            };
            s.last_batch = Some(res);
            s.batch_gen += 1;
        });
    });
}

/// Move a node to the Recycle Bin (the view confirms first). Protected locations, Windows
/// files and git-tracked files are refused.
pub fn recycle_node(id: u32) {
    let Some(item) = with_state(|s| {
        let t = s.tree.as_ref()?;
        if id == 0 || id as usize >= t.nodes.len() || t.node(id).kind == NodeKind::Rest {
            return None;
        }
        Some((t.path(id), t.node(id).size))
    }) else {
        return;
    };
    recycle_paths(vec![item]);
}

/// Recycle one file of a duplicate group (the view confirms first).
pub fn recycle_dup_file(path: PathBuf) {
    let size = with_state(|s| s.dups.iter().find(|g| g.files.contains(&path)).map(|g| g.size).unwrap_or(0));
    recycle_paths(vec![(path, size)]);
}

// ---- hibernation ----------------------------------------------------------------------------------

/// Change hibernation (elevated `powercfg`, one UAC prompt) on a worker, then measure
/// `hiberfil.sys` again and update the map. The status says what really happened.
pub fn hibernation(action: bigitems::HiberAction) {
    if with_state(|s| s.hiber_busy || s.scanning) {
        return;
    }
    update(|s| {
        s.hiber_busy = true;
        s.status = tr("Changing hibernation…");
    });
    std::thread::spawn(move || {
        let before = bigitems::hiber_file_size();
        let r = bigitems::set_hibernation(action);
        let after = bigitems::hiber_file_size();
        let state = bigitems::hiber_state();
        let path = bigitems::hiber_path();
        update(|s| {
            s.hiber_busy = false;
            s.hiber = Some(state);
            if let Some(t) = s.tree.as_mut() {
                t.set_file_size(&path, after);
            }
            let size = |b: Option<u64>| b.map(fsutil::fmt_size).unwrap_or_else(|| tr("none"));
            s.status = match r {
                Err(e) => format!("{}: {e}", tr("Hibernation")),
                Ok(()) => match state {
                    bigitems::HiberState::Off => trf!("Hibernation is off. Freed %ls", size(before)),
                    _ => trf!("Hibernation file: was %ls, now %ls", size(before), size(after)),
                },
            };
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(p: &Path, n: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![1u8; n]).unwrap();
    }

    #[test]
    fn tree_sizes_and_links() {
        let d = crate::test_dir();
        let root = d.path().join("root");
        let outside = d.path().join("outside");
        write(&root.join("a/big.bin"), (FILE_NODE_MIN + 10) as usize);
        write(&root.join("a/small1.txt"), 100);
        write(&root.join("a/small2.txt"), 50);
        write(&root.join("b/c/x.txt"), 7);
        write(&outside.join("huge.bin"), 3 << 20);
        let linked = crate::make_junction(&root.join("link"), &outside);

        let t = scan_tree(&root, None, &mut |_, _| {});
        assert_eq!(t.node(0).size, FILE_NODE_MIN + 10 + 157, "junction target must not be counted");
        assert_eq!(t.node(0).files, 4);
        assert!(!t.partial);
        // largest first
        let first = t.node(0).children[0];
        assert_eq!(&*t.node(first).name, "a");
        assert_eq!(t.path(first), root.join("a"));
        let a = t.node(first);
        let big = a.children[0];
        assert_eq!(t.node(big).kind, NodeKind::File);
        assert_eq!(t.path(big), root.join("a").join("big.bin"));
        let rest = a.children[1];
        assert_eq!(t.node(rest).kind, NodeKind::Rest);
        assert_eq!(t.node(rest).files, 2);
        assert_eq!(t.path(rest), root.join("a"));
        assert_eq!(t.largest[0].1, big);
        if linked {
            assert!(!t.nodes.iter().any(|n| &*n.name == "link"));
        }

        let mut t2 = t.clone();
        t2.remove(first);
        assert_eq!(t2.node(0).size, 7);
        assert!(t2.largest.is_empty());

        let tl = tiles(&t, 0, Rect::new(0.0, 0.0, 400.0, 300.0), 3, 2.0, 1000);
        assert!(tl.iter().any(|x| x.id == first && x.depth == 0));
        assert!(tl.iter().any(|x| x.id == big && x.depth == 1));
    }

    #[test]
    fn cancelled_scan_is_partial() {
        let d = crate::test_dir();
        write(&d.path().join("x/y.txt"), 3);
        let c = Cancel::new(true);
        let t = scan_tree(d.path(), Some(&c), &mut |_, _| {});
        assert!(t.partial);
    }

    fn pb(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn selection_counts_and_covers() {
        let mut sel = Selection::default();
        assert!(sel.add(pb("D:\\a\\x.bin"), 10));
        assert!(sel.add(pb("D:\\b.bin"), 5));
        assert_eq!((sel.len(), sel.total()), (2, 15));
        // picking the folder drops what is inside it
        assert!(sel.add(pb("D:\\a"), 100));
        assert_eq!((sel.len(), sel.total()), (2, 105));
        assert!(sel.covered(Path::new("D:\\a\\x.bin")));
        assert!(sel.includes(Path::new("D:\\a\\y\\z.bin")));
        assert!(!sel.add(pb("D:\\a\\x.bin"), 10), "already covered");
        assert!(!sel.covered(Path::new("D:\\ab\\x.bin")), "sibling with a common prefix");
        sel.toggle(pb("D:\\b.bin"), 5);
        assert_eq!((sel.len(), sel.total()), (1, 100));
        sel.toggle(pb("D:\\b.bin"), 5);
        assert!(sel.contains(Path::new("D:\\b.bin")));
        sel.retain(|p| p != Path::new("D:\\a"));
        assert_eq!(sel.paths(), vec![pb("D:\\b.bin")]);
        sel.clear();
        assert!(sel.is_empty());
        assert_eq!(sel.total(), 0);
    }

    #[test]
    fn never_every_copy() {
        let groups = vec![
            DupGroup { size: 7, files: vec![pb("D:\\1\\f.iso"), pb("D:\\2\\f.iso"), pb("E:\\f.iso")] },
            DupGroup { size: 3, files: vec![pb("D:\\1\\g.iso"), pb("D:\\3\\g.iso")] },
        ];
        let mut sel = Selection::default();
        assert!(!last_copy(&groups, &sel, Path::new("D:\\1\\f.iso")));
        sel.add(pb("D:\\1\\f.iso"), 7);
        sel.add(pb("D:\\2\\f.iso"), 7);
        assert!(last_copy(&groups, &sel, Path::new("E:\\f.iso")));
        assert!(takes_every_copy(&groups, &sel, None).is_none());
        // a folder holding the last copy of group 2 together with a picked copy
        sel.add(pb("D:\\3"), 3);
        assert!(last_copy(&groups, &sel, Path::new("D:\\1\\g.iso")));
        assert!(takes_every_copy(&groups, &sel, Some(Path::new("D:\\1"))).is_some(), "D:\\1 holds the other g.iso");
        sel.add(pb("E:\\f.iso"), 7);
        assert_eq!(takes_every_copy(&groups, &sel, None).map(|g| g.size), Some(7));
    }

    #[test]
    fn all_but_newest() {
        let groups = vec![
            DupGroup { size: 7, files: vec![pb("D:\\a.iso"), pb("D:\\b.iso"), pb("D:\\c.iso")] },
            DupGroup { size: 3, files: vec![pb("D:\\x.bin"), pb("D:\\pagefile.sys")] },
        ];
        let mtime = |p: &Path| match p.to_str().unwrap() {
            "D:\\a.iso" => Some(5),
            "D:\\b.iso" => Some(9),
            "D:\\c.iso" => None,
            "D:\\x.bin" => Some(1),
            _ => Some(0),
        };
        let mut sel = Selection::default();
        sel.add(pb("D:\\b.iso"), 7); // picked by hand: the newest gets unpicked
        let n = select_all_but_newest(&groups, &mut sel, mtime, |p| block_reason(p).is_some());
        assert_eq!(n, 2);
        assert_eq!(sel.paths(), vec![pb("D:\\a.iso"), pb("D:\\c.iso")]);
        assert_eq!(sel.total(), 14);
        assert!(takes_every_copy(&groups, &sel, None).is_none());
        // ties keep the first copy
        let g = DupGroup { size: 1, files: vec![pb("D:\\1"), pb("D:\\2")] };
        assert_eq!(g.newest(|_| Some(4)), Some(0));
        assert_eq!(DupGroup { size: 1, files: vec![] }.newest(|_| None), None);
    }

    #[test]
    fn windows_files_are_blocked() {
        for p in ["C:\\pagefile.sys", "C:\\hiberfil.sys", "D:\\swapfile.sys", "C:\\PageFile.SYS", "C:\\DumpStack.log.tmp"] {
            assert!(block_reason(Path::new(p)).is_some(), "{p}");
        }
        assert!(block_reason(&fsutil::windows_dir().join("Installer\\x.msi")).is_some());
        assert!(block_reason(Path::new("C:\\")).is_some());
        assert!(block_reason(Path::new("D:\\Games\\old-installer.iso")).is_none());
        assert!(is_hiber_file(&fsutil::system_drive().join("HIBERFIL.SYS")));
        assert!(!is_hiber_file(Path::new("Z:\\hiberfil.sys")));
    }

    #[test]
    fn hibernation_commands() {
        use bigitems::{hiber_command, HiberAction};
        let (exe, args) = hiber_command(HiberAction::Off);
        assert!(fsutil::lower(&exe).ends_with("system32\\powercfg.exe"));
        assert_eq!(args, "/h off");
        assert_eq!(hiber_command(HiberAction::Reduced).1, "/h /type reduced");
        let (cmd, args) = hiber_command(HiberAction::Full);
        assert!(fsutil::lower(&cmd).ends_with("cmd.exe"));
        assert!(args.starts_with("/d /c \"\"") && args.ends_with("/h /type full\""), "{args}");
        assert!(args.contains("\" /h on && \""));
    }

    #[test]
    fn find_and_remeasure() {
        let d = crate::test_dir();
        let root = d.path().join("root");
        write(&root.join("a/big.bin"), (FILE_NODE_MIN + 10) as usize);
        write(&root.join("a/s.txt"), 5);
        write(&root.join("b/c.bin"), (2 * FILE_NODE_MIN) as usize);
        let mut t = scan_tree(&root, None, &mut |_, _| {});
        let total = t.node(0).size;
        let big = t.find(&root.join("a").join("BIG.bin")).expect("case-insensitive");
        assert_eq!(t.path(big), root.join("a").join("big.bin"));
        assert_eq!(t.find(&root), Some(0));
        assert!(t.find(&root.join("nope")).is_none());
        assert!(t.find(Path::new("Q:\\elsewhere")).is_none());
        let a = t.find(&root.join("a")).unwrap();

        // grows
        t.set_file_size(&root.join("a/big.bin"), Some(5 * FILE_NODE_MIN));
        assert_eq!(t.node(big).size, 5 * FILE_NODE_MIN);
        assert_eq!(t.node(0).size, total - (FILE_NODE_MIN + 10) + 5 * FILE_NODE_MIN);
        assert_eq!(t.largest[0], (5 * FILE_NODE_MIN, big));
        assert_eq!(t.node(0).children[0], a, "biggest folder first");
        // new file under a scanned folder
        t.set_file_size(&root.join("b/new.bin"), Some(3 * FILE_NODE_MIN));
        let new = t.find(&root.join("b/new.bin")).unwrap();
        assert_eq!(t.node(t.find(&root.join("b")).unwrap()).size, 5 * FILE_NODE_MIN);
        assert!(t.largest.iter().any(|e| e.1 == new));
        // gone
        t.set_file_size(&root.join("a/big.bin"), None);
        assert!(t.find(&root.join("a/big.bin")).is_none());
        assert!(!t.largest.iter().any(|e| e.1 == big));
        assert_eq!(t.node(0).size, 5 + 5 * FILE_NODE_MIN);
        // partly recycled folder
        let b = t.find(&root.join("b")).unwrap();
        t.shrink_dir(b, FILE_NODE_MIN);
        assert_eq!(t.node(b).size, FILE_NODE_MIN);
        assert_eq!(t.node(0).size, 5 + FILE_NODE_MIN);
        t.shrink_dir(b, 10 * FILE_NODE_MIN); // never grows
        assert_eq!(t.node(b).size, FILE_NODE_MIN);
        // node reasons
        assert!(node_block_reason(&t, 0).is_some());
        let rest = t.node(a).children.iter().copied().find(|c| t.node(*c).kind == NodeKind::Rest).unwrap();
        assert!(node_block_reason(&t, rest).is_some());
        assert!(node_block_reason(&t, b).is_none());
    }
}
