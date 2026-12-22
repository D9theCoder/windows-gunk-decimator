//! Directory Inspector: read-only size tree of the selected row, filled by a background worker.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HFONT;
use windows_sys::Win32::System::SystemServices::{SS_CENTERIMAGE, SS_ENDELLIPSIS, SS_NOPREFIX};
use windows_sys::Win32::UI::Controls::{
    HTREEITEM, NMTREEVIEWW, TVE_EXPAND, TVGN_CHILD, TVIF_CHILDREN, TVIF_PARAM, TVIF_TEXT,
    TVINSERTSTRUCTW, TVI_LAST, TVI_ROOT, TVM_DELETEITEM, TVM_EXPAND, TVM_GETNEXTITEM,
    TVM_INSERTITEMW, TVS_HASBUTTONS, TVS_LINESATROOT, TVS_SHOWSELALWAYS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageW, ShowWindow, SW_HIDE, SW_SHOWNA, WM_SETREDRAW, WS_CHILD, WS_TABSTOP,
};

use super::custom_draw::redraw;
use super::win::{create_control, set_text, to_wide};
use super::{UiEvent, WorkerQueue, IDC_TREE, IDC_TREE_HEADER};
use crate::core::blocklist::HardBlocklist;
use crate::core::context::UserContext;
use crate::core::diagnostics::{inspect_directory_tree, TreeNode};
use crate::core::engine::format_bytes;
use crate::core::fs_win32::canonical_path;

const MAX_DEPTH: usize = 3;
const MAX_CHILDREN: usize = 40;
const MAX_ROOTS: usize = 12;
const TIME_LIMIT: Duration = Duration::from_secs(6);
/// Holding an arrow key in the list must not start one disk walk per row.
const SELECTION_SETTLE: Duration = Duration::from_millis(120);

pub struct TreeResult {
    pub req_id: u64,
    pub title: String,
    pub roots: Vec<TreeNode>,
    pub omitted_roots: usize,
    pub partial: bool,
}

struct FlatNode {
    label: String,
    first_child: usize,
    child_count: usize,
}

pub struct TreePanel {
    header: Cell<HWND>,
    tree: Cell<HWND>,
    /// `None` follows the window width; the View menu sets an explicit choice.
    preference: Cell<Option<bool>>,
    visible: Cell<bool>,
    /// Shown in the view that has the panel.
    wanted: Cell<bool>,
    /// Monotonic id of the newest request. Workers and results with another id are stale.
    tree_req_id: Arc<AtomicU64>,
    nodes: RefCell<Vec<FlatNode>>,
}

impl TreePanel {
    pub fn new() -> Self {
        Self {
            header: Cell::new(null_mut()),
            tree: Cell::new(null_mut()),
            preference: Cell::new(None),
            visible: Cell::new(false),
            wanted: Cell::new(false),
            tree_req_id: Arc::new(AtomicU64::new(0)),
            nodes: RefCell::new(Vec::new()),
        }
    }

    pub unsafe fn create(&self, parent: HWND, font: HFONT) {
        self.header.set(create_control(
            "STATIC",
            "",
            WS_CHILD | SS_CENTERIMAGE | SS_ENDELLIPSIS | SS_NOPREFIX,
            parent,
            IDC_TREE_HEADER,
            font,
        ));
        self.tree.set(create_control(
            "SysTreeView32",
            "",
            WS_CHILD | WS_TABSTOP | TVS_HASBUTTONS | TVS_LINESATROOT | TVS_SHOWSELALWAYS,
            parent,
            IDC_TREE,
            font,
        ));
        self.clear("select a row to see its folders");
    }

    pub fn header(&self) -> HWND {
        self.header.get()
    }

    pub fn tree(&self) -> HWND {
        self.tree.get()
    }

    pub fn is_visible(&self) -> bool {
        self.visible.get()
    }

    pub fn is_wanted(&self) -> bool {
        self.wanted.get()
    }

    pub fn set_preference(&self, show: bool) {
        self.preference.set(Some(show));
    }

    /// Shows or hides the panel for the current window width and returns the result.
    pub unsafe fn update_visibility(&self, wide_window: bool, in_view: bool) -> bool {
        self.wanted
            .set(self.preference.get().unwrap_or(wide_window));
        let show = in_view && self.wanted.get();
        if show != self.visible.replace(show) {
            let cmd = if show { SW_SHOWNA } else { SW_HIDE };
            ShowWindow(self.header.get(), cmd);
            ShowWindow(self.tree.get(), cmd);
        }
        show
    }

    /// Empties the panel and makes every running request stale.
    pub unsafe fn clear(&self, hint: &str) {
        self.tree_req_id.fetch_add(1, Ordering::Relaxed);
        self.set_nodes(Vec::new(), 0);
        set_text(self.header.get(), &format!("Folders: {hint}"));
    }

    /// Starts a background inspection. With `opt_in`, the personal data that a cleanup of this row
    /// deletes is not shown as blocked. Returns `false` if there is nothing to inspect.
    pub unsafe fn request(
        &self,
        title: &str,
        paths: &[PathBuf],
        opt_in: bool,
        ctx: &UserContext,
        queue: &WorkerQueue,
    ) -> bool {
        self.clear(title);
        if paths.is_empty() {
            self.set_nodes(vec![leaf("(no target paths)".to_string())], 1);
            return false;
        }
        self.set_nodes(vec![leaf("Inspecting...".to_string())], 1);

        let req_id = self.tree_req_id.load(Ordering::Relaxed);
        let latest = Arc::clone(&self.tree_req_id);
        let title = title.to_string();
        let targets: Vec<PathBuf> = paths.iter().take(MAX_ROOTS).cloned().collect();
        let omitted_roots = paths.len() - targets.len();
        let ctx = ctx.clone();
        let queue = queue.clone();

        thread::spawn(move || {
            thread::sleep(SELECTION_SETTLE);
            let blocklist = HardBlocklist::from_context(&ctx);
            let deadline = Instant::now() + TIME_LIMIT;
            let mut roots = Vec::new();
            for target in &targets {
                if latest.load(Ordering::Relaxed) != req_id {
                    return;
                }
                let scoped = opt_in.then(|| blocklist.with_opt_in_root(&canonical_path(target)));
                roots.extend(inspect_directory_tree(
                    target,
                    MAX_DEPTH,
                    MAX_CHILDREN,
                    scoped.as_ref().unwrap_or(&blocklist),
                    Some(deadline),
                ));
            }
            queue.push(UiEvent::TreeReady(TreeResult {
                req_id,
                title,
                roots,
                omitted_roots,
                partial: Instant::now() >= deadline,
            }));
        });
        true
    }

    /// Shows a worker result. Returns `false` if a newer request replaced it.
    pub unsafe fn show(&self, result: TreeResult) -> bool {
        if result.req_id != self.tree_req_id.load(Ordering::Relaxed) {
            return false;
        }
        let suffix = if result.partial {
            " (partial: time limit reached)"
        } else {
            ""
        };
        set_text(
            self.header.get(),
            &format!("Folders: {}{suffix}", result.title),
        );
        if result.roots.is_empty() {
            self.set_nodes(vec![leaf("(target no longer exists)".to_string())], 1);
        } else {
            let note = (result.omitted_roots > 0)
                .then(|| format!("... (+{} more targets)", result.omitted_roots));
            let (nodes, root_count) = flatten(&result.roots, note);
            self.set_nodes(nodes, root_count);
        }
        true
    }

    /// The first `root_count` nodes are the top-level items.
    unsafe fn set_nodes(&self, nodes: Vec<FlatNode>, root_count: usize) {
        let tree = self.tree.get();
        SendMessageW(tree, WM_SETREDRAW, 0, 0);
        SendMessageW(tree, TVM_DELETEITEM, 0, TVI_ROOT);
        self.nodes.replace(nodes);
        for index in 0..root_count {
            let item = self.insert(TVI_ROOT, index);
            if root_count == 1 {
                // TVM_EXPAND does not send TVN_ITEMEXPANDING, so the children go in first.
                self.insert_children(item, index);
                SendMessageW(tree, TVM_EXPAND, TVE_EXPAND as WPARAM, item);
            }
        }
        SendMessageW(tree, WM_SETREDRAW, 1, 0);
        redraw(tree);
    }

    unsafe fn insert(&self, parent: HTREEITEM, index: usize) -> HTREEITEM {
        let (mut label, has_children) = {
            let nodes = self.nodes.borrow();
            (to_wide(&nodes[index].label), nodes[index].child_count > 0)
        };
        let mut item: TVINSERTSTRUCTW = std::mem::zeroed();
        item.hParent = parent;
        item.hInsertAfter = TVI_LAST;
        item.Anonymous.item.mask = TVIF_TEXT | TVIF_PARAM | TVIF_CHILDREN;
        item.Anonymous.item.pszText = label.as_mut_ptr();
        item.Anonymous.item.cChildren = i32::from(has_children);
        item.Anonymous.item.lParam = index as LPARAM;
        SendMessageW(
            self.tree.get(),
            TVM_INSERTITEMW,
            0,
            &item as *const _ as LPARAM,
        )
    }

    unsafe fn insert_children(&self, item: HTREEITEM, index: usize) {
        let children = match self.nodes.borrow().get(index) {
            Some(node) => node.first_child..node.first_child + node.child_count,
            None => return,
        };
        for child in children {
            self.insert(item, child);
        }
    }

    /// `TVN_ITEMEXPANDING`: inserts children on first use. A tree can hold tens of thousands of
    /// nodes, and inserting all of them at once would block the UI thread.
    pub unsafe fn on_expanding(&self, notification: &NMTREEVIEWW) {
        let item = notification.itemNew.hItem;
        if SendMessageW(self.tree.get(), TVM_GETNEXTITEM, TVGN_CHILD as WPARAM, item) == 0 {
            self.insert_children(item, notification.itemNew.lParam as usize);
        }
    }
}

#[cfg(test)]
impl TreePanel {
    pub fn labels(&self) -> Vec<String> {
        self.nodes
            .borrow()
            .iter()
            .map(|n| n.label.clone())
            .collect()
    }
}

fn leaf(label: String) -> FlatNode {
    FlatNode {
        label,
        first_child: 0,
        child_count: 0,
    }
}

/// Breadth-first copy of `roots` plus an optional top-level note. The children of each node are
/// contiguous, and the top-level entries come first; their count is the second return value.
fn flatten(roots: &[TreeNode], note: Option<String>) -> (Vec<FlatNode>, usize) {
    let mut flat: Vec<FlatNode> = roots.iter().map(|n| leaf(node_label(n))).collect();
    let mut sources: Vec<Option<&TreeNode>> = roots.iter().map(Some).collect();
    if let Some(note) = note {
        flat.push(leaf(note));
        sources.push(None);
    }
    let root_count = flat.len();

    let mut index = 0;
    while index < flat.len() {
        if let Some(node) = sources[index] {
            flat[index].first_child = flat.len();
            for child in &node.children {
                flat.push(leaf(node_label(child)));
                sources.push(Some(child));
            }
            if node.truncated_children > 0 {
                flat.push(leaf(format!(
                    "... (+{} smaller items)",
                    node.truncated_children
                )));
                sources.push(None);
            }
            flat[index].child_count = flat.len() - flat[index].first_child;
        }
        index += 1;
    }
    (flat, root_count)
}

fn node_label(node: &TreeNode) -> String {
    match &node.blocked_reason {
        Some(reason) if reason.starts_with("Junction") => {
            format!("[Link] {} ({reason})", node.name)
        }
        Some(reason) => format!("[Blocked] {} ({reason})", node.name),
        None if node.is_dir => format!(
            "{} ({}, {} {})",
            node.name,
            format_bytes(node.bytes),
            group_digits(node.files),
            if node.files == 1 { "file" } else { "files" }
        ),
        None => format!("{} ({})", node.name, format_bytes(node.bytes)),
    }
}

pub fn group_digits(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, bytes: u64, children: Vec<TreeNode>, truncated: usize) -> TreeNode {
        TreeNode {
            name: name.to_string(),
            path: PathBuf::from(name),
            bytes,
            files: 1204,
            is_dir: true,
            blocked_reason: None,
            children,
            truncated_children: truncated,
        }
    }

    #[test]
    fn labels_show_size_block_reason_and_links() {
        let mut n = node("Cache", 327_575_142, Vec::new(), 0);
        assert_eq!(node_label(&n), "Cache (312.4 MB, 1,204 files)");
        n.blocked_reason = Some("Protected browser Cookies".into());
        assert_eq!(
            node_label(&n),
            "[Blocked] Cache (Protected browser Cookies)"
        );
        n.blocked_reason = Some("Junction/symlink (not traversed)".into());
        assert!(node_label(&n).starts_with("[Link] Cache"));
        assert_eq!(group_digits(1_234_567), "1,234,567");
        assert_eq!(group_digits(12), "12");
    }

    #[test]
    fn flatten_keeps_children_contiguous_and_adds_notes() {
        let tree = node(
            "root",
            9,
            vec![
                node("a", 5, vec![node("a1", 5, Vec::new(), 0)], 0),
                node("b", 4, Vec::new(), 0),
            ],
            18,
        );
        let (flat, roots) = flatten(&[tree], Some("... (+2 more targets)".into()));
        assert_eq!(roots, 2);
        assert_eq!(flat[1].label, "... (+2 more targets)");
        assert_eq!((flat[0].first_child, flat[0].child_count), (2, 3));
        assert!(flat[2].label.starts_with("a "));
        assert!(flat[3].label.starts_with("b "));
        assert_eq!(flat[4].label, "... (+18 smaller items)");
        assert_eq!(flat[flat[2].first_child].label, "a1 (5 B, 1,204 files)");
        assert_eq!(flat[3].child_count, 0);
    }
}
