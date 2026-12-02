//! The tiling tree of one workspace, i3 style: containers split their space
//! horizontally or vertically among their children by weight, and windows are
//! the leaves.
//!
//! After every change the tree is normalized, as AeroSpace does by default:
//! - a container with one child is replaced by that child;
//! - a container nested in a container of the same orientation and layout is
//!   merged into it, and one of the same orientation but another layout is
//!   turned the other way, so nested containers always alternate between
//!   horizontal and vertical;
//! - empty containers disappear.
//!
//! Everything here is plain data. Frames are computed from the tree and a
//! screen rectangle; nothing here talks to macOS.

use serde::{Deserialize, Serialize};

use crate::model::{Rect, WindowId};

/// Smallest width or height `resize` leaves a window, in points.
const MIN_SIZE: f64 = 50.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Orientation {
    Horizontal,
    Vertical,
}

impl Orientation {
    pub fn flip(self) -> Orientation {
        match self {
            Orientation::Horizontal => Orientation::Vertical,
            Orientation::Vertical => Orientation::Horizontal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Direction> {
        Some(match s {
            "left" => Direction::Left,
            "right" => Direction::Right,
            "up" => Direction::Up,
            "down" => Direction::Down,
            _ => return None,
        })
    }

    pub fn orientation(self) -> Orientation {
        match self {
            Direction::Left | Direction::Right => Orientation::Horizontal,
            Direction::Up | Direction::Down => Orientation::Vertical,
        }
    }

    /// Right and down go towards higher child indexes.
    fn forward(self) -> bool {
        matches!(self, Direction::Right | Direction::Down)
    }

    pub fn name(self) -> &'static str {
        match self {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Up => "up",
            Direction::Down => "down",
        }
    }
}

/// How a container shows its children.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainerLayout {
    /// Side by side, each with its share of the space.
    #[default]
    Tiles,
    /// On top of each other, each offset by the accordion padding so the
    /// edges of the others stay visible (AeroSpace's accordion).
    Accordion,
}

/// Space around and between windows, as AeroSpace names it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Gaps {
    /// Between windows side by side.
    pub inner_horizontal: f64,
    /// Between windows above each other.
    pub inner_vertical: f64,
    pub outer_left: f64,
    pub outer_right: f64,
    pub outer_top: f64,
    pub outer_bottom: f64,
    /// How far each window of an accordion is offset from the next.
    pub accordion_padding: f64,
}

impl Gaps {
    pub const fn uniform(inner: f64, outer: f64) -> Gaps {
        Gaps {
            inner_horizontal: inner,
            inner_vertical: inner,
            outer_left: outer,
            outer_right: outer,
            outer_top: outer,
            outer_bottom: outer,
            accordion_padding: 30.0,
        }
    }

    fn inner(&self, o: Orientation) -> f64 {
        match o {
            Orientation::Horizontal => self.inner_horizontal,
            Orientation::Vertical => self.inner_vertical,
        }
    }

    fn shrink(&self, r: Rect) -> Rect {
        Rect {
            x: r.x + self.outer_left,
            y: r.y + self.outer_top,
            width: (r.width - self.outer_left - self.outer_right).max(0.0),
            height: (r.height - self.outer_top - self.outer_bottom).max(0.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Window(WindowId),
    Container(Container),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Child {
    pub node: Node,
    /// Share of the parent's length, relative to the siblings' weights.
    pub weight: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    pub orientation: Orientation,
    pub layout: ContainerLayout,
    pub children: Vec<Child>,
}

impl Container {
    fn new(orientation: Orientation) -> Container {
        Container { orientation, layout: ContainerLayout::Tiles, children: Vec::new() }
    }

    fn mean_weight(&self) -> f64 {
        if self.children.is_empty() {
            1.0
        } else {
            self.children.iter().map(|c| c.weight).sum::<f64>() / self.children.len() as f64
        }
    }
}

/// The JSON shape of the tree, for `fract tree` and `subscribe`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum NodeView {
    Window { id: WindowId, weight: f64 },
    Container { orientation: Orientation, layout: ContainerLayout, weight: f64, children: Vec<NodeView> },
}

impl SavedNode {
    /// Every window in the saved tree, as (process id, window number).
    pub fn windows(&self) -> Vec<(i32, u32)> {
        match self {
            SavedNode::Window { pid, native_id, .. } => vec![(*pid, *native_id)],
            SavedNode::Container { children, .. } => children.iter().flat_map(SavedNode::windows).collect(),
        }
    }
}

/// The tree as saved in the state file: windows are named by process id and
/// macOS window number, which outlive a restart of Fract (its own ids do not).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SavedNode {
    Window {
        pid: i32,
        #[serde(rename = "native-id")]
        native_id: u32,
        weight: f64,
    },
    Container {
        orientation: Orientation,
        layout: ContainerLayout,
        weight: f64,
        children: Vec<SavedNode>,
    },
}

/// Which way `resize` measures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dimension {
    Width,
    Height,
    /// Along the orientation of the window's own container.
    Smart,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Amount {
    /// Grow (positive) or shrink (negative) by this many points.
    By(f64),
    /// Make it this many points.
    To(f64),
    /// Grow or shrink by this share of the container (10 for 10%).
    ByPercent(f64),
    /// Make it this share of the container (50 for half).
    ToPercent(f64),
}

/// A path from the root: child indexes, one per level.
type Path = Vec<usize>;

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub root: Container,
    /// Shown over the whole screen, on top of the other windows, without
    /// leaving the tree ("fullscreen in place", not macOS fullscreen).
    pub fullscreen: Option<WindowId>,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout { root: Container::new(Orientation::Horizontal), fullscreen: None }
    }
}

impl Layout {
    /// An empty tree whose root has this orientation and layout.
    pub fn new(orientation: Orientation, layout: ContainerLayout) -> Layout {
        Layout { root: Container { orientation, layout, children: Vec::new() }, fullscreen: None }
    }

    pub fn is_empty(&self) -> bool {
        self.root.children.is_empty()
    }

    /// Every window, in tree order (left to right, top to bottom).
    pub fn windows(&self) -> Vec<WindowId> {
        fn walk(c: &Container, out: &mut Vec<WindowId>) {
            for child in &c.children {
                match &child.node {
                    Node::Window(id) => out.push(*id),
                    Node::Container(inner) => walk(inner, out),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    pub fn contains(&self, id: WindowId) -> bool {
        self.find(id).is_some()
    }

    fn find(&self, id: WindowId) -> Option<Path> {
        fn walk(c: &Container, id: WindowId, path: &mut Path) -> bool {
            for (i, child) in c.children.iter().enumerate() {
                path.push(i);
                let found = match &child.node {
                    Node::Window(w) => *w == id,
                    Node::Container(inner) => walk(inner, id, path),
                };
                if found {
                    return true;
                }
                path.pop();
            }
            false
        }
        let mut path = Vec::new();
        walk(&self.root, id, &mut path).then_some(path)
    }

    fn container(&self, path: &[usize]) -> &Container {
        let mut c = &self.root;
        for &i in path {
            match &c.children[i].node {
                Node::Container(inner) => c = inner,
                Node::Window(_) => panic!("path {path:?} goes through a window"),
            }
        }
        c
    }

    fn container_mut(&mut self, path: &[usize]) -> &mut Container {
        let mut c = &mut self.root;
        for &i in path {
            match &mut c.children[i].node {
                Node::Container(inner) => c = inner,
                Node::Window(_) => panic!("path {path:?} goes through a window"),
            }
        }
        c
    }

    /// Takes the window out of the tree without normalizing.
    fn detach(&mut self, path: &[usize]) -> Child {
        let (parent, i) = path.split_at(path.len() - 1);
        self.container_mut(parent).children.remove(i[0])
    }

    /// Adds a window right after `near` in near's container, or at the end
    /// of the root when `near` is not in the tree. A window already in the
    /// tree is left where it is.
    pub fn insert(&mut self, id: WindowId, near: Option<WindowId>) {
        if self.contains(id) {
            return;
        }
        match near.and_then(|n| self.find(n)) {
            Some(path) => {
                let (parent, i) = path.split_at(path.len() - 1);
                let c = self.container_mut(parent);
                let weight = c.mean_weight();
                c.children.insert(i[0] + 1, Child { node: Node::Window(id), weight });
            }
            None => {
                let weight = self.root.mean_weight();
                self.root.children.push(Child { node: Node::Window(id), weight });
            }
        }
    }

    pub fn remove(&mut self, id: WindowId) -> bool {
        let Some(path) = self.find(id) else { return false };
        self.detach(&path);
        if self.fullscreen == Some(id) {
            self.fullscreen = None;
        }
        self.normalize();
        true
    }

    pub fn clear(&mut self) {
        *self = Layout::default();
    }

    /// Restores the rules in the module comment.
    pub fn normalize(&mut self) {
        fn fix(c: &mut Container) {
            let mut i = 0;
            while i < c.children.len() {
                if let Node::Container(inner) = &mut c.children[i].node {
                    fix(inner);
                    match inner.children.len() {
                        0 => {
                            c.children.remove(i);
                            continue;
                        }
                        1 => {
                            let only = inner.children.pop().expect("one child");
                            c.children[i].node = only.node;
                            continue; // look at the promoted node again
                        }
                        _ if inner.orientation == c.orientation && inner.layout != c.layout => {
                            // Same direction, another layout: turn it the
                            // other way, with its own children alternating.
                            inner.orientation = c.orientation.flip();
                            alternate(inner);
                        }
                        _ if inner.orientation == c.orientation => {
                            // Same direction and layout as the parent: splice
                            // the children in, sharing out the container's weight.
                            let Node::Container(inner) =
                                std::mem::replace(&mut c.children[i].node, Node::Window(WindowId(0)))
                            else {
                                unreachable!()
                            };
                            let share = c.children[i].weight;
                            let total: f64 = inner.children.iter().map(|ch| ch.weight).sum();
                            let spliced: Vec<Child> = inner
                                .children
                                .into_iter()
                                .map(|ch| Child { weight: share * ch.weight / total, node: ch.node })
                                .collect();
                            c.children.splice(i..=i, spliced);
                            continue;
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
        }
        fix(&mut self.root);
        if self.root.children.is_empty() {
            return; // an empty root keeps its configured orientation and layout
        }
        // A root holding only a container becomes that container.
        if self.root.children.len() == 1
            && let Node::Container(_) = &self.root.children[0].node
        {
            let Node::Container(inner) = self.root.children.pop().expect("one child").node else { unreachable!() };
            self.root = inner;
        }
    }

    /// Frames for every window. `area` is the usable screen (menu bar and
    /// Dock excluded); the outer gap is applied inside it.
    pub fn frames(&self, area: Rect, gaps: Gaps) -> Vec<(WindowId, Rect)> {
        let mut out = self.tiled_frames(area, gaps);
        if let Some(full) = self.fullscreen {
            for (id, rect) in &mut out {
                if *id == full {
                    *rect = area;
                }
            }
        }
        out
    }

    /// Frames as if no window were fullscreen: where each window sits in the
    /// layout, which is what "the window to the left" means.
    pub fn tiled_frames(&self, area: Rect, gaps: Gaps) -> Vec<(WindowId, Rect)> {
        fn walk(c: &Container, r: Rect, gaps: &Gaps, out: &mut Vec<(WindowId, Rect)>) {
            for (child, rect) in c.children.iter().zip(split(c, r, gaps)) {
                match &child.node {
                    Node::Window(id) => out.push((*id, rect)),
                    Node::Container(nested) => walk(nested, rect, gaps, out),
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, gaps.shrink(area), &gaps, &mut out);
        out
    }

    /// The rectangle a container gets, following `path` from the root.
    fn rect_of(&self, path: &[usize], area: Rect, gaps: Gaps) -> Rect {
        let mut r = gaps.shrink(area);
        let mut c = &self.root;
        for &i in path {
            r = split(c, r, &gaps)[i];
            match &c.children[i].node {
                Node::Container(inner) => c = inner,
                Node::Window(_) => break,
            }
        }
        r
    }

    /// Moves a window one step, AeroSpace style:
    /// 1. Inside its container, if the container runs in that direction: it
    ///    swaps with a neighbouring window, or enters a neighbouring container.
    /// 2. Otherwise it leaves for the nearest ancestor that runs in that
    ///    direction, landing next to the branch it came from.
    /// 3. Otherwise, if the root runs the other way, the root is wrapped in a
    ///    new container that runs in that direction.
    ///
    /// Returns false when there is nowhere to go.
    pub fn move_window(&mut self, id: WindowId, dir: Direction) -> bool {
        let Some(path) = self.find(id) else { return false };
        let (parent_path, i) = (&path[..path.len() - 1], path[path.len() - 1]);
        let parent = self.container(parent_path);
        if parent.orientation == dir.orientation() {
            let j = if dir.forward() { i + 1 } else { i.wrapping_sub(1) };
            if j < parent.children.len() {
                if matches!(parent.children[j].node, Node::Window(_)) {
                    self.container_mut(parent_path).children.swap(i, j);
                    return true;
                }
                // Enter the neighbouring container, on the side we come from.
                let child = self.detach(&path);
                let mut target = parent_path.to_vec();
                target.push(if j > i { j - 1 } else { j });
                let c = self.container_mut(&target);
                let weight = c.mean_weight();
                let at = if c.orientation == dir.orientation() && dir.forward() { 0 } else { c.children.len() };
                c.children.insert(at, Child { node: child.node, weight });
                self.normalize();
                return true;
            }
        }
        // Leave for an ancestor above the parent that runs this way.
        for depth in (0..path.len().saturating_sub(1)).rev() {
            let ancestor = &path[..depth];
            if self.container(ancestor).orientation == dir.orientation() {
                let branch = path[depth];
                let child = self.detach(&path);
                let c = self.container_mut(ancestor);
                let weight = c.mean_weight();
                c.children.insert(if dir.forward() { branch + 1 } else { branch }, Child { node: child.node, weight });
                self.normalize();
                return true;
            }
        }
        // Wrap the root.
        if self.root.orientation != dir.orientation() && self.root.children.len() > 1 {
            let child = self.detach(&path);
            let old = std::mem::replace(&mut self.root, Container::new(dir.orientation()));
            let rest = Child { node: Node::Container(old), weight: 1.0 };
            let moved = Child { node: child.node, weight: 1.0 };
            self.root.children = if dir.forward() { vec![rest, moved] } else { vec![moved, rest] };
            self.normalize();
            return true;
        }
        false
    }

    /// Exchanges two windows' places; each keeps the other's size.
    pub fn swap(&mut self, a: WindowId, b: WindowId) -> bool {
        let (Some(pa), Some(pb)) = (self.find(a), self.find(b)) else { return false };
        let set = |layout: &mut Layout, path: &[usize], id: WindowId| {
            let (parent, i) = path.split_at(path.len() - 1);
            layout.container_mut(parent).children[i[0]].node = Node::Window(id);
        };
        set(self, &pa, b);
        set(self, &pb, a);
        true
    }

    /// Puts the window and its neighbour in `dir` into a new container that
    /// runs the other way (AeroSpace's `join-with`). If the neighbour is
    /// already a container, the window joins it.
    pub fn join_with(&mut self, id: WindowId, dir: Direction) -> Result<(), String> {
        let path = self.find(id).ok_or("the window is not tiled")?;
        let (parent_path, i) = (&path[..path.len() - 1], path[path.len() - 1]);
        let parent = self.container(parent_path);
        let j = if dir.forward() { i + 1 } else { i.wrapping_sub(1) };
        if parent.orientation != dir.orientation() || j >= parent.children.len() {
            return Err(format!("nothing to join with to the {}", dir.name()));
        }
        if matches!(parent.children[j].node, Node::Container(_)) {
            let child = self.detach(&path);
            let mut target = parent_path.to_vec();
            target.push(if j > i { j - 1 } else { j });
            let c = self.container_mut(&target);
            let weight = c.mean_weight();
            c.children.push(Child { node: child.node, weight });
        } else {
            let orientation = parent.orientation.flip();
            let c = self.container_mut(parent_path);
            let (lo, hi) = (i.min(j), i.max(j));
            let second = c.children.remove(hi);
            let first = std::mem::replace(&mut c.children[lo].node, Node::Window(WindowId(0)));
            c.children[lo].weight += second.weight;
            c.children[lo].node = Node::Container(Container {
                orientation,
                layout: ContainerLayout::Tiles,
                children: vec![Child { node: first, weight: 1.0 }, Child { node: second.node, weight: 1.0 }],
            });
        }
        self.normalize();
        Ok(())
    }

    /// The orientation of the container the window sits in.
    pub fn parent_orientation(&self, id: WindowId) -> Option<Orientation> {
        let path = self.find(id)?;
        Some(self.container(&path[..path.len() - 1]).orientation)
    }

    /// Changes the orientation of the window's container. Normalizing can
    /// then merge it into its parent, which is the expected i3 behaviour.
    pub fn set_parent_orientation(&mut self, id: WindowId, orientation: Orientation) -> bool {
        let Some(path) = self.find(id) else { return false };
        let c = self.container_mut(&path[..path.len() - 1]);
        if c.orientation == orientation {
            return false;
        }
        c.orientation = orientation;
        alternate(c);
        self.normalize();
        true
    }

    /// The layout of the window's container.
    pub fn parent_layout(&self, id: WindowId) -> Option<ContainerLayout> {
        let path = self.find(id)?;
        Some(self.container(&path[..path.len() - 1]).layout)
    }

    pub fn set_parent_layout(&mut self, id: WindowId, layout: ContainerLayout) -> bool {
        let Some(path) = self.find(id) else { return false };
        let c = self.container_mut(&path[..path.len() - 1]);
        if c.layout == layout {
            return false;
        }
        c.layout = layout;
        self.normalize();
        true
    }

    /// The window in `dir` from `id` in the tree, AeroSpace style: go up to
    /// the nearest container that runs that way and has a neighbour on that
    /// side, then down into the neighbour, following the most recently used
    /// windows (`mru`, most recent first). Works for accordions, where the
    /// windows overlap on screen.
    pub fn neighbor(&self, id: WindowId, dir: Direction, mru: &[WindowId]) -> Option<WindowId> {
        let path = self.find(id)?;
        for depth in (0..path.len()).rev() {
            let c = self.container(&path[..depth]);
            if c.orientation != dir.orientation() {
                continue;
            }
            let i = path[depth];
            let j = if dir.forward() { i + 1 } else { i.wrapping_sub(1) };
            if let Some(child) = c.children.get(j) {
                return Some(descend(&child.node, dir, mru));
            }
        }
        None
    }

    /// The tree with windows named by `key` (windows without a key are left out).
    pub fn save(&self, key: impl Fn(WindowId) -> Option<(i32, u32)>) -> SavedNode {
        fn walk(c: &Container, weight: f64, key: &dyn Fn(WindowId) -> Option<(i32, u32)>) -> SavedNode {
            SavedNode::Container {
                orientation: c.orientation,
                layout: c.layout,
                weight,
                children: c
                    .children
                    .iter()
                    .filter_map(|ch| match &ch.node {
                        Node::Window(id) => {
                            key(*id).map(|(pid, native_id)| SavedNode::Window { pid, native_id, weight: ch.weight })
                        }
                        Node::Container(inner) => Some(walk(inner, ch.weight, key)),
                    })
                    .collect(),
            }
        }
        walk(&self.root, 1.0, &key)
    }

    /// Rebuilds a saved tree. Windows that `resolve` does not know any more
    /// are dropped; the result is normalized.
    pub fn restore(saved: &SavedNode, resolve: impl Fn(i32, u32) -> Option<WindowId>) -> Layout {
        fn walk(node: &SavedNode, resolve: &dyn Fn(i32, u32) -> Option<WindowId>) -> Option<Child> {
            match node {
                SavedNode::Window { pid, native_id, weight } => {
                    resolve(*pid, *native_id).map(|id| Child { node: Node::Window(id), weight: sane(*weight) })
                }
                SavedNode::Container { orientation, layout, weight, children } => Some(Child {
                    node: Node::Container(Container {
                        orientation: *orientation,
                        layout: *layout,
                        children: children.iter().filter_map(|c| walk(c, resolve)).collect(),
                    }),
                    weight: sane(*weight),
                }),
            }
        }
        let mut layout = Layout::default();
        if let Some(Child { node: Node::Container(root), .. }) = walk(saved, &resolve) {
            layout.root = root;
        }
        // The same window twice (a corrupt file) would break the tree.
        let mut seen = std::collections::HashSet::new();
        fn dedupe(c: &mut Container, seen: &mut std::collections::HashSet<WindowId>) {
            c.children.retain_mut(|ch| match &mut ch.node {
                Node::Window(id) => seen.insert(*id),
                Node::Container(inner) => {
                    dedupe(inner, seen);
                    true
                }
            });
        }
        dedupe(&mut layout.root, &mut seen);
        layout.normalize();
        layout
    }

    /// Grows or shrinks the window along `dimension`, taking the space from
    /// (or giving it to) its siblings in the nearest container that runs that
    /// way. Returns false when nothing could change.
    pub fn resize(&mut self, id: WindowId, dimension: Dimension, amount: Amount, area: Rect, gaps: Gaps) -> bool {
        let Some(path) = self.find(id) else { return false };
        let orientation = match dimension {
            Dimension::Width => Orientation::Horizontal,
            Dimension::Height => Orientation::Vertical,
            Dimension::Smart => self.container(&path[..path.len() - 1]).orientation,
        };
        let Some(depth) = (0..path.len()).rev().find(|&d| {
            let c = self.container(&path[..d]);
            c.orientation == orientation && c.layout == ContainerLayout::Tiles && c.children.len() > 1
        }) else {
            return false;
        };
        let (container_path, k) = (&path[..depth], path[depth]);
        let rect = self.rect_of(container_path, area, gaps);
        let c = self.container_mut(container_path);
        let n = c.children.len() as f64;
        let length = match orientation {
            Orientation::Horizontal => rect.width,
            Orientation::Vertical => rect.height,
        } - gaps.inner(orientation) * (n - 1.0);
        if length <= 0.0 {
            return false;
        }
        let total: f64 = c.children.iter().map(|ch| ch.weight).sum();
        let per_point = total / length;
        let current = c.children[k].weight / per_point;
        let wanted = match amount {
            Amount::By(d) => current + d,
            Amount::To(v) => v,
            Amount::ByPercent(p) => current + length * p / 100.0,
            Amount::ToPercent(p) => length * p / 100.0,
        };
        // Keep every window at least MIN_SIZE long.
        let others_min = MIN_SIZE * (n - 1.0);
        let wanted = wanted.clamp(MIN_SIZE.min(current), (length - others_min).max(current.min(length)));
        let delta = (wanted - current) * per_point;
        if delta.abs() < f64::EPSILON {
            return false;
        }
        let others_total = total - c.children[k].weight;
        for (i, ch) in c.children.iter_mut().enumerate() {
            if i == k {
                ch.weight += delta;
            } else {
                // Siblings give or take in proportion to their size.
                ch.weight -= delta * ch.weight / others_total;
            }
        }
        true
    }

    /// Every window gets the same share again.
    pub fn balance(&mut self) {
        fn walk(c: &mut Container) {
            for child in &mut c.children {
                child.weight = 1.0;
                if let Node::Container(inner) = &mut child.node {
                    walk(inner);
                }
            }
        }
        walk(&mut self.root);
    }

    /// All windows side by side in the root, in tree order.
    pub fn flatten(&mut self) {
        let windows = self.windows();
        self.root.children = windows.into_iter().map(|id| Child { node: Node::Window(id), weight: 1.0 }).collect();
    }

    pub fn view(&self) -> NodeView {
        fn walk(c: &Container, weight: f64) -> NodeView {
            NodeView::Container {
                orientation: c.orientation,
                layout: c.layout,
                weight,
                children: c
                    .children
                    .iter()
                    .map(|ch| match &ch.node {
                        Node::Window(id) => NodeView::Window { id: *id, weight: round(ch.weight) },
                        Node::Container(inner) => walk(inner, round(ch.weight)),
                    })
                    .collect(),
            }
        }
        walk(&self.root, 1.0)
    }
}

fn round(w: f64) -> f64 {
    (w * 1000.0).round() / 1000.0
}

/// Gives the children of a container nested in `c` the orientation opposite
/// to `c`'s, all the way down.
fn alternate(c: &mut Container) {
    for child in &mut c.children {
        if let Node::Container(inner) = &mut child.node {
            inner.orientation = c.orientation.flip();
            alternate(inner);
        }
    }
}

fn sane(weight: f64) -> f64 {
    if weight.is_finite() && weight > 0.0 { weight } else { 1.0 }
}

/// Picks the window inside `node` to land on when arriving from `dir`: the
/// most recently used one, or else the one on the near side.
fn descend(node: &Node, dir: Direction, mru: &[WindowId]) -> WindowId {
    fn rank(node: &Node, mru: &[WindowId]) -> Option<usize> {
        match node {
            Node::Window(id) => mru.iter().position(|m| m == id),
            Node::Container(c) => c.children.iter().filter_map(|ch| rank(&ch.node, mru)).min(),
        }
    }
    match node {
        Node::Window(id) => *id,
        Node::Container(c) => {
            let recent =
                c.children.iter().filter_map(|ch| rank(&ch.node, mru).map(|r| (r, ch))).min_by_key(|(r, _)| *r);
            let child = match recent {
                Some((_, ch)) => ch,
                None if c.orientation == dir.orientation() && !dir.forward() => c.children.last().expect("normalized"),
                None => c.children.first().expect("normalized"),
            };
            descend(&child.node, dir, mru)
        }
    }
}

/// Splits `r` among the container's children. Tiles share the length by
/// weight, with the inner gap between neighbours; lengths are whole points and
/// the last child takes the rounding remainder so the edges line up exactly.
/// An accordion gives every child the whole rectangle, less the padding on the
/// sides that have another child.
fn split(c: &Container, r: Rect, gaps: &Gaps) -> Vec<Rect> {
    let n = c.children.len();
    if n == 0 {
        return Vec::new();
    }
    let horizontal = c.orientation == Orientation::Horizontal;
    if c.layout == ContainerLayout::Accordion {
        let pad = gaps.accordion_padding.min(if horizontal { r.width } else { r.height } / 4.0).max(0.0);
        return (0..n)
            .map(|i| {
                let before = if i > 0 { pad } else { 0.0 };
                let after = if i + 1 < n { pad } else { 0.0 };
                if horizontal {
                    Rect::new(r.x + before, r.y, (r.width - before - after).max(0.0), r.height)
                } else {
                    Rect::new(r.x, r.y + before, r.width, (r.height - before - after).max(0.0))
                }
            })
            .collect();
    }
    let inner = gaps.inner(c.orientation);
    let length = if horizontal { r.width } else { r.height };
    let usable = (length - inner * (n as f64 - 1.0)).max(0.0);
    let total: f64 = c.children.iter().map(|ch| ch.weight.max(0.0)).sum();
    let mut out = Vec::with_capacity(n);
    let mut pos = if horizontal { r.x } else { r.y };
    let end = pos + length;
    for (i, ch) in c.children.iter().enumerate() {
        let len = if i + 1 == n {
            (end - pos).max(0.0)
        } else if total > 0.0 {
            (usable * ch.weight.max(0.0) / total).round()
        } else {
            (usable / n as f64).round()
        };
        out.push(if horizontal { Rect::new(pos, r.y, len, r.height) } else { Rect::new(r.x, pos, r.width, len) });
        pos += len + inner;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1200.0, 800.0);
    const NO_GAPS: Gaps = Gaps::uniform(0.0, 0.0);

    fn w(n: u64) -> WindowId {
        WindowId(n)
    }

    fn layout_of(ids: &[u64]) -> Layout {
        let mut l = Layout::default();
        for &id in ids {
            l.insert(w(id), None);
        }
        l
    }

    /// A compact picture of the tree: h[1 v[2 3]].
    fn shape(l: &Layout) -> String {
        fn walk(c: &Container) -> String {
            let tag = if c.orientation == Orientation::Horizontal { "h" } else { "v" };
            let inner: Vec<String> = c
                .children
                .iter()
                .map(|ch| match &ch.node {
                    Node::Window(id) => id.0.to_string(),
                    Node::Container(nested) => walk(nested),
                })
                .collect();
            format!("{tag}[{}]", inner.join(" "))
        }
        walk(&l.root)
    }

    fn frame(l: &Layout, id: u64) -> Rect {
        l.frames(SCREEN, NO_GAPS).into_iter().find(|(i, _)| *i == w(id)).unwrap().1
    }

    #[test]
    fn new_windows_go_after_the_focused_one() {
        let mut l = layout_of(&[1, 2, 3]);
        l.insert(w(4), Some(w(1)));
        assert_eq!(shape(&l), "h[1 4 2 3]");
        l.insert(w(4), Some(w(3)));
        assert_eq!(shape(&l), "h[1 4 2 3]", "inserting twice keeps the first place");
    }

    #[test]
    fn frames_split_the_screen_by_weight_with_gaps() {
        let l = layout_of(&[1, 2, 3]);
        let frames = l.frames(SCREEN, Gaps::uniform(10.0, 20.0));
        assert_eq!(frames[0].1, Rect::new(20.0, 20.0, 380.0, 760.0));
        assert_eq!(frames[1].1, Rect::new(410.0, 20.0, 380.0, 760.0));
        assert_eq!(frames[2].1, Rect::new(800.0, 20.0, 380.0, 760.0));
        // The last window ends exactly at the edge, whatever the rounding.
        let l = layout_of(&[1, 2, 3]);
        let last = l.frames(Rect::new(0.0, 0.0, 1001.0, 800.0), NO_GAPS)[2].1;
        assert_eq!(last.right(), 1001.0);
    }

    #[test]
    fn moving_within_a_row_swaps_neighbours() {
        let mut l = layout_of(&[1, 2, 3]);
        assert!(l.move_window(w(1), Direction::Right));
        assert_eq!(shape(&l), "h[2 1 3]");
        assert!(l.move_window(w(1), Direction::Right));
        assert!(!l.move_window(w(1), Direction::Right), "the root already runs this way: nowhere to go");
        assert_eq!(shape(&l), "h[2 3 1]");
    }

    #[test]
    fn moving_across_the_root_wraps_it() {
        let mut l = layout_of(&[1, 2, 3]);
        assert!(l.move_window(w(3), Direction::Down));
        assert_eq!(shape(&l), "v[h[1 2] 3]");
        assert_eq!(frame(&l, 3), Rect::new(0.0, 400.0, 1200.0, 400.0));
        // Moving up enters the row above, as in i3.
        assert!(l.move_window(w(3), Direction::Up));
        assert_eq!(shape(&l), "h[1 2 3]");
    }

    #[test]
    fn moving_into_and_out_of_nested_containers() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        assert_eq!(shape(&l), "h[1 v[2 3]]");
        // 1 moves right into the column of 2 and 3.
        assert!(l.move_window(w(1), Direction::Right));
        assert_eq!(shape(&l), "v[2 3 1]", "the root with one column collapses into the column");
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        // 3 leaves its column for the row, to the right of the column.
        assert!(l.move_window(w(3), Direction::Right));
        assert_eq!(shape(&l), "h[1 2 3]");
    }

    #[test]
    fn removing_windows_normalizes_the_tree() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        assert!(l.remove(w(3)));
        assert_eq!(shape(&l), "h[1 2]");
        assert!(l.remove(w(1)));
        assert!(l.remove(w(2)));
        assert!(l.is_empty());
        assert!(!l.remove(w(2)));
    }

    #[test]
    fn nested_containers_alternate_orientation() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        // Turning the column into a row merges it into the parent row.
        assert!(l.set_parent_orientation(w(2), Orientation::Horizontal));
        assert_eq!(shape(&l), "h[1 2 3]");
        // Turning the root vertical keeps nested containers opposite.
        l.join_with(w(2), Direction::Right).unwrap();
        assert!(l.set_parent_orientation(w(1), Orientation::Vertical));
        assert_eq!(shape(&l), "v[1 h[2 3]]");
    }

    #[test]
    fn merging_keeps_the_merged_container_share() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        // Joining keeps 1's width: the new column takes both windows' space.
        assert_eq!(frame(&l, 1).width, 400.0);
        l.resize(w(2), Dimension::Height, Amount::By(100.0), SCREEN, NO_GAPS);
        l.set_parent_orientation(w(2), Orientation::Horizontal);
        assert_eq!((frame(&l, 1).width, frame(&l, 2).width, frame(&l, 3).width), (400.0, 500.0, 300.0));
    }

    #[test]
    fn resize_takes_space_from_siblings_and_respects_the_minimum() {
        let mut l = layout_of(&[1, 2, 3]);
        assert!(l.resize(w(1), Dimension::Width, Amount::By(100.0), SCREEN, NO_GAPS));
        assert_eq!(frame(&l, 1).width, 500.0);
        assert_eq!(frame(&l, 2).width + frame(&l, 3).width, 700.0);
        assert!(l.resize(w(1), Dimension::Smart, Amount::To(2000.0), SCREEN, NO_GAPS));
        assert_eq!(frame(&l, 1).width, 1100.0, "the two others keep 50 points each");
        assert!(!l.resize(w(1), Dimension::Height, Amount::By(10.0), SCREEN, NO_GAPS), "no column to resize in");
        l.balance();
        assert_eq!(frame(&l, 1).width, 400.0);
        assert!(l.resize(w(1), Dimension::Width, Amount::ToPercent(50.0), SCREEN, NO_GAPS));
        assert_eq!(frame(&l, 1).width, 600.0);
        assert!(l.resize(w(1), Dimension::Width, Amount::ByPercent(-25.0), SCREEN, NO_GAPS));
        assert_eq!(frame(&l, 1).width, 300.0);
    }

    #[test]
    fn resize_height_uses_the_nearest_column() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap();
        assert!(l.resize(w(3), Dimension::Height, Amount::By(-100.0), SCREEN, NO_GAPS));
        assert_eq!(frame(&l, 3).height, 300.0);
        assert_eq!(frame(&l, 2).height, 500.0);
    }

    #[test]
    fn swap_and_fullscreen() {
        let mut l = layout_of(&[1, 2]);
        l.fullscreen = Some(w(1));
        assert_eq!(frame(&l, 1), SCREEN);
        assert!(l.swap(w(1), w(2)));
        assert_eq!(shape(&l), "h[2 1]");
        assert_eq!(l.fullscreen, Some(w(1)), "fullscreen belongs to the window, not the place");
        l.remove(w(1));
        assert_eq!(l.fullscreen, None);
    }

    #[test]
    fn flatten_puts_everything_back_in_one_row() {
        let mut l = layout_of(&[1, 2, 3, 4]);
        l.join_with(w(2), Direction::Right).unwrap();
        l.move_window(w(4), Direction::Down);
        l.flatten();
        assert_eq!(shape(&l), "v[1 2 3 4]");
    }

    #[test]
    fn neighbours_follow_the_tree_and_the_most_recent_window() {
        let mut l = layout_of(&[1, 2, 3]);
        l.join_with(w(2), Direction::Right).unwrap(); // 1 | 2 over 3
        assert_eq!(l.neighbor(w(1), Direction::Right, &[]), Some(w(2)), "no history: the top one");
        assert_eq!(l.neighbor(w(1), Direction::Right, &[w(3), w(2)]), Some(w(3)), "the most recent one");
        assert_eq!(l.neighbor(w(3), Direction::Left, &[]), Some(w(1)));
        assert_eq!(l.neighbor(w(3), Direction::Up, &[]), Some(w(2)));
        assert_eq!(l.neighbor(w(2), Direction::Right, &[]), None);
    }

    #[test]
    fn accordions_overlap_with_padding_and_keep_their_place() {
        let mut l = layout_of(&[1, 2, 3]);
        l.set_parent_layout(w(1), ContainerLayout::Accordion);
        let gaps = Gaps { accordion_padding: 30.0, ..NO_GAPS };
        let f = l.frames(SCREEN, gaps);
        assert_eq!(f[0].1, Rect::new(0.0, 0.0, 1170.0, 800.0));
        assert_eq!(f[1].1, Rect::new(30.0, 0.0, 1140.0, 800.0));
        assert_eq!(f[2].1, Rect::new(30.0, 0.0, 1170.0, 800.0));
        // A row of tiles joined into the accordion is turned, not merged.
        l.join_with(w(2), Direction::Right).unwrap();
        assert_eq!(shape(&l), "h[1 v[2 3]]");
        assert_eq!(l.parent_layout(w(1)), Some(ContainerLayout::Accordion));
        assert_eq!(l.parent_layout(w(2)), Some(ContainerLayout::Tiles));
        assert_eq!(l.neighbor(w(1), Direction::Right, &[w(3)]), Some(w(3)));
    }

    #[test]
    fn saving_and_restoring_keeps_structure_and_drops_missing_windows() {
        let mut l = layout_of(&[1, 2, 3, 4]);
        l.join_with(w(2), Direction::Right).unwrap();
        l.resize(w(1), Dimension::Width, Amount::By(100.0), SCREEN, NO_GAPS);
        let saved = l.save(|id| Some((7, id.0 as u32 * 10)));
        let json = serde_json::to_string(&saved).unwrap();
        let back: SavedNode = serde_json::from_str(&json).unwrap();
        // Window 4 (native 40) is gone; the others come back with new ids.
        let restored = Layout::restore(&back, |pid, native| (pid == 7 && native != 40).then(|| w(native as u64 + 100)));
        assert_eq!(shape(&restored), "h[110 v[120 130]]");
        assert!(restored.frames(SCREEN, NO_GAPS)[0].1.width > 400.0, "weights survive");
        // A corrupt file naming one window twice still gives a valid tree.
        let twice = SavedNode::Container {
            orientation: Orientation::Horizontal,
            layout: ContainerLayout::Tiles,
            weight: 1.0,
            children: vec![
                SavedNode::Window { pid: 1, native_id: 5, weight: 1.0 },
                SavedNode::Window { pid: 1, native_id: 5, weight: f64::NAN },
            ],
        };
        assert_eq!(Layout::restore(&twice, |_, n| Some(w(n as u64))).windows(), vec![w(5)]);
    }

    #[test]
    fn the_view_is_plain_json() {
        let l = layout_of(&[1, 2]);
        let v = serde_json::to_value(l.view()).unwrap();
        assert_eq!(v["type"], "container");
        assert_eq!(v["orientation"], "horizontal");
        assert_eq!(v["children"][1]["id"], 2);
    }
}
