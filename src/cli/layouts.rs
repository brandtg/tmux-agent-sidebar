//! Sidebar-aware builtin window layouts.
//!
//! tmux's builtin `select-layout even-horizontal` and friends treat the
//! sidebar pane like any other pane: prefix+M-2 stacks the sidebar TUI
//! itself into the layout, prefix+M-1 shrinks it to a slice of the window,
//! and the maintain-width hook then fights the mangled result on every
//! layout change. This module rebuilds the five builtin arrangements with
//! the sidebar pane pinned to its configured edge at its configured width,
//! emitting a tmux JSON layout tree (`{"V":2,"L":...}`, tmux 3.8+) for
//! `select-layout`.
//!
//! The geometry is ported from tmux's layout-set.c / layout.c so the real
//! panes land exactly where the stock command would have put them — the
//! sidebar is simply excluded from the arrangement and re-inserted as a
//! full-height leaf at the window edge. Older tmux without JSON layout
//! parsing falls back to the plain stock `select-layout`.
//!
//! Two entry points (see `cmd_layouts`):
//! - `layouts <builtin> [window]` — apply a sidebar-aware builtin
//!   (bound to prefix+M-1..M-5 by the plugin conf) and record the
//!   window's `@sidebar_layout_base`.
//! - `layouts --restore-base <window>` — rebuild the recorded base
//!   builtin over the window's remaining panes (explicit command and
//!   legacy close-path fallback). The primary close path
//!   (`layout_without_pane`) instead drops the sidebar leaf from the
//!   live layout tree and rescales the surviving panes proportionally,
//!   preserving the arrangement the user currently has rather than
//!   forcing a stored layout over it.
//!
//! The module also hosts the maintain-width hook's *arrangement replay*
//! (`maintain_window_layout`): a rolling `#{window_layout}` snapshot per
//! window that is rescaled proportionally — with the sidebar leaf pinned
//! to its configured width — whenever the window changes size. Without
//! it, tmux redistributes a resize one column at a time across every
//! leaf pane (verified on 3.8: +100 columns spread +34/+33/+33 over a
//! sidebar and two base panes), so every session switch into a
//! stale-sized window re-carves the arrangement. A one-shot snapshot
//! taken at sidebar creation would fight the user — arrangements change
//! constantly — so the snapshot is refreshed from live state on every
//! hook firing that does not resize, and is never more than one event
//! behind the last split, kill, or manual resize.

use std::collections::HashMap;

use crate::tmux;

/// Window-scoped record of the last sidebar-aware builtin the user
/// applied. Presence opts the window into the `--keep` hook and the
/// base-builtin restore on close; unset means "never used here", and
/// every legacy path behaves exactly as before.
pub(crate) const SIDEBAR_LAYOUT_BASE: &str = "@sidebar_layout_base";

/// tmux `PANE_MINIMUM` (tmux.h): the smallest layout cell size, not
/// counting border lines.
const PANE_MINIMUM: u32 = 1;

// ─── Layout tree model ──────────────────────────────────────────────

/// Split direction of a node cell. [`Dir::Row`] is tmux's
/// `LAYOUT_LEFTRIGHT` (children side by side, serialized as `"h"`);
/// [`Dir::Col`] is `LAYOUT_TOPBOTTOM` (children stacked, `"v"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dir {
    Row,
    Col,
}

impl Dir {
    fn json_tag(self) -> &'static str {
        match self {
            Dir::Row => "h",
            Dir::Col => "v",
        }
    }
}

/// One cell of a layout tree: a pane leaf or a split node. Sizes only —
/// offsets are recomputed at serialization time, matching tmux's own
/// `layout_fix_offsets`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Cell {
    Leaf {
        id: String,
        w: u32,
        h: u32,
    },
    Node {
        dir: Dir,
        w: u32,
        h: u32,
        children: Vec<Cell>,
    },
}

impl Cell {
    fn w(&self) -> u32 {
        match self {
            Cell::Leaf { w, .. } | Cell::Node { w, .. } => *w,
        }
    }

    fn h(&self) -> u32 {
        match self {
            Cell::Leaf { h, .. } | Cell::Node { h, .. } => *h,
        }
    }

    fn leaf(id: &str, w: u32, h: u32) -> Cell {
        Cell::Leaf {
            id: id.to_string(),
            w,
            h,
        }
    }
}

/// Whether a child of a column/row parent lies on the window's
/// top/bottom edge per tmux's `layout_cell_is_top` /
/// `layout_cell_is_bottom` walk: every TOPBOTTOM ancestor must have it
/// (or an ancestor of it) as the first/last tiled child; LEFTRIGHT
/// ancestors impose no constraint. `is_edge_child` is "first child" for
/// the top walk, "last child" for the bottom walk.
fn edge_flag(parent_dir: Dir, is_edge_child: bool, parent_flag: bool) -> bool {
    match parent_dir {
        // A row parent places children side by side: no vertical
        // constraint at this level, the walk continues through the
        // parent.
        Dir::Row => parent_flag,
        // A column parent stacks children: only the first (top) or last
        // (bottom) child continues the edge chain.
        Dir::Col => is_edge_child && parent_flag,
    }
}

// ─── Builtin arrangement generators ─────────────────────────────────

/// The window options the builtins read, pre-resolved from tmux.
#[derive(Debug, Clone, Default)]
struct LayoutOptions {
    /// `main-pane-height` raw value (`24`, `50%`, ...).
    main_pane_height: String,
    /// `main-pane-width` raw value.
    main_pane_width: String,
    /// `other-pane-height` raw value (empty/0 = derive from main).
    other_pane_height: String,
    /// `other-pane-width` raw value.
    other_pane_width: String,
    /// `tiled-layout-max-columns` (0 = unlimited).
    tiled_max_columns: u32,
    /// `pane-border-status`: top/bottom leaves get spread compensation.
    border_status: BorderStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BorderStatus {
    #[default]
    Off,
    Top,
    Bottom,
}

/// Parse a tmux size option: plain cells, or `N%` of `base` clamped to
/// `base` (tmux's `args_string_percentage` with min 0 / max base).
/// `None` for garbage — callers substitute their own default, matching
/// tmux's `cause != NULL` fallbacks.
fn parse_size_or_pct(raw: &str, base: u32) -> Option<u32> {
    let raw = raw.trim();
    if let Some(pct) = raw.strip_suffix('%') {
        let pct: u32 = pct.trim().parse().ok()?;
        return Some((base.saturating_mul(pct) / 100).min(base));
    }
    raw.parse::<u32>().ok().map(|cells| cells.min(base))
}

/// Resolve `main-pane-height` against the available `sy`, with tmux's
/// default of 24 rows on garbage.
fn resolve_main_height(raw: &str, sy: u32) -> u32 {
    parse_size_or_pct(raw, sy).unwrap_or(24)
}

/// Resolve `main-pane-width` against the available `sx`, with tmux's
/// default of 80 columns on garbage.
fn resolve_main_width(raw: &str, sx: u32) -> u32 {
    parse_size_or_pct(raw, sx).unwrap_or(80)
}

/// Generate the base arrangement for `ids` (pane ids in window listing
/// order) inside a `win`-sized area, as tmux's own builtin would. The
/// tree root always spans exactly `win` (except in the degenerate
/// too-many-panes case tmux itself handles by overgrowing the layout —
/// callers reject that via `validate_tree` and fall back to the stock
/// command).
///
/// One pane gets a single full-size leaf (the layout is trivially the
/// window); zero panes returns `None`.
fn builtin_tree(name: &str, ids: &[String], win: (u32, u32), opts: &LayoutOptions) -> Option<Cell> {
    match name {
        "even-horizontal" => even_tree(Dir::Row, ids, win, opts),
        "even-vertical" => even_tree(Dir::Col, ids, win, opts),
        "main-horizontal" => main_tree(false, ids, win, opts),
        "main-vertical" => main_tree(true, ids, win, opts),
        "tiled" => tiled_tree(ids, win, opts),
        _ => None,
    }
}

fn even_tree(dir: Dir, ids: &[String], win: (u32, u32), opts: &LayoutOptions) -> Option<Cell> {
    if ids.is_empty() {
        return None;
    }
    if ids.len() == 1 {
        return Some(Cell::leaf(&ids[0], win.0, win.1));
    }
    // tmux layout_set_even: every child starts at the full window size,
    // then the root is spread along the split direction.
    let children: Vec<Cell> = ids.iter().map(|id| Cell::leaf(id, win.0, win.1)).collect();
    let mut root = Cell::Node {
        dir,
        w: win.0,
        h: win.1,
        children,
    };
    spread_node(&mut root, true, true, opts.border_status)?;
    Some(root)
}

/// `main-vertical` when `vertical` is true, `main-horizontal` otherwise.
/// Ported from `layout_set_main_v` / `layout_set_main_h`: the first pane
/// (window listing order) is the main pane; the rest share the remaining
/// strip.
fn main_tree(
    vertical: bool,
    ids: &[String],
    win: (u32, u32),
    opts: &LayoutOptions,
) -> Option<Cell> {
    if ids.is_empty() {
        return None;
    }
    if ids.len() == 1 {
        return Some(Cell::leaf(&ids[0], win.0, win.1));
    }
    let others = ids.len() - 1;

    if vertical {
        // Available width minus one column for the border between main
        // and other.
        let sx = win.0.checked_sub(1)?;
        let mainw = clamp_main(resolve_main_width(&opts.main_pane_width, sx), sx);
        let (mainw, otherw) = resolve_main_and_other(mainw, sx, &opts.other_pane_width);
        // Minimum height for the other strip, growing to the window.
        let sy = (others as u32 * (PANE_MINIMUM + 1))
            .saturating_sub(1)
            .max(win.1);

        let mut root = Cell::Node {
            dir: Dir::Row,
            w: mainw + otherw + 1,
            h: sy,
            children: vec![Cell::leaf(&ids[0], mainw, sy)],
        };
        if others == 1 {
            root.push_child(Cell::leaf(&ids[1], otherw, sy));
        } else {
            let mut other = Cell::Node {
                dir: Dir::Col,
                w: otherw,
                h: sy,
                children: ids[1..]
                    .iter()
                    .map(|id| Cell::leaf(id, otherw, PANE_MINIMUM))
                    .collect(),
            };
            // The other strip's edge flags: its parent chain runs through
            // the row root, which imposes no vertical constraint, so both
            // edges pass (tmux's walk: LEFTRIGHT ancestors are free).
            spread_node(&mut other, true, true, opts.border_status)?;
            root.push_child(other);
        }
        Some(root)
    } else {
        let sy = win.1.checked_sub(1)?;
        let mainh = clamp_main(resolve_main_height(&opts.main_pane_height, sy), sy);
        let (mainh, otherh) = resolve_main_and_other(mainh, sy, &opts.other_pane_height);
        let sx = (others as u32 * (PANE_MINIMUM + 1))
            .saturating_sub(1)
            .max(win.0);

        let mut root = Cell::Node {
            dir: Dir::Col,
            w: sx,
            h: mainh + otherh + 1,
            children: vec![Cell::leaf(&ids[0], sx, mainh)],
        };
        if others == 1 {
            root.push_child(Cell::leaf(&ids[1], sx, otherh));
        } else {
            let mut other = Cell::Node {
                dir: Dir::Row,
                w: sx,
                h: otherh,
                children: ids[1..]
                    .iter()
                    .map(|id| Cell::leaf(id, PANE_MINIMUM, otherh))
                    .collect(),
            };
            // Row-direction spread: tmux's border compensation lives only
            // in the stacked branch, so edge flags are irrelevant here;
            // pass the walk values anyway (top: other is not the root's
            // first child → false; bottom: it is the last → true).
            spread_node(&mut other, false, true, opts.border_status)?;
            root.push_child(other);
        }
        Some(root)
    }
}

/// `mainh + PANE_MINIMUM >= sy` clamp from `layout_set_main_*`: when the
/// configured main size would leave no room for the other pane, pin the
/// other pane at `PANE_MINIMUM` and give main the rest.
fn clamp_main(mainh: u32, sy: u32) -> u32 {
    if mainh + PANE_MINIMUM >= sy {
        if sy <= PANE_MINIMUM + PANE_MINIMUM {
            PANE_MINIMUM
        } else {
            sy - PANE_MINIMUM
        }
    } else {
        mainh
    }
}

/// Resolve `(main, other)` from `layout_set_main_*`: unset or zero
/// derives `other` as `base - main`; a valid non-zero `other-pane-*`
/// gives `other` its requested size and expands `main` to `base - other`
/// so `main + other + 1 == win`. An oversize `other` (or one that would
/// shrink `main` below its resolved size) falls back to
/// `(main, base - main)`.
fn resolve_main_and_other(main: u32, base: u32, raw: &str) -> (u32, u32) {
    let fallback = (main, base.saturating_sub(main));
    match parse_size_or_pct(raw, base) {
        None | Some(0) => fallback,
        Some(other) => {
            if other > base || base - other < main {
                fallback
            } else {
                (base - other, other)
            }
        }
    }
}

/// `layout_set_tiled`: a near-square grid, row-major over the window's
/// pane order, leftover columns/rows given to the last cell of each row
/// and to the last row.
fn tiled_tree(ids: &[String], win: (u32, u32), opts: &LayoutOptions) -> Option<Cell> {
    let n = ids.len();
    if n == 0 {
        return None;
    }
    if n == 1 {
        return Some(Cell::leaf(&ids[0], win.0, win.1));
    }
    let n = n as u32;

    // How many rows and columns are wanted (tmux's loop; 0 max columns
    // means unlimited).
    let mut rows: u32 = 1;
    let mut columns: u32 = 1;
    while rows * columns < n {
        rows += 1;
        if rows * columns < n && (opts.tiled_max_columns == 0 || columns < opts.tiled_max_columns) {
            columns += 1;
        }
    }

    let avail_w = win.0.checked_sub(columns - 1)?;
    let avail_h = win.1.checked_sub(rows - 1)?;
    let width = avail_w / columns;
    let height = avail_h / rows;
    if width < PANE_MINIMUM || height < PANE_MINIMUM {
        return None;
    }

    let sx = ((width + 1) * columns - 1).max(win.0);
    let sy = ((height + 1) * rows - 1).max(win.1);

    let mut root = Cell::Node {
        dir: Dir::Col,
        w: sx,
        h: sy,
        children: Vec::new(),
    };

    let mut next = 0usize;
    for row in 0..rows {
        let remaining = n - row * columns;
        if remaining == 0 {
            break;
        }
        let count = remaining.min(columns) as usize;
        // A single-cell row (or a single-column layout) becomes a direct
        // full-width leaf, exactly as tmux does.
        if remaining == 1 || columns == 1 {
            root.push_child(Cell::leaf(&ids[next], win.0, height));
            next += 1;
            continue;
        }
        let mut row_node = Cell::Node {
            dir: Dir::Row,
            w: win.0,
            h: height,
            children: Vec::new(),
        };
        for _ in 0..count {
            row_node.push_child(Cell::leaf(&ids[next], width, height));
            next += 1;
        }
        // Leftover columns go to the row's last cell.
        let used = count as u32 * (width + 1) - 1;
        if win.0 > used {
            row_node.widen_last(win.0 - used);
        }
        root.push_child(row_node);
    }

    // Leftover rows go to the last row as a whole (node or lone leaf).
    let used = rows * height + rows - 1;
    if win.1 > used {
        root.grow_last_col(win.1 - used);
    }

    Some(root)
}

impl Cell {
    fn push_child(&mut self, child: Cell) {
        if let Cell::Node { children, .. } = self {
            children.push(child);
        }
    }

    /// `layout_resize_adjust(..., LAYOUT_LEFTRIGHT, delta)` on the last
    /// child: widen it (and only it) by `delta`.
    fn widen_last(&mut self, delta: u32) {
        if let Cell::Node { children, .. } = self {
            if let Some(last) = children.last_mut() {
                match last {
                    Cell::Leaf { w, .. } => *w += delta,
                    Cell::Node { w, .. } => *w += delta,
                }
            }
        }
    }

    /// `layout_resize_adjust(..., LAYOUT_TOPBOTTOM, delta)` on the last
    /// child of the root: the row's own height grows, and because the
    /// row runs in the other direction, each of its leaves grows too.
    fn grow_last_col(&mut self, delta: u32) {
        if let Cell::Node { children, .. } = self {
            if let Some(last) = children.last_mut() {
                match last {
                    Cell::Leaf { h, .. } => *h += delta,
                    Cell::Node { h, children, .. } => {
                        *h += delta;
                        for child in children {
                            if let Cell::Leaf { h: leaf_h, .. } = child {
                                *leaf_h += delta;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Port of `layout_spread_cell` for the trees this module generates (all
/// children tiled, no floating panes). `node_top` / `node_bottom` are the
/// node's own window-edge flags from tmux's `layout_cell_is_top` /
/// `is_bottom` walk; the root passes `true, true`. Returns `None` when
/// the spread is impossible (mirroring tmux's bail-outs) so callers can
/// fall back to the stock command.
fn spread_node(
    node: &mut Cell,
    node_top: bool,
    node_bottom: bool,
    status: BorderStatus,
) -> Option<()> {
    let (size, n) = match node {
        Cell::Node {
            dir,
            w,
            h,
            children,
        } => {
            let n = children.len();
            if n <= 1 {
                return None;
            }
            let raw = match dir {
                Dir::Row => *w,
                Dir::Col => {
                    // With a pane status line on this node's window edge,
                    // tmux spreads one row less; the edge leaves get it
                    // back via the border bonus.
                    let mut size = *h;
                    if status == BorderStatus::Top && node_top {
                        size = size.saturating_sub(1);
                    }
                    if status == BorderStatus::Bottom && node_bottom {
                        size = size.saturating_sub(1);
                    }
                    size
                }
            };
            (raw, n)
        }
        Cell::Leaf { .. } => return None,
    };

    let n_u32 = u32::try_from(n).ok()?;
    if size < n_u32 - 1 {
        return None;
    }
    let each = (size - (n_u32 - 1)) / n_u32;
    if each == 0 {
        return None;
    }
    // Total used = n cells + (n - 1) border cells; `each` floors to keep
    // `used <= size`, so the subtraction cannot underflow. Written as
    // `size - n*(each+1) + 1` this used to underflow in u32 whenever
    // `n*(each+1) > size` (e.g. `main-horizontal` with 2 stacked others
    // at 15 rows: 15 - 2*8 + 1), panicking in debug before the +1.
    let used = n_u32 * each + (n_u32 - 1);
    let remainder = size - used;

    if let Cell::Node { dir, children, .. } = node {
        let node_dir = *dir;
        for (i, child) in children.iter_mut().enumerate() {
            let mut this = each;
            // Border bonus, Col direction only (see spread_sizes).
            if node_dir == Dir::Col {
                let is_first = i == 0;
                let is_last = i + 1 == n;
                let child_top = edge_flag(node_dir, is_first, node_top);
                let child_bottom = edge_flag(node_dir, is_last, node_bottom);
                if (status == BorderStatus::Top && child_top)
                    || (status == BorderStatus::Bottom && child_bottom)
                {
                    this += 1;
                }
            }
            if (i as u32) < remainder {
                this += 1;
            }
            match (node_dir, child) {
                (Dir::Row, Cell::Leaf { w, .. }) | (Dir::Row, Cell::Node { w, .. }) => *w = this,
                (Dir::Col, Cell::Leaf { h, .. }) | (Dir::Col, Cell::Node { h, .. }) => *h = this,
            }
        }
    }
    Some(())
}

// ─── Sidebar insertion ──────────────────────────────────────────────

/// Wrap the base tree with a full-height sidebar leaf at the window
/// edge, widening the root to the full window width. The base tree must
/// already be built at `(window_width - target - 1, window_height)` so
/// the sum tiles the window exactly.
fn with_sidebar(
    base: Cell,
    sidebar_id: &str,
    target: u32,
    win: (u32, u32),
    position: crate::cli::toggle::SidebarPosition,
) -> Cell {
    let side = Cell::leaf(sidebar_id, target, win.1);
    let base_w = base.w();
    let (children, w) = match position {
        crate::cli::toggle::SidebarPosition::Left => (vec![side, base], target + base_w + 1),
        crate::cli::toggle::SidebarPosition::Right => (vec![base, side], base_w + target + 1),
    };
    Cell::Node {
        dir: Dir::Row,
        w,
        h: win.1,
        children,
    }
}

/// Stamp each leaf with the `i` (pane index) tmux's parser maps back to
/// the pane in window listing order: cells are sorted by `i` and filled
/// with panes in listing order, so every leaf's `i` must be the listing
/// position of the pane meant to occupy it. Looking up each leaf's own
/// pane id preserves pane identity even when spatial DFS order differs
/// from window listing order (both for edge-pinned sidebar leaves and
/// for non-sidebar panes created via non-DFS split sequences).
fn stamp_indices(root: &Cell, pane_order: &[String]) -> Option<HashMap<String, u32>> {
    let position: HashMap<&str, u32> = pane_order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i as u32))
        .collect();
    let mut indices = HashMap::new();
    let complete = walk_leaves(root, &mut |leaf| {
        let Cell::Leaf { id, .. } = leaf else {
            return false;
        };
        let Some(&idx) = position.get(id.as_str()) else {
            return false;
        };
        // A duplicate leaf id (the same pane appearing twice) is a
        // construction bug: abort the stamp rather than emit a
        // duplicate index (the JSON parse would reject it with
        // "duplicate pane index").
        indices.insert(id.clone(), idx).is_none()
    });
    if !complete {
        return None;
    }
    Some(indices)
}

/// Visit every leaf depth-first in tree order. The callback returning
/// `false` aborts the walk (reported as `false` overall).
fn walk_leaves(cell: &Cell, f: &mut dyn FnMut(&Cell) -> bool) -> bool {
    match cell {
        Cell::Leaf { .. } => f(cell),
        Cell::Node { children, .. } => children.iter().all(|child| walk_leaves(child, f)),
    }
}

// ─── Validation and serialization ───────────────────────────────────

/// Mirror tmux's `layout_check` plus its JSON parse preconditions: node
/// children tile the parent exactly, every node has at least two
/// children, and leaves are at least `PANE_MINIMUM` in both dimensions.
fn validate_tree(cell: &Cell) -> Result<(), &'static str> {
    match cell {
        Cell::Leaf { w, h, .. } => {
            if *w < PANE_MINIMUM || *h < PANE_MINIMUM {
                return Err("cell below PANE_MINIMUM");
            }
            Ok(())
        }
        Cell::Node {
            dir,
            w,
            h,
            children,
        } => {
            if children.len() < 2 {
                return Err("node needs more than one child");
            }
            match dir {
                Dir::Row => {
                    let mut sum = 0u32;
                    for child in children {
                        if child.h() != *h {
                            return Err("row child height mismatch");
                        }
                        sum = sum.checked_add(child.w() + 1).ok_or("size overflow")?;
                    }
                    if sum - 1 != *w {
                        return Err("row children do not tile the parent");
                    }
                }
                Dir::Col => {
                    let mut sum = 0u32;
                    for child in children {
                        if child.w() != *w {
                            return Err("column child width mismatch");
                        }
                        sum = sum.checked_add(child.h() + 1).ok_or("size overflow")?;
                    }
                    if sum - 1 != *h {
                        return Err("column children do not tile the parent");
                    }
                }
            }
            for child in children {
                validate_tree(child)?;
            }
            Ok(())
        }
    }
}

/// Serialize a validated tree as tmux's JSON v2 layout, with offsets
/// computed the way `layout_fix_offsets` does and `i` values from
/// `indices`. The `a` (active) and `l` (last-visited) fields are omitted:
/// tmux keeps the current active pane when no cell claims it.
fn serialize_tree(root: &Cell, indices: &HashMap<String, u32>) -> String {
    let mut out = String::from("{\"V\":2,\"L\":");
    write_cell(&mut out, root, 0, 0, indices);
    out.push('}');
    out
}

fn write_cell(out: &mut String, cell: &Cell, x: u32, y: u32, indices: &HashMap<String, u32>) {
    match cell {
        Cell::Leaf { id, w, h } => {
            let index = indices.get(id).copied().unwrap_or(0);
            out.push_str(&format!(
                "{{\"t\":\"p\",\"w\":{w},\"h\":{h},\"x\":{x},\"y\":{y},\"i\":{index}}}"
            ));
        }
        Cell::Node {
            dir,
            w,
            h,
            children,
        } => {
            out.push_str(&format!(
                "{{\"t\":\"{}\",\"w\":{w},\"h\":{h},\"x\":{x},\"y\":{y},\"c\":[",
                dir.json_tag()
            ));
            let mut offset = match dir {
                Dir::Row => x,
                Dir::Col => y,
            };
            for (i, child) in children.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let (cx, cy) = match dir {
                    Dir::Row => (offset, y),
                    Dir::Col => (x, offset),
                };
                write_cell(out, child, cx, cy, indices);
                offset += match dir {
                    Dir::Row => child.w() + 1,
                    Dir::Col => child.h() + 1,
                };
            }
            out.push_str("]}");
        }
    }
}

// ─── tmux probing ───────────────────────────────────────────────────

/// One pane of the probed window, from a single `list-panes` call.
#[derive(Debug, Clone)]
struct PaneRow {
    id: String,
    role: String,
    floating: bool,
}

/// Everything the layout paths need about a window, batched into three
/// tmux round trips (list-panes, display-message, show-window-options).
struct WindowProbe {
    width: u32,
    height: u32,
    panes: Vec<PaneRow>,
    base: String,
    position: crate::cli::toggle::SidebarPosition,
    width_setting: String,
    width_max: String,
    opts: LayoutOptions,
}

fn probe_window(window_id: &str) -> Option<WindowProbe> {
    let panes_out = tmux::run_tmux(&[
        "list-panes",
        "-t",
        window_id,
        "-F",
        "#{pane_id}|#{@pane_role}|#{pane_floating}",
    ])?;

    let meta = tmux::display_message(
        window_id,
        "#{window_width}|#{window_height}|#{pane_border_status}|#{@sidebar_position}|#{@sidebar_width}|#{@sidebar_width_max}|#{@sidebar_layout_base}",
    );
    let mut meta = meta.splitn(7, '|');
    let width: u32 = meta.next()?.trim().parse().ok()?;
    let height: u32 = meta.next()?.trim().parse().ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let border_status = match meta.next().unwrap_or("").trim() {
        "top" => BorderStatus::Top,
        "bottom" => BorderStatus::Bottom,
        _ => BorderStatus::Off,
    };
    let position = crate::cli::toggle::SidebarPosition::from_setting(meta.next().unwrap_or(""));
    let width_setting = meta.next().unwrap_or("").to_string();
    let width_max = meta.next().unwrap_or("").to_string();
    let base = meta.next().unwrap_or("").to_string();

    // Window options: one global dump, parsed for the five settings the
    // builtins consult. Window-scoped overrides are not visible through
    // `show-window-options -gv`; the globals are what tmux's own
    // defaults live in and what virtually every config sets.
    let mut opts = LayoutOptions {
        border_status,
        ..LayoutOptions::default()
    };
    if let Some(globals) = tmux::run_tmux(&["show-window-options", "-gv"]) {
        for line in globals.lines() {
            let Some((name, value)) = line.split_once(' ') else {
                continue;
            };
            match name {
                "main-pane-height" => opts.main_pane_height = value.trim().to_string(),
                "main-pane-width" => opts.main_pane_width = value.trim().to_string(),
                "other-pane-height" => opts.other_pane_height = value.trim().to_string(),
                "other-pane-width" => opts.other_pane_width = value.trim().to_string(),
                "tiled-layout-max-columns" => {
                    opts.tiled_max_columns = value.trim().parse().unwrap_or(0);
                }
                _ => {}
            }
        }
    }

    let mut panes = Vec::new();
    for line in panes_out.lines() {
        let mut parts = line.splitn(3, '|');
        let Some(id) = parts.next() else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        panes.push(PaneRow {
            id: id.to_string(),
            role: parts.next().unwrap_or("").to_string(),
            floating: parts.next().unwrap_or("") == "1",
        });
    }
    if panes.is_empty() {
        return None;
    }

    Some(WindowProbe {
        width,
        height,
        panes,
        base,
        position,
        width_setting,
        width_max,
        opts,
    })
}

/// Whether this tmux parses JSON layout trees (the `"V":2` format,
/// introduced in tmux 3.8). Older versions fall back to the stock
/// command.
fn json_layouts_supported() -> bool {
    let version = tmux::run_tmux(&["-V"]).unwrap_or_default();
    version_supports_json_layouts(&version)
}

/// Pure version check behind [`json_layouts_supported`]: tmux gained
/// JSON layout trees (`{"V":2,"L":...}`) in 3.8. Tolerates the
/// distribution suffixes `tmux -V` prints (`tmux 3.8`, `tmux next-3.8`,
/// `tmux 3.8.1`).
fn version_supports_json_layouts(version: &str) -> bool {
    let digits = version
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_digit());
    let mut parts = digits.split('.');
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    let minor: Option<u32> = parts.next().and_then(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .ok()
    });
    match minor {
        Some(minor) => major > 3 || (major == 3 && minor >= 8),
        None => major > 3,
    }
}

// ─── Command entry points ───────────────────────────────────────────

/// `layouts` — dispatch for the apply and restore-base paths.
pub(crate) fn cmd_layouts(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        // Retired registration (superseded by the arrangement replay in
        // the maintain-width hook): accepted as a no-op so the stale
        // hook a server loaded from an older release never errors — the
        // conf's dedupe line removes it on the next plugin reload.
        Some("--keep") => 0,
        Some("--restore-base") => {
            if restore_base_builtin(args.get(1).map(String::as_str).unwrap_or("")) {
                0
            } else {
                1
            }
        }
        Some(name) => cmd_apply(name, args.get(1).map(String::as_str)),
        None => 0,
    }
}

/// Apply a sidebar-aware builtin to `window_id` (or the calling
/// context's window from the keybinding). On tmux without JSON layout
/// support, or whenever the smart tree cannot be built, falls back to
/// the plain stock `select-layout` so the key never does less than
/// tmux's own binding.
fn cmd_apply(name: &str, window_id: Option<&str>) -> i32 {
    let Some(window_id) = window_id.filter(|w| !w.is_empty()) else {
        return 0;
    };
    if !json_layouts_supported() {
        return passthrough_select_layout(window_id, name);
    }
    let Some(probe) = probe_window(window_id) else {
        return 0;
    };
    if probe.panes.len() < 2 {
        // Nothing to arrange (tmux's builtins no-op here too).
        return 0;
    }
    if probe.panes.iter().any(|pane| pane.floating) {
        crate::debug::log("layouts: floating panes are not supported yet; skipping");
        return 0;
    }

    let sidebar_ids: Vec<String> = probe
        .panes
        .iter()
        .filter(|pane| pane.role == "sidebar")
        .map(|pane| pane.id.clone())
        .collect();
    if sidebar_ids.len() > 1 {
        // Duplicate sidebar panes (a lost dedupe race) cannot be given
        // distinct cells without rearranging them; leave the window to
        // the stock command until the next toggle collapses them.
        return passthrough_select_layout(window_id, name);
    }
    let base_ids: Vec<String> = probe
        .panes
        .iter()
        .filter(|pane| pane.role != "sidebar")
        .map(|pane| pane.id.clone())
        .collect();
    if base_ids.is_empty() {
        return 0;
    }

    match build_window_layout(
        &probe,
        name,
        &base_ids,
        sidebar_ids.first().map(String::as_str),
    ) {
        Some(json) => {
            if tmux::run_tmux(&["select-layout", "-t", window_id, &json]).is_some() {
                let _ = tmux::set_window_option(window_id, SIDEBAR_LAYOUT_BASE, name);
            }
            0
        }
        None => {
            // Degenerate geometry (window too small for the pane count,
            // unknown builtin name): the stock command is the honest
            // fallback.
            passthrough_select_layout(window_id, name)
        }
    }
}

/// Drop the pane `pane_id` from the window's live layout tree and rescale
/// the surviving panes to fill the window, preserving their current
/// relative geometry. Computed *before* the pane is killed (while the
/// live tree still carries it) so the close path can preserve the
/// arrangement the user actually has on screen instead of replaying a
/// stored one over it.
///
/// Returns `None` when the live tree cannot be used — tmux < 3.8 (no
/// JSON `#{window_layout}`), a zoomed or floating-pane window, or an
/// unparseable/drifted tree — leaving callers to their legacy fallback.
pub(crate) fn layout_without_pane(window_id: &str, pane_id: &str) -> Option<String> {
    if window_id.is_empty() || pane_id.is_empty() || !json_layouts_supported() {
        return None;
    }
    let meta = tmux::display_message(
        window_id,
        "#{window_width}|#{window_height}|#{window_zoomed_flag}|#{window_layout}",
    );
    let mut fields = meta.splitn(4, '|');
    let width: u32 = fields.next()?.trim().parse().ok()?;
    let height: u32 = fields.next()?.trim().parse().ok()?;
    let zoomed = fields.next()?.trim() == "1";
    let layout = fields.next()?.to_string();
    if width == 0 || height == 0 || zoomed || layout.is_empty() {
        return None;
    }

    // Pane listing order (the index space `select-layout` stamps against)
    // and the floating guard in one call.
    let panes_out = tmux::run_tmux(&[
        "list-panes",
        "-t",
        window_id,
        "-F",
        "#{pane_id}|#{pane_floating}",
    ])?;
    let mut pane_order = Vec::new();
    for line in panes_out.lines() {
        let Some((id, floating)) = line.split_once('|') else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        if floating == "1" {
            return None;
        }
        pane_order.push(id.to_string());
    }
    layout_tree_without_pane(&layout, &pane_order, pane_id, (width, height))
}

/// Pure core of [`layout_without_pane`]: prune `remove_id` from the parsed
/// JSON layout and rescale the survivors to `win`. Extracted so the tree
/// surgery and rescaling are unit-testable without a tmux server.
fn layout_tree_without_pane(
    layout: &str,
    pane_order: &[String],
    remove_id: &str,
    win: (u32, u32),
) -> Option<String> {
    let tree = parse_layout_json(layout, pane_order)?;
    let (pruned, removed) = prune_leaf(tree, remove_id);
    if !removed {
        return None;
    }
    let mut tree = pruned?;
    let remaining: Vec<String> = pane_order
        .iter()
        .filter(|id| id.as_str() != remove_id)
        .cloned()
        .collect();
    if remaining.is_empty() {
        return None;
    }
    rescale_cell(&mut tree, win.0, win.1)?;
    validate_tree(&tree).ok()?;
    // The rebuilt tree must describe exactly the surviving panes: a
    // drifted snapshot would make `select-layout` reject the tree or
    // index the wrong pane.
    let mut leaves = Vec::new();
    collect_leaf_ids(&tree, &mut leaves);
    leaves.sort();
    let mut expected = remaining.clone();
    expected.sort();
    if leaves != expected {
        return None;
    }
    let indices = stamp_indices(&tree, &remaining)?;
    Some(serialize_tree(&tree, &indices))
}

/// Remove the leaf for `id` from `cell`, collapsing any split node left
/// with a single child into that child. Returns `(remaining, removed)`:
/// `remaining` is `None` when the removed leaf made the subtree empty.
fn prune_leaf(cell: Cell, remove_id: &str) -> (Option<Cell>, bool) {
    match cell {
        Cell::Leaf { id, .. } if id == remove_id => (None, true),
        Cell::Leaf { id, w, h } => (Some(Cell::Leaf { id, w, h }), false),
        Cell::Node {
            dir,
            w,
            h,
            children,
        } => {
            let mut removed = false;
            let mut kept = Vec::with_capacity(children.len());
            for child in children {
                let (maybe_child, child_removed) = prune_leaf(child, remove_id);
                removed |= child_removed;
                if let Some(child) = maybe_child {
                    kept.push(child);
                }
            }
            if !removed {
                return (
                    Some(Cell::Node {
                        dir,
                        w,
                        h,
                        children: kept,
                    }),
                    false,
                );
            }
            if kept.len() == 1 {
                return (kept.into_iter().next(), true);
            }
            (
                Some(Cell::Node {
                    dir,
                    w,
                    h,
                    children: kept,
                }),
                true,
            )
        }
    }
}

/// Rebuild the recorded base builtin over the window's remaining panes.
/// Retained as a legacy close-path fallback for windows whose live layout
/// cannot be rebuilt (`layout_without_pane` returns `None`), and for the
/// explicit `layouts --restore-base` command. Returns `false` when no
/// base is recorded or the rebuild fails.
pub(crate) fn restore_base_builtin(window_id: &str) -> bool {
    if window_id.is_empty() {
        return false;
    }
    let Some(probe) = probe_window(window_id) else {
        return false;
    };
    if probe.panes.iter().any(|pane| pane.floating) {
        crate::debug::log("layouts: floating panes are not supported yet; skipping restore");
        return false;
    }
    let base = probe.base.trim();
    if base.is_empty() {
        return false;
    }
    let ids: Vec<String> = probe
        .panes
        .iter()
        .filter(|pane| pane.role != "sidebar")
        .map(|pane| pane.id.clone())
        .collect();
    if ids.is_empty() {
        return false;
    }
    let Some(tree) = builtin_tree(base, &ids, (probe.width, probe.height), &probe.opts) else {
        return false;
    };
    if validate_tree(&tree).is_err() {
        return false;
    }
    let Some(indices) = stamp_indices(&tree, &ids) else {
        return false;
    };
    let json = serialize_tree(&tree, &indices);
    tmux::run_tmux(&["select-layout", "-t", window_id, &json]).is_some()
}

/// Build the full-window JSON for a builtin plus its sidebar slice:
/// base tree at the reduced width, sidebar leaf wrapped at the edge,
/// indices stamped, tree validated. `None` means fall back.
fn build_window_layout(
    probe: &WindowProbe,
    name: &str,
    base_ids: &[String],
    sidebar_pane: Option<&str>,
) -> Option<String> {
    let (base_width, sidebar_target) = match sidebar_pane {
        Some(_) => {
            let target = resolve_sidebar_target(probe)?;
            let base_width = probe.width.checked_sub(target + 1)?;
            if base_width < PANE_MINIMUM {
                return None;
            }
            (base_width, Some(target))
        }
        None => (probe.width, None),
    };

    let mut tree = builtin_tree(name, base_ids, (base_width, probe.height), &probe.opts)?;
    if let (Some(sidebar_pane), Some(target)) = (sidebar_pane, sidebar_target) {
        tree = with_sidebar(
            tree,
            sidebar_pane,
            target,
            (probe.width, probe.height),
            probe.position,
        );
    }
    validate_tree(&tree).ok()?;
    let pane_order: Vec<String> = probe.panes.iter().map(|pane| pane.id.clone()).collect();
    let indices = stamp_indices(&tree, &pane_order)?;
    Some(serialize_tree(&tree, &indices))
}

/// Resolve the sidebar's target width in cells for the probed window
/// (percentage expansion + `@sidebar_width_max` cap, shared with the
/// toggle path). `None` when the resolution is unusable.
fn resolve_sidebar_target(probe: &WindowProbe) -> Option<u32> {
    let cells = crate::cli::toggle::sidebar_width_cells_with(
        "",
        &probe.width_setting,
        &probe.width_max,
        probe.width,
    );
    cells.trim().parse().ok()
}

// ─── Arrangement replay (resize drift correction) ───────────────────

/// Window-scoped rolling snapshot of the window's arrangement: the raw
/// `#{window_layout}` string as last observed by the maintain-width
/// hook. Refreshed on every hook firing that does not resize the window,
/// so it is never more than one event behind the user's last split,
/// kill, or manual resize; rescaled and re-applied when the window
/// changes size. Cleared by every sidebar close path. The feature
/// switch is `@sidebar_layout_replay` (read batched in `probe_replay`;
/// seeded `on` by the conf — unset means on inside the binary).
pub(crate) const SIDEBAR_LAYOUT_SNAPSHOT: &str = "@sidebar_layout_snapshot";

/// Whether the `@sidebar_layout_replay` switch enables replay (unset or
/// case-insensitive `"on"`). Pure so the Regime 1 fast path can run
/// before spawning `tmux -V`.
fn replay_enabled(switch: &str) -> bool {
    let switch = switch.trim();
    switch.is_empty() || switch.eq_ignore_ascii_case("on")
}

/// One batched probe of everything the replay decides on. `layout` is
/// the live `#{window_layout}`, `snapshot` the stored
/// [`SIDEBAR_LAYOUT_SNAPSHOT`].
struct ReplayProbe {
    width: u32,
    height: u32,
    zoomed: bool,
    width_setting: String,
    width_max: String,
    replay_switch: String,
    layout: String,
    snapshot: String,
}

fn probe_replay(window_id: &str) -> Option<ReplayProbe> {
    let meta = tmux::display_message(
        window_id,
        "#{window_width}|#{window_height}|#{window_zoomed_flag}|#{@sidebar_width}|#{@sidebar_width_max}|#{@sidebar_layout_replay}|#{window_layout}|#{@sidebar_layout_snapshot}",
    );
    let mut fields = meta.splitn(8, '|');
    let width: u32 = fields.next()?.trim().parse().ok()?;
    let height: u32 = fields.next()?.trim().parse().ok()?;
    let zoomed = fields.next()?.trim() == "1";
    let width_setting = fields.next()?.to_string();
    let width_max = fields.next()?.to_string();
    let replay_switch = fields.next()?.to_string();
    let layout = fields.next()?.to_string();
    let snapshot = fields.next()?.to_string();
    Some(ReplayProbe {
        width,
        height,
        zoomed,
        width_setting,
        width_max,
        replay_switch,
        layout,
        snapshot,
    })
}

/// The maintain-width hook's replay, run for every window with a
/// role-tagged split sidebar on each firing. Three regimes:
///
/// 1. Nothing changed since the last observation (stored snapshot equals
///    the live layout — the overwhelmingly common firing): return
///    without a single write.
/// 2. The layout changed at constant size (a pane split, closed, or
///    manually resized; a stock builtin applied): the changed arrangement
///    is the user's newest intent, so it becomes the new snapshot. No
///    geometry is touched — a manual sidebar resize or a deliberate
///    stock M-6/M-7 keeps what it produced.
/// 3. The window changed size (a session switch into a stale-sized
///    window with `window-size latest`, a client resize, an attach): the
///    stored snapshot is rescaled proportionally to the new size with
///    the sidebar leaf pinned to its configured width, and applied via
///    `select-layout`. tmux's own redistribution cannot be corrected
///    after the fact (it equalizes one column at a time, at every tree
///    level), so the recorded pre-resize arrangement is the only usable
///    source of truth.
///
/// Guards, in order: zoomed windows (the zoom layout is transient —
/// neither replayed nor snapshotted), floating panes (not supported by
/// the tree model), unparseable snapshots, and pane-set mismatches (a
/// pane opened or closed since the snapshot — self-heals by refreshing).
/// Every failure path degrades to regime 2 (refresh the snapshot), so
/// the worst case is "no correction this firing", never a wrong layout.
///
/// After a replay tmux's live `#{window_layout}` is re-read and stored
/// as the new snapshot (capturing tmux's `"I"`/`"a"` fields): hook
/// re-fires then see regime 1 and stay silent. The replay is therefore
/// idempotent under the multi-hook double fires `run-shell -b` produces.
///
/// Returns `true` when replay applied a layout that pinned the sidebar
/// to its configured width, so `cmd_maintain_width` can skip the
/// redundant fallback `reclamp_sidebar_width`.
pub(crate) fn maintain_window_layout(window_id: &str, sidebar_pane: &str) -> bool {
    let Some(probe) = probe_replay(window_id) else {
        return false;
    };
    if probe.width == 0 || probe.height == 0 || probe.zoomed || probe.layout.is_empty() {
        return false;
    }
    if !replay_enabled(&probe.replay_switch) {
        return false;
    }

    // Regime 1: the live layout is exactly what was last observed —
    // the overwhelmingly common firing (our own writes, hook re-fires,
    // state-only churn). Return before any further probing (including
    // `tmux -V`): the one batched display-message above is the whole
    // cost. (The layout string carries the window size in its root, so
    // equality also proves the size is unchanged.)
    if probe.snapshot == probe.layout {
        return false;
    }

    // Something changed. The replay needs JSON layout trees (the
    // snapshot grammar); on older tmux nothing is ever snapshotted and
    // the caller's width re-clamp remains the only maintenance.
    if !json_layouts_supported() {
        return false;
    }

    // Current pane identity: listing order (for index stamping) and the
    // floating guard.
    let panes_out = tmux::run_tmux(&[
        "list-panes",
        "-t",
        window_id,
        "-F",
        "#{pane_id}|#{pane_floating}",
    ])
    .unwrap_or_default();
    let mut pane_order: Vec<String> = Vec::new();
    for line in panes_out.lines() {
        let mut parts = line.splitn(2, '|');
        let Some(id) = parts.next() else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        if parts.next().unwrap_or("") == "1" {
            // A floating pane in the window: the tree model does not
            // cover it. Leave both geometry and snapshot alone.
            return false;
        }
        pane_order.push(id.to_string());
    }
    if pane_order.is_empty() {
        return false;
    }

    // The live layout differs from the snapshot. Either the arrangement
    // changed at this size (regime 2: accept it), or the window changed
    // size under a recorded arrangement (regime 3: correct it).
    let Some(mut tree) = parse_layout_json(&probe.snapshot, &pane_order) else {
        // Missing, foreign-grammar (tmux < 3.8 classic), or unresolvable
        // snapshot: nothing to replay from. Baseline what is on screen.
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    };
    let same_size = tree.w() == probe.width && tree.h() == probe.height;
    if same_size {
        // Regime 2 — constant-size layout change. Refresh only.
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    }

    // Regime 3 — the window changed size. The snapshot must describe
    // exactly the panes that exist now: any drift (a pane opened or
    // closed since it was written) makes the tree unbuildable for the
    // current window, and the honest fallback is to baseline the live
    // layout instead of forcing a stale arrangement.
    let mut snapshot_leaf_ids: Vec<String> = Vec::new();
    collect_leaf_ids(&tree, &mut snapshot_leaf_ids);
    let mut current_ids: Vec<String> = pane_order.clone();
    snapshot_leaf_ids.sort();
    current_ids.sort();
    if snapshot_leaf_ids != current_ids {
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    }

    if rescale_cell(&mut tree, probe.width, probe.height).is_none() {
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    }
    // Pin the sidebar to its configured share. Clone before pinning so
    // a failed pin keeps the unmutated valid proportional tree; target
    // resolution can also fail for a raw-setting width (a unit tmux
    // accepts for split-window -l but cells math does not).
    let target = crate::cli::toggle::sidebar_width_cells_with(
        window_id,
        &probe.width_setting,
        &probe.width_max,
        probe.width,
    );
    let mut pinned = false;
    if let Ok(target) = target.trim().parse::<u32>() {
        let mut candidate = tree.clone();
        if pin_sidebar_leaf(
            &mut candidate,
            sidebar_pane,
            target,
            probe.width,
            probe.height,
        ) {
            tree = candidate;
            pinned = true;
        }
    }
    if validate_tree(&tree).is_err() {
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    }
    let Some(indices) = stamp_indices(&tree, &pane_order) else {
        store_layout_snapshot(window_id, &probe.layout);
        return false;
    };
    let json = serialize_tree(&tree, &indices);
    if tmux::run_tmux(&["select-layout", "-t", window_id, &json]).is_some() {
        // Re-read tmux's canonical live `#{window_layout}` (which carries
        // `"I"`/`"a"` fields that `serialize_tree` omits) so the hook
        // re-fire matches exactly and takes the Regime 1 fast path.
        let live = tmux::display_message(window_id, "#{window_layout}");
        let snapshot = if live.is_empty() { &json } else { &live };
        store_layout_snapshot(window_id, snapshot);
        return pinned;
    } else {
        store_layout_snapshot(window_id, &probe.layout);
    }
    false
}

fn store_layout_snapshot(window_id: &str, layout: &str) {
    if layout.is_empty() {
        return;
    }
    let _ = tmux::set_window_option(
        window_id,
        SIDEBAR_LAYOUT_SNAPSHOT,
        &tmux::sanitize_option_value(layout),
    );
}

/// Parse tmux's JSON layout tree (`{"V":2,"L":...}`, the grammar
/// `#{window_layout}` emits on tmux 3.8+) into a [`Cell`] tree. Leaf
/// identity comes from the `"I"` pane-id field tmux itself writes; a
/// leaf carrying only `"i"` (a tree this binary serialized —
/// `serialize_tree` omits `"I"`) resolves through `pane_order[i]`, the
/// listing order the index was stamped against. `None` for anything
/// that does not parse or whose indices do not resolve.
fn parse_layout_json(layout: &str, pane_order: &[String]) -> Option<Cell> {
    let value: serde_json::Value = serde_json::from_str(layout).ok()?;
    let tree = value.get("L").unwrap_or(&value);
    parse_cell(tree, pane_order)
}

fn parse_cell(value: &serde_json::Value, pane_order: &[String]) -> Option<Cell> {
    let w = u32::try_from(value.get("w")?.as_u64()?).ok()?;
    let h = u32::try_from(value.get("h")?.as_u64()?).ok()?;
    match value.get("t")?.as_str()? {
        "p" => {
            let id = match value.get("I").and_then(serde_json::Value::as_str) {
                Some(id) => id.to_string(),
                None => {
                    let index = usize::try_from(value.get("i")?.as_u64()?).ok()?;
                    pane_order.get(index)?.clone()
                }
            };
            Some(Cell::Leaf { id, w, h })
        }
        tag @ ("h" | "v") => {
            let children_value = value.get("c")?.as_array()?;
            let mut children = Vec::with_capacity(children_value.len());
            for child in children_value {
                children.push(parse_cell(child, pane_order)?);
            }
            Some(Cell::Node {
                dir: if tag == "h" { Dir::Row } else { Dir::Col },
                w,
                h,
                children,
            })
        }
        _ => None,
    }
}

fn collect_leaf_ids(cell: &Cell, out: &mut Vec<String>) {
    match cell {
        Cell::Leaf { id, .. } => out.push(id.clone()),
        Cell::Node { children, .. } => {
            for child in children {
                collect_leaf_ids(child, out);
            }
        }
    }
}

/// Redistribute `old_sizes` (one entry per child of a split node) into
/// `size` cells excluding the `n - 1` border separators, keeping each
/// child's proportion of the old distribution. Floors at one cell per
/// child, hands the remainder to the largest fractional shares (ties to
/// the earlier child, like tmux's own spread), and returns `None` when
/// the children cannot fit — mirroring `layout_spread_cell`'s
/// precondition.
fn spread_proportional(old_sizes: &[u32], size: u32) -> Option<Vec<u32>> {
    let n = old_sizes.len();
    let n_u32 = u32::try_from(n).ok()?;
    if n == 0 || size < n_u32 - 1 {
        return None;
    }
    let avail = size - (n_u32 - 1);
    if avail < n_u32 {
        // Every child needs at least one cell: below this, tmux's own
        // spread bails (each == 0).
        return None;
    }
    let total: u64 = old_sizes.iter().map(|s| u64::from(*s)).sum();
    if total == 0 {
        return None;
    }
    let mut result = vec![0u32; n];
    let mut pinned = vec![false; n];
    let mut remaining_avail = u64::from(avail);

    loop {
        let active_total: u64 = old_sizes
            .iter()
            .enumerate()
            .filter(|(i, _)| !pinned[*i])
            .map(|(_, s)| u64::from(*s))
            .sum();
        if active_total == 0 {
            return None;
        }

        let mut pinned_this_pass: u64 = 0;
        let mut assigned: u64 = 0;
        let mut fracs: Vec<(usize, u64)> = Vec::new();

        for (i, &old) in old_sizes.iter().enumerate() {
            if pinned[i] {
                continue;
            }
            let scaled = remaining_avail * u64::from(old);
            let floor = u32::try_from(scaled / active_total).ok()?;
            if floor == 0 {
                // Heavy shrink floored this child below the one-cell
                // minimum: pin it to 1 and re-spread the remaining
                // budget across the unpinned siblings so the sum never
                // exceeds `avail`.
                result[i] = 1;
                pinned[i] = true;
                pinned_this_pass += 1;
            } else {
                result[i] = floor;
                assigned += u64::from(floor);
                fracs.push((i, scaled % active_total));
            }
        }

        if pinned_this_pass > 0 {
            remaining_avail -= pinned_this_pass;
            continue;
        }

        let mut remainder = remaining_avail - assigned;
        fracs.sort_by(|(a_idx, a_frac), (b_idx, b_frac)| b_frac.cmp(a_frac).then(a_idx.cmp(b_idx)));
        for (index, _) in fracs {
            if remainder == 0 {
                break;
            }
            result[index] += 1;
            remainder -= 1;
        }
        return Some(result);
    }
}

/// Rescale `cell` to `(w, h)`: a leaf takes the sizes outright; a node
/// keeps its direction, passes the shared dimension down to every
/// child, and redistributes the split dimension proportionally over the
/// children's old shares. Returns `None` when any level cannot fit its
/// children (the caller baselines the live layout instead).
fn rescale_cell(cell: &mut Cell, w: u32, h: u32) -> Option<()> {
    match cell {
        Cell::Leaf {
            w: leaf_w,
            h: leaf_h,
            ..
        } => {
            *leaf_w = w;
            *leaf_h = h;
        }
        Cell::Node { dir, children, .. } => match *dir {
            Dir::Row => {
                let old: Vec<u32> = children.iter().map(Cell::w).collect();
                let sizes = spread_proportional(&old, w)?;
                for (child, size) in children.iter_mut().zip(sizes) {
                    rescale_cell(child, size, h)?;
                }
            }
            Dir::Col => {
                let old: Vec<u32> = children.iter().map(Cell::h).collect();
                let sizes = spread_proportional(&old, h)?;
                for (child, size) in children.iter_mut().zip(sizes) {
                    rescale_cell(child, w, size)?;
                }
            }
        },
    }
    if let Cell::Node {
        w: node_w,
        h: node_h,
        ..
    } = cell
    {
        *node_w = w;
        *node_h = h;
    }
    Some(())
}

/// Pin the sidebar leaf of an already-rescaled tree back to `target`
/// columns, handing the difference to its sibling subtrees: the sidebar
/// created by `toggle` is a direct child of the window's root row (tmux
/// inserts it beside the split target), whether the other children are
/// plain leaves or a nested subtree from a sidebar-aware layout apply.
/// Each sibling is rescaled proportionally to its post-rescale width so
/// the row tiles the window exactly. Returns `false` when the tree does
/// not have the sidebar as a direct root child (a stock builtin nested
/// it deeper) — the caller keeps the purely proportional result then,
/// and the next sidebar-aware layout apply restores the pinned shape.
fn pin_sidebar_leaf(
    root: &mut Cell,
    sidebar_id: &str,
    target: u32,
    window_w: u32,
    window_h: u32,
) -> bool {
    if target < PANE_MINIMUM {
        return false;
    }
    let Cell::Node { dir, children, .. } = root else {
        return false;
    };
    if *dir != Dir::Row || children.len() < 2 {
        return false;
    }
    let Some(side_index) = children.iter().position(|child| leaf_is(child, sidebar_id)) else {
        return false;
    };
    // The siblings must fill `window_w - target` minus the root's
    // borders — as a spread input that is `window_w - target - 1`
    // regardless of the sibling count (the spread subtracts the
    // siblings' own borders internally).
    let Some(spread_size) = window_w.checked_sub(target + 1) else {
        return false;
    };
    let old: Vec<u32> = children
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != side_index)
        .map(|(_, child)| child.w())
        .collect();
    let Some(sizes) = spread_proportional(&old, spread_size) else {
        return false;
    };
    let mut updated = children.clone();
    let mut sizes = sizes.into_iter();
    for (index, child) in updated.iter_mut().enumerate() {
        if index == side_index {
            let Cell::Leaf { w, h, .. } = child else {
                return false;
            };
            *w = target;
            *h = window_h;
        } else {
            let size = sizes.next().unwrap_or(0);
            if rescale_cell(child, size, window_h).is_none() {
                return false;
            }
        }
    }
    *children = updated;
    true
}

fn leaf_is(cell: &Cell, id: &str) -> bool {
    matches!(cell, Cell::Leaf { id: leaf_id, .. } if leaf_id.as_str() == id)
}

/// tmux < 3.8 (no JSON layout parsing) and degenerate geometries fall
/// back to the plain stock command, so the key never does less than
/// tmux's own `select-layout <name>`. A failed command is no longer
/// silent: it traces and reports 1 (audit 2026-11-25 L-cli-2).
fn passthrough_select_layout(window_id: &str, name: &str) -> i32 {
    match tmux::run_tmux(&["select-layout", "-t", window_id, name]) {
        Some(_) => 0,
        None => {
            crate::debug::log(&format!(
                "layouts: select-layout {name} failed for window {window_id}"
            ));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("%{i}")).collect()
    }

    fn leaves_of(cell: &Cell) -> Vec<(String, u32, u32)> {
        match cell {
            Cell::Leaf { id, w, h } => vec![(id.clone(), *w, *h)],
            Cell::Node { children, .. } => children.iter().flat_map(leaves_of).collect(),
        }
    }

    fn no_opts() -> LayoutOptions {
        LayoutOptions {
            main_pane_height: "24".into(),
            main_pane_width: "80".into(),
            ..LayoutOptions::default()
        }
    }

    // ─── spread (via even_tree, the spread_node caller) ────────────

    #[test]
    fn spread_gives_remainder_to_the_first_children() {
        // 160 columns, 2 panes: each (160-1)/2 = 79, remainder 1.
        let tree = even_tree(Dir::Row, &ids(2), (160, 40), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![("%0".into(), 80, 40), ("%1".into(), 79, 40)]
        );
        // 40 rows, 3 panes: each (40-2)/3 = 12, remainder 2.
        let tree = even_tree(Dir::Col, &ids(3), (160, 40), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 13),
                ("%1".into(), 160, 13),
                ("%2".into(), 160, 12),
            ]
        );
    }

    #[test]
    fn spread_adds_the_border_bonus_to_edge_children_only() {
        // pane-border-status=top: the spread runs one row short (the
        // status line) and the first stacked child gets both the border
        // bonus and the remainder: 12+1+1.
        let opts = LayoutOptions {
            border_status: BorderStatus::Top,
            ..no_opts()
        };
        let tree = even_tree(Dir::Col, &ids(3), (160, 40), &opts).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 14),
                ("%1".into(), 160, 12),
                ("%2".into(), 160, 12),
            ]
        );
        // bottom: the last child gets the border bonus; the remainder
        // went to the first: 12+1(rem), 12, 12+1(border).
        let opts = LayoutOptions {
            border_status: BorderStatus::Bottom,
            ..no_opts()
        };
        let tree = even_tree(Dir::Col, &ids(3), (160, 40), &opts).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 13),
                ("%1".into(), 160, 12),
                ("%2".into(), 160, 13),
            ]
        );
    }

    #[test]
    fn spread_bails_when_children_cannot_fit() {
        // Too many panes for the window: tmux's spread bails (each == 0)
        // and the builtin no-ops; the caller falls back to the stock
        // command.
        assert!(even_tree(Dir::Row, &ids(3), (4, 40), &no_opts()).is_none());
        assert!(even_tree(Dir::Col, &ids(3), (160, 4), &no_opts()).is_none());
    }

    // ─── even trees ─────────────────────────────────────────────────

    #[test]
    fn even_vertical_stacks_panes_at_full_width() {
        let tree = even_tree(Dir::Col, &ids(3), (160, 40), &no_opts()).unwrap();
        assert_eq!(tree.w(), 160);
        assert_eq!(tree.h(), 40);
        // spread(40, 3) = 13, 13, 12
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 13),
                ("%1".into(), 160, 13),
                ("%2".into(), 160, 12),
            ]
        );
    }

    #[test]
    fn even_horizontal_places_panes_side_by_side() {
        let tree = even_tree(Dir::Row, &ids(2), (160, 40), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![("%0".into(), 80, 40), ("%1".into(), 79, 40)]
        );
    }

    // ─── main trees ─────────────────────────────────────────────────

    #[test]
    fn main_vertical_gives_the_first_pane_the_main_width() {
        // 160-wide window minus the border: sx = 159, main 80, other 79.
        let tree = main_tree(true, &ids(3), (160, 40), &no_opts()).unwrap();
        assert_eq!(tree.w(), 160);
        assert_eq!(tree.h(), 40);
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 80, 40),
                ("%1".into(), 79, 20),
                ("%2".into(), 79, 19),
            ]
        );
    }

    #[test]
    fn main_vertical_clamps_when_main_pane_width_would_starve_the_rest() {
        // main-pane-width 158 in a 160-wide window: sx = 159, mainw + 1
        // >= sx → mainw = 158, otherw = 1.
        let opts = LayoutOptions {
            main_pane_width: "158".into(),
            ..no_opts()
        };
        let tree = main_tree(true, &ids(2), (160, 40), &opts).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![("%0".into(), 158, 40), ("%1".into(), 1, 40)]
        );
    }

    #[test]
    fn main_horizontal_stacks_the_main_pane_on_top() {
        // 40 rows minus the border: sy = 39, main-pane-height 24, other 15.
        // Two others spread across 160 columns: 80, 79.
        let tree = main_tree(false, &ids(3), (160, 40), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 24),
                ("%1".into(), 80, 15),
                ("%2".into(), 79, 15),
            ]
        );
    }

    #[test]
    fn main_horizontal_spreads_two_other_panes_across_the_bottom() {
        let tree = main_tree(false, &ids(3), (160, 40), &no_opts()).unwrap();
        let leaves = leaves_of(&tree);
        assert_eq!(leaves[1], ("%1".into(), 80, 15));
        assert_eq!(leaves[2], ("%2".into(), 79, 15));
    }

    // ─── tiled ──────────────────────────────────────────────────────

    #[test]
    fn tiled_builds_a_grid_with_the_last_cell_taking_the_leftovers() {
        // 5 panes in 100x30: rows=3, columns=2; width 49, height 9; the
        // leftover column goes to each row's last pane and the leftover
        // rows to the last (single-pane, full-width) row.
        let tree = tiled_tree(&ids(5), (100, 30), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 49, 9),
                ("%1".into(), 50, 9),
                ("%2".into(), 49, 9),
                ("%3".into(), 50, 9),
                ("%4".into(), 100, 10),
            ]
        );
    }

    #[test]
    fn tiled_single_column_or_trailing_single_cell_rows_go_full_width() {
        // 3 panes in 80x30: tmux's loop lands on rows=2, columns=2 —
        // width (80-1)/2 = 39, height (30-1)/2 = 14; the leftover column
        // goes to each row's last pane and the leftover rows to the last
        // (single-pane, full-width) row.
        let tree = tiled_tree(&ids(3), (80, 30), &no_opts()).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 39, 14),
                ("%1".into(), 40, 14),
                ("%2".into(), 80, 15),
            ]
        );
        // With columns forced to 1 by tiled-layout-max-columns: rows=3,
        // height (30-2)/3 = 9, leftover rows to the last leaf.
        let opts = LayoutOptions {
            tiled_max_columns: 1,
            ..no_opts()
        };
        let tree = tiled_tree(&ids(3), (80, 30), &opts).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 80, 9),
                ("%1".into(), 80, 9),
                ("%2".into(), 80, 10),
            ]
        );
    }

    #[test]
    fn tiled_tree_returns_none_when_panes_cannot_fit_in_small_window() {
        // Too many panes for the window dimensions: checked_sub prevents
        // underflow when borders alone exceed window width/height, and
        // sub-minimum cells return None so callers fall back cleanly.
        assert!(tiled_tree(&ids(16), (2, 2), &no_opts()).is_none());
        assert!(tiled_tree(&ids(9), (4, 4), &no_opts()).is_none());
        assert!(tiled_tree(&ids(4), (2, 10), &no_opts()).is_none());
        assert!(tiled_tree(&ids(4), (10, 2), &no_opts()).is_none());
        // Exact minimum fit for a 2x2 grid: 2 panes + 1 border = 3 in each axis.
        let fit = tiled_tree(&ids(4), (3, 3), &no_opts()).unwrap();
        assert!(validate_tree(&fit).is_ok());
    }

    // ─── sidebar wrap + index stamping ──────────────────────────────

    #[test]
    fn with_sidebar_wraps_the_base_tree_at_the_left_edge() {
        let base = Cell::leaf("%0", 129, 40);
        let tree = with_sidebar(
            base,
            "%1",
            30,
            (160, 40),
            crate::cli::toggle::SidebarPosition::Left,
        );
        assert_eq!(tree.w(), 160);
        assert_eq!(
            leaves_of(&tree),
            vec![("%1".into(), 30, 40), ("%0".into(), 129, 40)]
        );
    }

    #[test]
    fn with_sidebar_wraps_at_the_right_edge_for_right_position() {
        let base = Cell::leaf("%0", 129, 40);
        let tree = with_sidebar(
            base,
            "%1",
            30,
            (160, 40),
            crate::cli::toggle::SidebarPosition::Right,
        );
        assert_eq!(
            leaves_of(&tree),
            vec![("%0".into(), 129, 40), ("%1".into(), 30, 40)]
        );
    }

    #[test]
    fn stamp_indices_maps_leaves_to_their_panes_listing_position() {
        // Listing order: %0 (regular), %1 (sidebar), %2 (regular). The
        // sidebar leaf sits spatially first but must carry %1's listing
        // index; every leaf resolves by its own pane id.
        let pane_order = vec!["%0".to_string(), "%1".to_string(), "%2".to_string()];
        let tree = Cell::Node {
            dir: Dir::Row,
            w: 160,
            h: 40,
            children: vec![
                Cell::leaf("%1", 30, 40),
                Cell::leaf("%0", 80, 40),
                Cell::leaf("%2", 79, 40),
            ],
        };
        let indices = stamp_indices(&tree, &pane_order).unwrap();
        assert_eq!(indices["%1"], 1);
        assert_eq!(indices["%0"], 0);
        assert_eq!(indices["%2"], 2);
    }

    #[test]
    fn stamp_indices_preserves_listing_order_when_dfs_order_differs() {
        // Create %0, split right %1, then split %0 vertically %2:
        // listing order is [%0, %1, %2] while DFS order is [%0, %2, %1].
        // Each leaf must carry its own listing index so resize replay
        // never swaps %1 and %2.
        let pane_order = vec!["%0".to_string(), "%1".to_string(), "%2".to_string()];
        let tree = Cell::Node {
            dir: Dir::Row,
            w: 160,
            h: 40,
            children: vec![
                Cell::Node {
                    dir: Dir::Col,
                    w: 80,
                    h: 40,
                    children: vec![Cell::leaf("%0", 80, 20), Cell::leaf("%2", 80, 19)],
                },
                Cell::leaf("%1", 79, 40),
            ],
        };
        let indices = stamp_indices(&tree, &pane_order).unwrap();
        assert_eq!(indices["%0"], 0);
        assert_eq!(indices["%1"], 1);
        assert_eq!(indices["%2"], 2);

        let json = serialize_tree(&tree, &indices);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let left_col = value["L"]["c"][0]["c"].as_array().unwrap();
        assert_eq!(left_col[0]["i"], 0);
        assert_eq!(left_col[1]["i"], 2);
        assert_eq!(value["L"]["c"][1]["i"], 1);
    }

    #[test]
    fn stamp_indices_fails_on_a_pane_missing_from_the_listing() {
        // Any leaf whose pane is not in the listing order has no
        // position to carry: the stamp must fail rather than guess.
        let pane_order = vec!["%0".to_string()];
        let tree = Cell::leaf("%9", 10, 10);
        assert!(stamp_indices(&tree, &pane_order).is_none());
    }

    // ─── validation ─────────────────────────────────────────────────

    #[test]
    fn validate_accepts_a_tiled_tree() {
        let tree = even_tree(Dir::Row, &ids(3), (100, 30), &no_opts()).unwrap();
        assert!(validate_tree(&tree).is_ok());
    }

    #[test]
    fn validate_rejects_children_that_do_not_tile_the_parent() {
        let tree = Cell::Node {
            dir: Dir::Row,
            w: 100,
            h: 30,
            children: vec![Cell::leaf("%0", 40, 30), Cell::leaf("%1", 40, 30)],
        };
        assert!(validate_tree(&tree).is_err());
    }

    #[test]
    fn validate_rejects_single_child_nodes() {
        let tree = Cell::Node {
            dir: Dir::Row,
            w: 100,
            h: 30,
            children: vec![Cell::leaf("%0", 100, 30)],
        };
        assert!(validate_tree(&tree).is_err());
    }

    #[test]
    fn validate_rejects_below_minimum_cells() {
        assert!(validate_tree(&Cell::leaf("%0", 0, 30)).is_err());
        assert!(validate_tree(&Cell::leaf("%0", 10, 0)).is_err());
    }

    // ─── serialization ──────────────────────────────────────────────

    #[test]
    fn serialize_emits_valid_json_tmux_parses() {
        let tree = Cell::Node {
            dir: Dir::Row,
            w: 160,
            h: 40,
            children: vec![
                Cell::leaf("%1", 30, 40),
                Cell::Node {
                    dir: Dir::Col,
                    w: 129,
                    h: 40,
                    children: vec![Cell::leaf("%0", 129, 20), Cell::leaf("%2", 129, 19)],
                },
            ],
        };
        let pane_order = vec!["%0".to_string(), "%1".to_string(), "%2".to_string()];
        let indices = stamp_indices(&tree, &pane_order).unwrap();
        let json = serialize_tree(&tree, &indices);
        // Must be valid JSON with the expected shape.
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["V"], 2);
        assert_eq!(value["L"]["t"], "h");
        assert_eq!(value["L"]["w"], 160);
        let children = value["L"]["c"].as_array().unwrap();
        assert_eq!(children.len(), 2);
        // Sidebar leaf first (left edge), carrying %1's listing index.
        assert_eq!(children[0]["t"], "p");
        assert_eq!(children[0]["w"], 30);
        assert_eq!(children[0]["x"], 0);
        assert_eq!(children[0]["i"], 1);
        // Stacked node offset after the sidebar + border.
        assert_eq!(children[1]["x"], 31);
        assert_eq!(children[1]["t"], "v");
        let stacked = children[1]["c"].as_array().unwrap();
        assert_eq!(stacked[0]["y"], 0);
        // Second stacked leaf sits one border row below the first.
        assert_eq!(stacked[1]["y"], 21);
    }

    fn json_leaves(node: &serde_json::Value, out: &mut Vec<(u64, u64, u64, u64, u64)>) {
        if node["t"] == "p" {
            out.push((
                node["x"].as_u64().unwrap(),
                node["y"].as_u64().unwrap(),
                node["w"].as_u64().unwrap(),
                node["h"].as_u64().unwrap(),
                node["i"].as_u64().unwrap(),
            ));
        } else if let Some(children) = node["c"].as_array() {
            for child in children {
                json_leaves(child, out);
            }
        }
    }

    #[test]
    fn serialize_depth_three_main_horizontal_with_left_sidebar_has_non_overlapping_coords() {
        // Depth-3 tree: Row [sidebar(30), Col [main(129x24), Row [other1(64x15), other2(64x15)]]].
        // The nested Row sits at x=31, y=25; its children must start at x=31 and x=96.
        let base_ids = vec!["%0".to_string(), "%2".to_string(), "%3".to_string()];
        let pane_order = vec![
            "%0".to_string(),
            "%1".to_string(),
            "%2".to_string(),
            "%3".to_string(),
        ];
        let base = builtin_tree("main-horizontal", &base_ids, (129, 40), &no_opts()).unwrap();
        let tree = with_sidebar(
            base,
            "%1",
            30,
            (160, 40),
            crate::cli::toggle::SidebarPosition::Left,
        );
        assert!(validate_tree(&tree).is_ok());
        let indices = stamp_indices(&tree, &pane_order).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&serialize_tree(&tree, &indices)).unwrap();
        let mut leaves = Vec::new();
        json_leaves(&value["L"], &mut leaves);
        assert_eq!(
            leaves,
            vec![
                (0, 0, 30, 40, 1),
                (31, 0, 129, 24, 0),
                (31, 25, 64, 15, 2),
                (96, 25, 64, 15, 3),
            ]
        );
    }

    #[test]
    fn serialize_depth_three_tiled_with_left_sidebar_has_non_overlapping_coords() {
        // Depth-3 tiled grid (4 base panes -> 2x2) to the right of a 30-col left sidebar.
        let base_ids = vec![
            "%0".to_string(),
            "%1".to_string(),
            "%2".to_string(),
            "%3".to_string(),
        ];
        let pane_order = vec![
            "%0".to_string(),
            "%1".to_string(),
            "%2".to_string(),
            "%3".to_string(),
            "%4".to_string(),
        ];
        let base = builtin_tree("tiled", &base_ids, (129, 40), &no_opts()).unwrap();
        let tree = with_sidebar(
            base,
            "%4",
            30,
            (160, 40),
            crate::cli::toggle::SidebarPosition::Left,
        );
        assert!(validate_tree(&tree).is_ok());
        let indices = stamp_indices(&tree, &pane_order).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&serialize_tree(&tree, &indices)).unwrap();
        let mut leaves = Vec::new();
        json_leaves(&value["L"], &mut leaves);
        assert_eq!(
            leaves,
            vec![
                (0, 0, 30, 40, 4),
                (31, 0, 64, 19, 0),
                (96, 0, 64, 19, 1),
                (31, 20, 64, 20, 2),
                (96, 20, 64, 20, 3),
            ]
        );
    }

    #[test]
    fn serialize_nested_column_at_nonzero_y_preserves_y_offset() {
        // Depth-3 tree with a nested Col starting at y=20 (inside a Row inside a Col).
        let tree = Cell::Node {
            dir: Dir::Col,
            w: 160,
            h: 40,
            children: vec![
                Cell::leaf("%0", 160, 19),
                Cell::Node {
                    dir: Dir::Row,
                    w: 160,
                    h: 20,
                    children: vec![
                        Cell::leaf("%1", 80, 20),
                        Cell::Node {
                            dir: Dir::Col,
                            w: 79,
                            h: 20,
                            children: vec![Cell::leaf("%2", 79, 10), Cell::leaf("%3", 79, 9)],
                        },
                    ],
                },
            ],
        };
        assert!(validate_tree(&tree).is_ok());
        let indices = stamp_indices(&tree, &ids(4)).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&serialize_tree(&tree, &indices)).unwrap();
        let mut leaves = Vec::new();
        json_leaves(&value["L"], &mut leaves);
        assert_eq!(
            leaves,
            vec![
                (0, 0, 160, 19, 0),
                (0, 20, 80, 20, 1),
                (81, 20, 79, 10, 2),
                (81, 31, 79, 9, 3),
            ]
        );
    }

    #[test]
    fn serialize_omits_active_and_last_fields() {
        let indices: HashMap<String, u32> = [("%0".to_string(), 0u32)].into_iter().collect();
        let json = serialize_tree(&Cell::leaf("%0", 80, 24), &indices);
        assert!(!json.contains("\"a\""));
        assert!(!json.contains("\"l\""));
    }

    // ─── size option parsing ────────────────────────────────────────

    #[test]
    fn parse_size_or_pct_handles_cells_percent_and_garbage() {
        assert_eq!(parse_size_or_pct("24", 100), Some(24));
        assert_eq!(parse_size_or_pct("50%", 200), Some(100));
        assert_eq!(parse_size_or_pct(" 50% ", 200), Some(100));
        assert_eq!(parse_size_or_pct("150%", 100), Some(100), "clamped to base");
        assert_eq!(parse_size_or_pct("abc", 100), None);
        assert_eq!(parse_size_or_pct("", 100), None);
    }

    #[test]
    fn resolve_main_defaults_match_tmux() {
        assert_eq!(resolve_main_height("garbage", 39), 24);
        assert_eq!(resolve_main_width("garbage", 159), 80);
        assert_eq!(resolve_main_height("50%", 40), 20);
    }

    #[test]
    fn clamp_main_pins_the_other_pane_at_the_minimum() {
        // main 39 in a 39-available window: main + 1 >= 39 → main 38,
        // other pinned at 1 by the caller via resolve_other.
        assert_eq!(clamp_main(38, 39), 38);
        assert_eq!(clamp_main(39, 39), 38);
        assert_eq!(clamp_main(24, 39), 24);
        // Tiny window: everything at the minimum.
        assert_eq!(clamp_main(1, 2), 1);
    }

    #[test]
    fn resolve_main_and_other_derives_or_clamps() {
        // Unset → derive.
        assert_eq!(resolve_main_and_other(24, 39, ""), (24, 15));
        // Explicit zero → derive.
        assert_eq!(resolve_main_and_other(24, 39, "0"), (24, 15));
        // Oversize other → clamped back to (main, base - main).
        assert_eq!(resolve_main_and_other(24, 39, "38"), (24, 15));
        // Other that would shrink main below its resolved size → derive.
        assert_eq!(resolve_main_and_other(24, 39, "30"), (24, 15));
        // Valid explicit other: other gets its requested size, main takes the rest.
        assert_eq!(resolve_main_and_other(24, 39, "10"), (29, 10));
    }

    #[test]
    fn main_horizontal_and_vertical_honor_explicit_other_pane_size() {
        // main-horizontal with explicit other-pane-height = 10 in 160x40:
        // sy = 39, main expands to 29, other gets 10 (29 + 10 + 1 = 40).
        let opts = LayoutOptions {
            other_pane_height: "10".into(),
            ..no_opts()
        };
        let tree = main_tree(false, &ids(3), (160, 40), &opts).unwrap();
        assert_eq!((tree.w(), tree.h()), (160, 40));
        assert!(validate_tree(&tree).is_ok());
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 160, 29),
                ("%1".into(), 80, 10),
                ("%2".into(), 79, 10),
            ]
        );

        // main-vertical with explicit other-pane-width = 40 in 160x40:
        // sx = 159, main expands to 119, other gets 40 (119 + 40 + 1 = 160).
        let opts = LayoutOptions {
            other_pane_width: "40".into(),
            ..no_opts()
        };
        let tree = main_tree(true, &ids(3), (160, 40), &opts).unwrap();
        assert_eq!((tree.w(), tree.h()), (160, 40));
        assert!(validate_tree(&tree).is_ok());
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%0".into(), 119, 40),
                ("%1".into(), 40, 20),
                ("%2".into(), 40, 19),
            ]
        );
    }

    // ─── version gate ───────────────────────────────────────────────

    #[test]
    fn version_gate_requires_json_layout_support() {
        assert!(version_supports_json_layouts("tmux 3.8"));
        assert!(version_supports_json_layouts("tmux 3.8.1"));
        assert!(version_supports_json_layouts("tmux 4.0"));
        assert!(version_supports_json_layouts("tmux next-3.8"));
        assert!(!version_supports_json_layouts("tmux 3.7"));
        assert!(!version_supports_json_layouts("tmux 3.2"));
        assert!(!version_supports_json_layouts("tmux"));
        assert!(!version_supports_json_layouts(""));
    }

    // ─── end-to-end tree checks ─────────────────────────────────────

    #[test]
    fn full_window_layout_places_the_sidebar_at_the_edge_with_base_panes_stacked() {
        // Window 160x40, sidebar 30 at left, two base panes even-vertical:
        // sidebar (0,0,30,40); base at 129 wide stacked 20/19.
        let probe_opts = no_opts();
        let base = builtin_tree(
            "even-vertical",
            &["%0".to_string(), "%2".to_string()],
            (129, 40),
            &probe_opts,
        )
        .unwrap();
        let tree = with_sidebar(
            base,
            "%1",
            30,
            (160, 40),
            crate::cli::toggle::SidebarPosition::Left,
        );
        assert!(validate_tree(&tree).is_ok());
        let leaves = leaves_of(&tree);
        assert_eq!(leaves[0], ("%1".into(), 30, 40));
        assert_eq!(leaves[1], ("%0".into(), 129, 20));
        assert_eq!(leaves[2], ("%2".into(), 129, 19));
    }

    #[test]
    fn main_vertical_base_reduces_main_width_for_the_sidebar_slice() {
        // Base width 129 (window 160, sidebar 30): sx = 128, main 80,
        // other 48 — the main pane loses columns to the sidebar. With a
        // single other pane the strip is one full-height leaf; the
        // stacked case is covered by main_vertical_gives_the_first_pane.
        let base = builtin_tree(
            "main-vertical",
            &["%0".to_string(), "%2".to_string()],
            (129, 40),
            &no_opts(),
        )
        .unwrap();
        assert_eq!(
            leaves_of(&base),
            vec![("%0".into(), 80, 40), ("%2".into(), 48, 40)]
        );
        // Three base panes: the two others stack inside the 48-wide
        // strip, spread(40, 2) = 20, 19.
        let base = builtin_tree(
            "main-vertical",
            &["%0".to_string(), "%2".to_string(), "%3".to_string()],
            (129, 40),
            &no_opts(),
        )
        .unwrap();
        assert_eq!(
            leaves_of(&base),
            vec![
                ("%0".into(), 80, 40),
                ("%2".into(), 48, 20),
                ("%3".into(), 48, 19),
            ]
        );
    }

    // ─── snapshot parsing ───────────────────────────────────────────

    #[test]
    fn parse_reads_tmux_json_with_pane_id_fields() {
        // The exact shape `#{window_layout}` emits on tmux 3.8 (live
        // capture): nodes as h/v, panes carrying i and I, plus the a
        // (active) flag tmux writes on the focused pane.
        let json = r#"{"V":2,"L":{"t":"h","w":253,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":40,"h":40,"x":0,"y":0,"i":1,"I":"%1"},
            {"t":"p","w":212,"h":40,"x":41,"y":0,"a":true,"i":0,"I":"%0"}]}}"#;
        let order = vec!["%0".to_string(), "%1".to_string()];
        let tree = parse_layout_json(json, &order).unwrap();
        assert_eq!(tree.w(), 253);
        assert_eq!(tree.h(), 40);
        assert_eq!(
            leaves_of(&tree),
            vec![("%1".into(), 40, 40), ("%0".into(), 212, 40)]
        );
    }

    #[test]
    fn parse_resolves_index_only_leaves_through_the_listing_order() {
        // A tree this binary serialized (serialize_tree omits I): the
        // leaf's i is its pane's listing position.
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":1},
            {"t":"p","w":129,"h":40,"x":31,"y":0,"i":0}]}}"#;
        let order = vec!["%0".to_string(), "%1".to_string(), "%2".to_string()];
        let tree = parse_layout_json(json, &order).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![("%1".into(), 30, 40), ("%0".into(), 129, 40)]
        );
        // An index without a pane in the listing: unusable.
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":7}]}}"#;
        assert!(parse_layout_json(json, &order).is_none());
        // The classic checksum grammar (tmux < 3.8) never parses.
        assert!(parse_layout_json("b3a4,160x40,0,0,80x40,80,0,79x40", &order).is_none());
    }

    // ─── proportional spread ────────────────────────────────────────

    #[test]
    fn spread_proportional_keeps_exact_proportions() {
        // 221 available over old shares 24:15 — 136/85 split exactly.
        assert_eq!(spread_proportional(&[24, 15], 222), Some(vec![136, 85]));
        // Old shares already summing to the target are preserved.
        assert_eq!(spread_proportional(&[40, 119], 160), Some(vec![40, 119]));
    }

    #[test]
    fn spread_proportional_gives_the_remainder_to_the_largest_share() {
        // 3 available over 1:1 — both fractions equal, tie goes to the
        // earlier child (tmux's spread does the same).
        assert_eq!(spread_proportional(&[1, 1], 4), Some(vec![2, 1]));
        // 99 over 1:1:1 — 33 each, exact.
        assert_eq!(spread_proportional(&[1, 1, 1], 101), Some(vec![33, 33, 33]));
    }

    #[test]
    fn spread_proportional_floors_at_one_cell_per_child() {
        // A heavy shrink: 3 available over 10:1 — the floors are 2 and
        // 0; the zero is clamped to the one-cell minimum before the
        // (already zero) remainder is handed out.
        assert_eq!(spread_proportional(&[10, 1], 4), Some(vec![2, 1]));
    }

    #[test]
    fn spread_proportional_handles_multiple_children_clamped_to_one() {
        // Multiple narrow siblings clamping from 0 to 1 must never
        // underflow `avail - assigned`: pinned children reserve 1 cell
        // each and the remaining budget re-spreads across unpinned siblings.
        assert_eq!(spread_proportional(&[100, 1, 1], 52), Some(vec![48, 1, 1]));
        assert_eq!(
            spread_proportional(&[100, 1, 1, 1], 53),
            Some(vec![47, 1, 1, 1])
        );
        // Multiple wide siblings alongside multiple clamped narrow ones.
        assert_eq!(
            spread_proportional(&[100, 50, 1, 1, 1], 14),
            Some(vec![5, 2, 1, 1, 1])
        );
        // Cascading clamp: a second sibling falls below 1 after the
        // first pass reserves cells for five tiny siblings.
        assert_eq!(
            spread_proportional(&[100, 12, 1, 1, 1, 1, 1], 17),
            Some(vec![5, 1, 1, 1, 1, 1, 1])
        );
    }

    #[test]
    fn spread_proportional_bails_when_children_cannot_fit() {
        // Fewer cells than children (plus separators): tmux's own spread
        // bails and the replay baselines the live layout instead.
        assert_eq!(spread_proportional(&[1, 1, 1], 2), None);
        assert_eq!(spread_proportional(&[0, 0], 10), None, "zero total");
        assert_eq!(spread_proportional(&[], 10), None, "no children");
    }

    // ─── rescale ────────────────────────────────────────────────────

    #[test]
    fn rescale_scales_every_level_proportionally() {
        // Sidebar tree at 160x40: [sidebar 40][base 119 stacked 20/19],
        // grown to 253x40. Root row splits 253 over old [40, 119]:
        // avail 252, 252*40/159 = 63.4 → 63, remainder 1 to the larger
        // fraction (0.4 vs 0.6 → base) → [63, 189]. Base column splits
        // 40 over old [20, 19]: avail 39, exact [20, 19]... wait — the
        // base node was rescaled to 189 wide, its heights spread over 40
        // rows: exact 20/19. Sidebar leaf takes the root's share.
        let mut tree = Cell::Node {
            dir: Dir::Row,
            w: 160,
            h: 40,
            children: vec![
                Cell::leaf("%1", 40, 40),
                Cell::Node {
                    dir: Dir::Col,
                    w: 119,
                    h: 40,
                    children: vec![Cell::leaf("%0", 119, 20), Cell::leaf("%2", 119, 19)],
                },
            ],
        };
        rescale_cell(&mut tree, 253, 40).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%1".into(), 63, 40),
                ("%0".into(), 189, 20),
                ("%2".into(), 189, 19),
            ]
        );
        assert!(validate_tree(&tree).is_ok());
    }

    #[test]
    fn rescale_handles_the_height_axis_too() {
        let mut tree = Cell::Node {
            dir: Dir::Col,
            w: 160,
            h: 40,
            children: vec![Cell::leaf("%0", 160, 24), Cell::leaf("%1", 160, 15)],
        };
        // Shrink to 40x25: avail 24 over old [24, 15] → 24*24/39 = 14.8
        // → 14, 24*15/39 = 9.2 → 9, remainder 1 to the larger fraction
        // (0.77 vs 0.23 → first) → [15, 9].
        rescale_cell(&mut tree, 160, 25).unwrap();
        assert_eq!(
            leaves_of(&tree),
            vec![("%0".into(), 160, 15), ("%1".into(), 160, 9)]
        );
        assert!(validate_tree(&tree).is_ok());
    }

    // ─── sidebar pinning ────────────────────────────────────────────

    #[test]
    fn pin_gives_the_freed_columns_to_the_base_subtree() {
        // After a proportional grow to 253 the sidebar sits at 63; pin
        // it back to 30 and the base subtree takes 222 (its stacked
        // children re-spread inside that width, heights untouched).
        let mut tree = Cell::Node {
            dir: Dir::Row,
            w: 253,
            h: 40,
            children: vec![
                Cell::leaf("%1", 63, 40),
                Cell::Node {
                    dir: Dir::Col,
                    w: 189,
                    h: 40,
                    children: vec![Cell::leaf("%0", 189, 20), Cell::leaf("%2", 189, 19)],
                },
            ],
        };
        assert!(pin_sidebar_leaf(&mut tree, "%1", 30, 253, 40));
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%1".into(), 30, 40),
                ("%0".into(), 222, 20),
                ("%2".into(), 222, 19),
            ]
        );
        assert!(validate_tree(&tree).is_ok());
    }

    #[test]
    fn pin_handles_a_flat_root_with_the_sidebar_among_siblings() {
        // The shape a plain `toggle` split produces: the sidebar is
        // inserted beside the split target, so the root row carries
        // [sidebar, base, base] flat. Pin at 240: the two base panes
        // re-spread proportionally over the freed 199.
        let mut tree = Cell::Node {
            dir: Dir::Row,
            w: 240,
            h: 40,
            children: vec![
                Cell::leaf("%2", 38, 40),
                Cell::leaf("%0", 96, 40),
                Cell::leaf("%1", 104, 40),
            ],
        };
        assert!(pin_sidebar_leaf(&mut tree, "%2", 40, 240, 40));
        assert_eq!(
            leaves_of(&tree),
            vec![
                ("%2".into(), 40, 40),
                ("%0".into(), 95, 40),
                ("%1".into(), 103, 40),
            ]
        );
        assert!(validate_tree(&tree).is_ok());
    }

    #[test]
    fn pin_skips_a_sidebar_nested_inside_a_stock_builtin() {
        // After a stock even-vertical every pane — sidebar included —
        // sits inside one column node; the pin has no root-level slice
        // to adjust and must leave the proportional result alone.
        let mut tree = Cell::Node {
            dir: Dir::Col,
            w: 253,
            h: 40,
            children: vec![
                Cell::Node {
                    dir: Dir::Row,
                    w: 253,
                    h: 20,
                    children: vec![Cell::leaf("%1", 127, 20), Cell::leaf("%0", 125, 20)],
                },
                Cell::leaf("%2", 253, 19),
            ],
        };
        assert!(!pin_sidebar_leaf(&mut tree, "%1", 30, 253, 40));
        // Root is a leaf (single-pane window): nothing to pin.
        let mut tree = Cell::leaf("%1", 253, 40);
        assert!(!pin_sidebar_leaf(&mut tree, "%1", 30, 253, 40));
    }

    #[test]
    fn pin_sidebar_leaf_leaves_tree_unmutated_when_nested_sibling_cannot_fit() {
        // Root row (w=40): sidebar(10), plain leaf(20), nested 3-pane row(8).
        // Pinning the sidebar to 30 leaves 9 cols for the two siblings
        // (6 and 2), so the nested 3-pane row cannot fit (needs >= 5).
        // The failed pin must leave the tree untouched and valid.
        let original = Cell::Node {
            dir: Dir::Row,
            w: 40,
            h: 40,
            children: vec![
                Cell::leaf("%1", 10, 40),
                Cell::leaf("%0", 20, 40),
                Cell::Node {
                    dir: Dir::Row,
                    w: 8,
                    h: 40,
                    children: vec![
                        Cell::leaf("%2", 2, 40),
                        Cell::leaf("%3", 2, 40),
                        Cell::leaf("%4", 2, 40),
                    ],
                },
            ],
        };
        assert!(validate_tree(&original).is_ok());
        let mut tree = original.clone();
        assert!(!pin_sidebar_leaf(&mut tree, "%1", 30, 40, 40));
        assert_eq!(tree, original);
        assert!(validate_tree(&tree).is_ok());
    }

    #[test]
    fn replay_enabled_defaults_on_and_rejects_non_on() {
        assert!(replay_enabled(""));
        assert!(replay_enabled("on"));
        assert!(replay_enabled(" ON "));
        assert!(!replay_enabled("off"));
        assert!(!replay_enabled("0"));
    }

    // ─── end-to-end replay round trip ───────────────────────────────

    #[test]
    fn parsed_snapshot_rescales_pins_and_revalidates() {
        // The full replay path on a real-shaped capture: tmux's JSON
        // (with I fields) for sidebar 40 + stacked 119/119-at-212-wide
        // base at 253x40, replayed at 149x40 with the sidebar pinned to
        // 29 (@sidebar_width 20% of 149 → 29 cells, under the 40 cap).
        let json = r#"{"V":2,"L":{"t":"h","w":253,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":40,"h":40,"x":0,"y":0,"i":1,"I":"%724"},
            {"t":"v","w":212,"h":40,"x":41,"y":0,"i":0,"c":[
                {"t":"p","w":212,"h":20,"x":41,"y":0,"i":0,"I":"%296"},
                {"t":"p","w":212,"h":19,"x":41,"y":21,"i":2,"I":"%297"}]}]}}"#;
        let order: Vec<String> = vec!["%296".into(), "%724".into(), "%297".into()];
        let mut tree = parse_layout_json(json, &order).unwrap();
        rescale_cell(&mut tree, 149, 40).unwrap();
        // Root row over old [40, 212]: avail 148, floors 23/124,
        // remainder 1 to the base (larger fraction) → [23, 125]. The
        // pin then re-splits: sidebar 29, base subtree 119 wide with
        // its stacked heights (exact 20/19) untouched.
        pin_sidebar_leaf(&mut tree, "%724", 29, 149, 40);
        let indices = stamp_indices(&tree, &order).unwrap();
        assert!(validate_tree(&tree).is_ok());
        let out = serialize_tree(&tree, &indices);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["L"]["w"], 149);
        let children = value["L"]["c"].as_array().unwrap();
        assert_eq!(children[0]["w"], 29, "sidebar pinned");
        assert_eq!(children[0]["i"], 1, "sidebar keeps its listing index");
        assert_eq!(children[1]["w"], 119, "base subtree takes the freed width");
        assert_eq!(children[1]["c"][0]["h"], 20, "base proportions survive");
        assert_eq!(children[1]["c"][1]["h"], 19);
    }

    // ─── close-path layout preservation ─────────────────────────────

    #[test]
    fn layout_without_pane_drops_the_sidebar_and_rescales_survivors() {
        // Live tree: sidebar 30 + two panes 80/48 (the user's current
        // arrangement). Removing the sidebar hands its columns back
        // proportionally: 80:48 over 159 available → 99/60, never the
        // equal 80/79 an M-1 replay would force.
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":2,"I":"%2"},
            {"t":"p","w":80,"h":40,"x":31,"y":0,"a":true,"i":0,"I":"%0"},
            {"t":"p","w":48,"h":40,"x":112,"y":0,"i":1,"I":"%1"}]}}"#;
        let order: Vec<String> = vec!["%0".into(), "%1".into(), "%2".into()];
        let out = layout_tree_without_pane(json, &order, "%2", (160, 40)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        let children = value["L"]["c"].as_array().unwrap();
        assert_eq!(children.len(), 2, "sidebar leaf removed");
        assert_eq!(children[0]["w"], 99);
        assert_eq!(children[1]["w"], 60);
        assert_eq!(children[0]["i"], 0);
        assert_eq!(children[1]["i"], 1);
    }

    #[test]
    fn layout_without_pane_collapses_a_node_left_with_one_child() {
        // Sidebar beside a stacked pair: dropping the sidebar collapses
        // the root row into the stacked node, rescaled to fill the window.
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":2,"I":"%2"},
            {"t":"v","w":129,"h":40,"x":31,"y":0,"i":0,"c":[
                {"t":"p","w":129,"h":20,"x":31,"y":0,"i":0,"I":"%0"},
                {"t":"p","w":129,"h":19,"x":31,"y":21,"i":1,"I":"%1"}]}]}}"#;
        let order: Vec<String> = vec!["%0".into(), "%1".into(), "%2".into()];
        let out = layout_tree_without_pane(json, &order, "%2", (160, 40)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["L"]["t"], "v");
        assert_eq!(value["L"]["w"], 160);
        assert_eq!(value["L"]["h"], 40);
        let children = value["L"]["c"].as_array().unwrap();
        assert_eq!(children[0]["w"], 160);
        assert_eq!(children[0]["h"], 20);
        assert_eq!(children[1]["h"], 19);
    }

    #[test]
    fn layout_without_pane_fills_the_window_with_a_lone_survivor() {
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":1,"I":"%1"},
            {"t":"p","w":129,"h":40,"x":31,"y":0,"a":true,"i":0,"I":"%0"}]}}"#;
        let order: Vec<String> = vec!["%0".into(), "%1".into()];
        let out = layout_tree_without_pane(json, &order, "%1", (160, 40)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["L"]["t"], "p");
        assert_eq!(value["L"]["w"], 160);
        assert_eq!(value["L"]["h"], 40);
        assert_eq!(value["L"]["i"], 0);
    }

    #[test]
    fn layout_without_pane_rejects_absent_or_drifted_trees() {
        let json = r#"{"V":2,"L":{"t":"h","w":160,"h":40,"x":0,"y":0,"c":[
            {"t":"p","w":30,"h":40,"x":0,"y":0,"i":1,"I":"%1"},
            {"t":"p","w":129,"h":40,"x":31,"y":0,"i":0,"I":"%0"}]}}"#;
        let order: Vec<String> = vec!["%0".into(), "%1".into()];
        // The pane to remove is not in the tree.
        assert!(layout_tree_without_pane(json, &order, "%9", (160, 40)).is_none());
        // The tree does not describe every surviving pane.
        let drifted: Vec<String> = vec!["%0".into(), "%1".into(), "%2".into()];
        assert!(layout_tree_without_pane(json, &drifted, "%1", (160, 40)).is_none());
        // A classic (pre-3.8) layout string never parses.
        assert!(
            layout_tree_without_pane("b3a4,160x40,0,0,80x40,80,0,79x40", &order, "%1", (160, 40))
                .is_none()
        );
    }
}
