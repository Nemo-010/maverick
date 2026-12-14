//! An i3-style tiling tree.
//!
//! A workspace's tiling layout is a tree, not a list. Every leaf is a window and
//! every internal node is a container that either lays its children out along an
//! axis (`splith`, `splitv`) or shows one child at a time behind a title strip
//! (`tabbed`, `stacked`). This is i3's model: a new window opens next to the
//! focused one, any window can be split in either direction at any depth, and a
//! split container can be turned into tabs and back.
//!
//! Nothing here touches X11. The tree is pure data with pure operations, so the
//! behaviour i3 users expect - where a new window lands, where focus moves, what
//! `move left` does on the edge of a container - is tested without a display.

use x11rb::protocol::xproto::Window;

use crate::layout::{Placement, Rect};

/// The axis a container lays its children out along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

impl Axis {
    pub fn split_kind(self) -> LayoutKind {
        match self {
            Axis::Horizontal => LayoutKind::SplitH,
            Axis::Vertical => LayoutKind::SplitV,
        }
    }
}

/// A direction a key or a drag asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    /// Left/right move along the horizontal axis; up/down along the vertical.
    pub fn axis(self) -> Axis {
        match self {
            Direction::Left | Direction::Right => Axis::Horizontal,
            Direction::Up | Direction::Down => Axis::Vertical,
        }
    }

    /// Right and down move towards the next sibling; left and up towards the
    /// previous one.
    pub fn is_forward(self) -> bool {
        matches!(self, Direction::Right | Direction::Down)
    }
}

/// How a container arranges its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    /// Children side by side, left to right.
    SplitH,
    /// Children stacked, top to bottom.
    SplitV,
    /// One child visible at a time, with a horizontal tab strip above it.
    Tabbed,
    /// One child visible at a time, with a vertical list of titles above it.
    Stacked,
}

impl LayoutKind {
    #[allow(dead_code)]
    pub fn name(self) -> &'static str {
        match self {
            LayoutKind::SplitH => "splith",
            LayoutKind::SplitV => "splitv",
            LayoutKind::Tabbed => "tabbed",
            LayoutKind::Stacked => "stacked",
        }
    }

    /// Parse a layout name as i3 spells it. "horizontal" and "vertical" are
    /// accepted as the long names of the two splits.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "splith" | "horizontal" | "h" => Some(LayoutKind::SplitH),
            "splitv" | "vertical" | "v" => Some(LayoutKind::SplitV),
            "tabbed" | "tab" => Some(LayoutKind::Tabbed),
            "stacked" | "stacking" => Some(LayoutKind::Stacked),
            _ => None,
        }
    }

    /// The axis this layout runs along. Tabbed is horizontal and stacked is
    /// vertical, which is what i3's `con_orientation` reports and what makes
    /// `focus left/right` cycle tabs and `focus up/down` cycle stacked titles.
    pub fn axis(self) -> Axis {
        match self {
            LayoutKind::SplitH | LayoutKind::Tabbed => Axis::Horizontal,
            LayoutKind::SplitV | LayoutKind::Stacked => Axis::Vertical,
        }
    }

    pub fn is_split(self) -> bool {
        matches!(self, LayoutKind::SplitH | LayoutKind::SplitV)
    }

    /// The next layout in a cycle, falling back to the first when the current
    /// layout is not in the list. This is i3's `layout toggle a b c`.
    pub fn next_in_sequence(self, sequence: &[LayoutKind]) -> LayoutKind {
        match sequence.iter().position(|kind| *kind == self) {
            Some(index) => sequence[(index + 1) % sequence.len()],
            None => sequence[0],
        }
    }
}

#[derive(Debug, Clone)]
pub enum Node {
    Leaf(Window),
    Container(Container),
}

#[derive(Debug, Clone)]
pub struct Child {
    pub node: Node,
    /// Share of the parent's axis, relative to its siblings. Every child is
    /// normalised to sum to 1 across the container whenever the tree changes.
    pub weight: f32,
}

impl Child {
    fn leaf(window: Window, weight: f32) -> Self {
        Self {
            node: Node::Leaf(window),
            weight,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Container {
    /// Stable identity, so a tab bar can follow its container across moves.
    pub id: u64,
    pub layout: LayoutKind,
    pub children: Vec<Child>,
    /// The last focused child. This is the child a tabbed or stacked container
    /// shows, and the one descending into a split picks.
    pub active: usize,
}

#[derive(Debug, Clone)]
pub struct Tiling {
    pub root: Container,
    next_id: u64,
}

/// The title strip a tabbed or stacked container draws above its visible child.
///
/// The bar is drawn in its own window; `rect` is where it goes and `targets`
/// says which window each tab focuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabStrip {
    pub container: u64,
    pub layout: LayoutKind,
    pub rect: Rect,
    pub active: usize,
    /// One focus target per child, in child order.
    pub targets: Vec<Window>,
    /// Every window under each child, so a tab over a nested container can name
    /// what it holds.
    pub members: Vec<Vec<Window>>,
    /// The layout of a child when it is a container, for the same label.
    pub child_layouts: Vec<Option<LayoutKind>>,
}

/// What one arrangement produces: where every visible leaf goes and which
/// leaves are actually on screen.
#[derive(Debug, Clone, Default)]
pub struct Arrangement {
    /// Frame rectangles for every visible leaf.
    pub placements: Vec<Placement>,
    /// Every leaf that is shown in the layout (a tabbed container's inactive
    /// children are not).
    pub visible: Vec<Window>,
    /// One strip per visible tabbed or stacked container.
    pub strips: Vec<TabStrip>,
}

impl Default for Tiling {
    fn default() -> Self {
        Self::new()
    }
}

impl Tiling {
    pub fn new() -> Self {
        Self::with_layout(LayoutKind::SplitH)
    }

    pub fn with_layout(layout: LayoutKind) -> Self {
        Self {
            root: Container {
                id: 0,
                layout,
                children: Vec::new(),
                active: 0,
            },
            next_id: 1,
        }
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.root.children.is_empty()
    }

    /// Every window in the tree, in layout order.
    #[allow(dead_code)]
    pub fn leaves(&self) -> Vec<Window> {
        let mut out = Vec::new();
        collect_leaves(&self.root, &mut out);
        out
    }

    pub fn contains(&self, window: Window) -> bool {
        self.path_to(window).is_some()
    }

    /// The path from the root to a window: one child index per level, ending
    /// with the leaf itself.
    pub fn path_to(&self, window: Window) -> Option<Vec<usize>> {
        let mut path = Vec::new();
        if self.root.find_path(window, &mut path) {
            Some(path)
        } else {
            None
        }
    }

    /// The leaf the tree currently shows: the active child all the way down
    /// from the root. This is the window a new or moved-in container is placed
    /// beside when the caller has no focused window to name, and it is what
    /// i3's `con_descend_focused(workspace)` returns.
    pub fn active_leaf(&self) -> Option<Window> {
        let index = self
            .root
            .active
            .min(self.root.children.len().checked_sub(1)?);
        descend_active(&self.root.children[index].node)
    }

    /// Put a window into the tree.
    ///
    /// `next_to` is the focused window: the new one becomes its sibling,
    /// directly after it, in whatever container holds it. That is why a second
    /// window opens beside the first and a third opens beside whichever one has
    /// focus.
    ///
    /// With no usable anchor (a window moved in from another workspace, or a
    /// window opening while nothing in the tree is focused) the anchor is the
    /// tree's [active leaf](Self::active_leaf), so the window lands in the
    /// container that is actually showing - inside a tabbed or stacked wrapper
    /// as another tab, rather than beside the wrapper at the workspace root.
    /// Only a tree with no windows at all appends to the root.
    pub fn insert(&mut self, window: Window, next_to: Option<Window>) {
        if self.contains(window) {
            return;
        }
        let anchor = next_to
            .filter(|anchor| self.contains(*anchor))
            .or_else(|| self.active_leaf())
            .filter(|anchor| *anchor != window);
        if let Some(anchor) = anchor
            && let Some(path) = self.path_to(anchor)
        {
            let parent_path = &path[..path.len() - 1];
            let anchor_index = path[path.len() - 1];
            let parent = container_at_mut(&mut self.root, parent_path);
            let at = anchor_index + 1;
            parent.children.insert(at, Child::leaf(window, 0.0));
            parent.active = at;
            fix_weights(parent);
            return;
        }
        self.root.children.push(Child::leaf(window, 0.0));
        self.root.active = self.root.children.len() - 1;
        fix_weights(&mut self.root);
    }

    /// Forget a window. Containers left empty are removed, and a redundant pair
    /// of single-child splits with opposite axes is flattened the way i3's
    /// `tree_flatten` does; a single-child container that is not redundant
    /// stays, because that is what makes a split persist after one of its two
    /// windows closes.
    pub fn remove(&mut self, window: Window) -> bool {
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let removed = detach_leaf_in(&mut self.root, &path).is_some();
        self.prune();
        removed
    }

    /// Record the focused window and return whether a tabbed or stacked
    /// container changed which child is shown.
    pub fn focus(&mut self, window: Window) -> bool {
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let mut changed = false;
        let mut container = &mut self.root;
        for &index in &path {
            if index >= container.children.len() {
                break;
            }
            if matches!(container.layout, LayoutKind::Tabbed | LayoutKind::Stacked)
                && container.active != index
            {
                changed = true;
            }
            container.active = index;
            container = match &mut container.children[index].node {
                Node::Container(inner) => inner,
                Node::Leaf(_) => break,
            };
        }
        changed
    }

    /// The layout of the container that holds a window.
    #[allow(dead_code)]
    pub fn parent_layout(&self, window: Window) -> Option<LayoutKind> {
        let path = self.path_to(window)?;
        Some(container_at(&self.root, &path[..path.len() - 1]).layout)
    }

    /// The next window to focus in a direction, walking the tree the way i3
    /// does: find the nearest ancestor whose layout runs along that axis, take
    /// the neighbouring sibling, and descend to the leaf that sibling shows.
    pub fn focus_dir(&self, from: Option<Window>, direction: Direction) -> Option<Window> {
        let from = from?;
        let path = self.path_to(from)?;
        let axis = direction.axis();
        let forward = direction.is_forward();

        for depth in (0..path.len()).rev() {
            let container = container_at(&self.root, &path[..depth]);
            if container.children.len() > 1 && container.layout.axis() == axis {
                let index = path[depth];
                if forward && index + 1 < container.children.len() {
                    return descend_active(&container.children[index + 1].node);
                }
                if !forward && index > 0 {
                    return descend_active(&container.children[index - 1].node);
                }
            }
        }
        None
    }

    /// Move a window one step in a direction.
    ///
    /// This is i3's `move <direction>` for tiled windows: siblings in the same
    /// container swap, a window at the edge of its container leaves the
    /// container and joins the next one along, and a workspace whose layout has
    /// no container running that way gets a new outer split (the implicit
    /// container).
    pub fn move_dir(&mut self, window: Window, direction: Direction) -> bool {
        let Some(mut path) = self.path_to(window) else {
            return false;
        };
        if path.len() == 1 && self.root.children.len() <= 1 {
            return false;
        }
        let axis = direction.axis();
        let forward = direction.is_forward();

        for _ in 0..64 {
            let Some(same) = self.nearest_axis_container(&path, path.len() - 1, axis) else {
                if !self.force_root_orientation(axis) {
                    return false;
                }
                path = match self.path_to(window) {
                    Some(path) => path,
                    None => return false,
                };
                continue;
            };

            let parent_len = path.len() - 1;
            if same.len() == parent_len {
                let index = path[path.len() - 1];
                let container = container_at(&self.root, &same);
                let swap = if forward {
                    (index + 1 < container.children.len()).then_some(index + 1)
                } else {
                    index.checked_sub(1)
                };
                if let Some(swap_index) = swap {
                    if matches!(container.children[swap_index].node, Node::Container(_)) {
                        // Moving into the bordering branch: insert next to the
                        // leaf it shows on the side we are heading towards.
                        let Some(target) =
                            descend_direction(&container.children[swap_index].node, direction)
                        else {
                            return false;
                        };
                        let Some(target_path) = self.path_to(target) else {
                            return false;
                        };
                        let target_parent =
                            container_at(&self.root, &target_path[..target_path.len() - 1]);
                        let after = target_parent.layout.axis() != axis || !forward;
                        return self.insert_window_relative(window, Target::Window(target), !after);
                    }
                    let container = container_at_mut(&mut self.root, &same);
                    container.children.swap(index, swap_index);
                    container.active = swap_index;
                    return true;
                }
                if same.is_empty() {
                    // At the edge of the workspace. There is nowhere else on
                    // this output to move it to.
                    return false;
                }
                // Climb: look for an axis container above the parent, starting
                // one level up (i3's con_parent_with_orientation(con->parent)).
                match self.nearest_axis_container(&path, same.len() - 1, axis) {
                    Some(above_same) => return self.move_across(window, &above_same, direction),
                    None => {
                        // Nothing above runs this way either: force the workspace
                        // into this orientation and try again, as i3 does.
                        if !self.force_root_orientation(axis) {
                            return false;
                        }
                        path = match self.path_to(window) {
                            Some(path) => path,
                            None => return false,
                        };
                        continue;
                    }
                }
            }
            return self.move_across(window, &same, direction);
        }
        false
    }

    /// Move a window out of the branch it sits in and across the siblings of
    /// `same`, the container that runs along the direction's axis.
    fn move_across(&mut self, window: Window, same: &[usize], direction: Direction) -> bool {
        let Some(path) = self.path_to(window) else {
            return false;
        };
        if path.len() <= same.len() {
            return false;
        }
        let axis = direction.axis();
        let forward = direction.is_forward();
        let branch = path[same.len()];
        let container = container_at(&self.root, same);
        let next_index = if forward {
            (branch + 1 < container.children.len()).then_some(branch + 1)
        } else {
            branch.checked_sub(1)
        };

        if let Some(next) = next_index
            && matches!(container.children[next].node, Node::Container(_))
        {
            let Some(target) = descend_direction(&container.children[next].node, direction) else {
                return false;
            };
            let Some(target_path) = self.path_to(target) else {
                return false;
            };
            let target_parent = container_at(&self.root, &target_path[..target_path.len() - 1]);
            let after = target_parent.layout.axis() != axis || !forward;
            return self.insert_window_relative(window, Target::Window(target), !after);
        }

        // Insert on the near side of the branch that contains the window.
        let above = target_of(&container.children[branch].node);
        self.insert_window_relative(window, above, !forward)
    }

    /// Rewrite the workspace root to run along `axis`, wrapping its existing
    /// children in a container that keeps their old layout. i3 does this when
    /// a window is moved in a direction no container runs in yet.
    fn force_root_orientation(&mut self, axis: Axis) -> bool {
        if self.root.children.is_empty() {
            return false;
        }
        let children = std::mem::take(&mut self.root.children);
        let old_layout = self.root.layout;
        let old_active = self.root.active;
        let id = self.next_id;
        self.next_id += 1;
        let mut wrapper = Container {
            id,
            layout: old_layout,
            children,
            active: old_active,
        };
        fix_weights(&mut wrapper);
        self.root.layout = axis.split_kind();
        self.root.children.push(Child {
            node: Node::Container(wrapper),
            weight: 1.0,
        });
        self.root.active = 0;
        fix_weights(&mut self.root);
        true
    }

    /// The nearest container on the way up from a window that runs along
    /// `axis`. `start` is the deepest depth to try, where depth 0 is the
    /// workspace root and an index into `path` names the branch taken.
    fn nearest_axis_container(
        &self,
        path: &[usize],
        start: usize,
        axis: Axis,
    ) -> Option<Vec<usize>> {
        for depth in (0..=start.min(path.len().saturating_sub(1))).rev() {
            let container = container_at(&self.root, &path[..depth]);
            if container.layout.axis() == axis {
                return Some(path[..depth].to_vec());
            }
        }
        None
    }

    /// Detach `window` and insert it before or after `target` within the target's
    /// parent container.
    fn insert_window_relative(&mut self, window: Window, target: Target, before: bool) -> bool {
        if target == Target::Window(window) {
            return false;
        }
        let Some(path) = self.path_to(window) else {
            return false;
        };
        if detach_leaf_in(&mut self.root, &path).is_none() {
            return false;
        }
        // The target may be a container that is now empty; it still exists
        // until `prune` runs, which is the point of pruning afterwards.
        let Some(target_path) = self.target_path(target) else {
            return false;
        };
        let parent_path = target_path[..target_path.len() - 1].to_vec();
        let target_index = target_path[target_path.len() - 1];
        let target_parent = container_at(&self.root, &parent_path);
        let at = if before {
            target_index
        } else {
            target_index + 1
        };
        let index = at.min(target_parent.children.len());
        let parent = container_at_mut(&mut self.root, &parent_path);
        parent.children.insert(index, Child::leaf(window, 0.0));
        parent.active = index;
        fix_weights(parent);
        self.prune();
        true
    }

    fn target_path(&self, target: Target) -> Option<Vec<usize>> {
        match target {
            Target::Window(window) => self.path_to(window),
            Target::Container(id) => {
                let mut path = Vec::new();
                if self.root.find_container_path(id, &mut path) {
                    Some(path)
                } else {
                    None
                }
            }
        }
    }

    /// Remove every container that has no children, bottom up, and renormalise
    /// the weights of what is left.
    fn prune(&mut self) {
        prune_container(&mut self.root);
    }

    /// Resize the focused window's share of its split container by `delta`
    /// (in fractions of the container, e.g. 0.15 for 15 percentage points).
    /// Returns whether anything moved.
    pub fn resize(&mut self, window: Window, axis: Axis, grow: bool, delta: f32) -> bool {
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let kind = axis.split_kind();
        let mut depth = path.len() - 1;
        loop {
            let container = container_at(&self.root, &path[..depth]);
            if container.layout == kind && container.children.len() > 1 {
                break;
            }
            if depth == 0 {
                return false;
            }
            depth -= 1;
        }
        let branch = path[depth];
        let container = container_at_mut(&mut self.root, &path[..depth]);
        fix_weights(container);
        let count = container.children.len();
        let current = container.children[branch].weight;
        let signed = if grow { delta } else { -delta };
        let minimum = 0.02f32;
        let others = (count - 1) as f32;
        let new_current = (current + signed).clamp(minimum, (1.0 - minimum * others).max(minimum));
        let actual = new_current - current;
        if actual.abs() < 1e-6 {
            return false;
        }
        let each = actual / others;
        if actual > 0.0
            && container
                .children
                .iter()
                .enumerate()
                .any(|(index, child)| index != branch && child.weight - each < minimum - 1e-6)
        {
            return false;
        }
        container.children[branch].weight = new_current;
        for (index, child) in container.children.iter_mut().enumerate() {
            if index != branch {
                child.weight -= each;
            }
        }
        fix_weights(container);
        container.active = branch;
        true
    }

    /// Wrap the focused window in a split container of `kind`, or turn its
    /// single-child parent into one. This is i3's `split`.
    pub fn split(&mut self, window: Window, kind: LayoutKind) -> bool {
        if !kind.is_split() {
            return false;
        }
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let parent_path = path[..path.len() - 1].to_vec();
        let index = path[path.len() - 1];
        {
            let parent = container_at_mut(&mut self.root, &parent_path);
            if parent.children.len() == 1 && parent.layout.is_split() {
                parent.layout = kind;
                return true;
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut wrapper = Container {
            id,
            layout: kind,
            children: Vec::new(),
            active: 0,
        };
        let parent = container_at_mut(&mut self.root, &parent_path);
        let old = parent.children.remove(index);
        let weight = old.weight;
        wrapper.children.push(Child {
            node: old.node,
            weight: 1.0,
        });
        fix_weights(&mut wrapper);
        parent.children.insert(
            index.min(parent.children.len()),
            Child {
                node: Node::Container(wrapper),
                weight,
            },
        );
        parent.active = index.min(parent.children.len().saturating_sub(1));
        fix_weights(parent);
        true
    }

    /// Toggle the split direction: a single window flips its parent's axis, a
    /// window among siblings gets wrapped in a container of the opposite axis.
    pub fn split_toggle(&mut self, window: Window) -> bool {
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let current = container_at(&self.root, &path[..path.len() - 1]).layout;
        let kind = if current == LayoutKind::SplitH {
            LayoutKind::SplitV
        } else {
            LayoutKind::SplitH
        };
        self.split(window, kind)
    }

    /// Change the layout of the container holding a window.
    ///
    /// When that container is the workspace root, i3 wraps all of the
    /// workspace's children in a new container of the requested layout, so a
    /// workspace cannot itself become tabbed while still having several direct
    /// children.
    pub fn set_layout(&mut self, window: Window, kind: LayoutKind) -> bool {
        let Some(mut path) = self.path_to(window) else {
            return false;
        };
        if path.len() == 1 {
            let children = std::mem::take(&mut self.root.children);
            let active = self.root.active;
            let id = self.next_id;
            self.next_id += 1;
            let mut wrapper = Container {
                id,
                layout: kind,
                children,
                active,
            };
            fix_weights(&mut wrapper);
            self.root.children.push(Child {
                node: Node::Container(wrapper),
                weight: 1.0,
            });
            fix_weights(&mut self.root);
            return true;
        }

        // Avoid a chain of single-child containers: if the parent and the
        // grandparent both hold only one child, move the window up a level so
        // toggling layouts cannot build a tower of redundant containers.
        if path.len() >= 3 {
            let grandparent_path = path[..path.len() - 2].to_vec();
            let parent_index = path[path.len() - 2];
            let grandparent = container_at(&self.root, &grandparent_path);
            let parent_is_single = matches!(
                &grandparent.children[parent_index].node,
                Node::Container(parent) if parent.children.len() == 1
            );
            if parent_is_single && grandparent.children.len() == 1 {
                let weight = grandparent.children[parent_index].weight;
                let only = match &mut container_at_mut(&mut self.root, &grandparent_path).children
                    [parent_index]
                    .node
                {
                    Node::Container(parent) => parent.children.remove(0),
                    Node::Leaf(_) => return false,
                };
                let grandparent = container_at_mut(&mut self.root, &grandparent_path);
                grandparent.children[parent_index] = Child {
                    node: only.node,
                    weight,
                };
                path.pop();
            }
        }

        let parent_path = path[..path.len() - 1].to_vec();
        let parent = container_at_mut(&mut self.root, &parent_path);
        parent.layout = kind;
        true
    }

    /// Cycle the focused container's layout through an i3 layout list.
    pub fn cycle_layout(&mut self, window: Window, sequence: &[LayoutKind]) -> bool {
        if sequence.is_empty() {
            return false;
        }
        let Some(path) = self.path_to(window) else {
            return false;
        };
        let current = container_at(&self.root, &path[..path.len() - 1]).layout;
        let next = current.next_in_sequence(sequence);
        self.set_layout(window, next)
    }

    /// Lay the tree out in `area`.
    ///
    /// `gap` is the space between sibling containers, and `tab_row` the height
    /// of one tab or stacked title. The caller has already applied the outer
    /// gap to `area`; every level here adds `gap` only between its children, so
    /// there is exactly one gap between any two adjacent windows and one at the
    /// outer edge.
    pub fn arrange(&self, area: Rect, gap: i32, tab_row: i32) -> Arrangement {
        let mut out = Arrangement::default();
        arrange_container(&self.root, area, gap, tab_row, &mut out);
        out
    }
}

/// Which container changed layout in a cycle, used by tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Window(Window),
    Container(u64),
}

fn target_of(node: &Node) -> Target {
    match node {
        Node::Leaf(window) => Target::Window(*window),
        Node::Container(container) => Target::Container(container.id),
    }
}

fn fix_weights(container: &mut Container) {
    if container.children.is_empty() {
        container.active = 0;
        return;
    }
    let count = container.children.len();
    let mut total = 0.0f64;
    let mut positive = 0usize;
    for child in &container.children {
        if child.weight > 0.0 {
            total += f64::from(child.weight);
            positive += 1;
        }
    }
    if positive == 0 {
        for child in &mut container.children {
            child.weight = 1.0;
        }
        total = count as f64;
    } else if positive != count {
        let average = total / positive as f64;
        for child in &mut container.children {
            if child.weight <= 0.0 {
                child.weight = average as f32;
                total += average;
            }
        }
    }
    if total > 0.0 && (total - 1.0).abs() > 1e-6 {
        for child in &mut container.children {
            child.weight = (f64::from(child.weight) / total) as f32;
        }
    }
    container.active = container.active.min(count - 1);
}

impl Container {
    fn find_path(&self, window: Window, path: &mut Vec<usize>) -> bool {
        for (index, child) in self.children.iter().enumerate() {
            path.push(index);
            let found = match &child.node {
                Node::Leaf(leaf) => *leaf == window,
                Node::Container(inner) => inner.find_path(window, path),
            };
            if found {
                return true;
            }
            path.pop();
        }
        false
    }

    fn find_container_path(&self, id: u64, path: &mut Vec<usize>) -> bool {
        for (index, child) in self.children.iter().enumerate() {
            path.push(index);
            match &child.node {
                Node::Container(inner) if inner.id == id => return true,
                Node::Container(inner) => {
                    if inner.find_container_path(id, path) {
                        return true;
                    }
                }
                Node::Leaf(_) => {}
            }
            path.pop();
        }
        false
    }
}

fn container_at<'a>(root: &'a Container, path: &[usize]) -> &'a Container {
    let mut container = root;
    for &index in path {
        container = match &container.children[index].node {
            Node::Container(inner) => inner,
            Node::Leaf(_) => unreachable!("path runs through a leaf"),
        };
    }
    container
}

fn container_at_mut<'a>(root: &'a mut Container, path: &[usize]) -> &'a mut Container {
    let mut container = root;
    for &index in path {
        container = match &mut container.children[index].node {
            Node::Container(inner) => inner,
            Node::Leaf(_) => unreachable!("path runs through a leaf"),
        };
    }
    container
}

fn collect_leaves(container: &Container, out: &mut Vec<Window>) {
    for child in &container.children {
        match &child.node {
            Node::Leaf(window) => out.push(*window),
            Node::Container(inner) => collect_leaves(inner, out),
        }
    }
}

/// The leaf a node shows: a leaf is itself, a container is its last focused
/// child, recursively.
fn descend_active(node: &Node) -> Option<Window> {
    match node {
        Node::Leaf(window) => Some(*window),
        Node::Container(container) => {
            if container.children.is_empty() {
                return None;
            }
            let index = container.active.min(container.children.len() - 1);
            descend_active(&container.children[index].node)
        }
    }
}

/// The leaf of a subtree nearest the requested edge, as i3's
/// `con_descend_direction` picks it. Used when a window moves into a
/// neighbouring branch.
fn descend_direction(node: &Node, direction: Direction) -> Option<Window> {
    match node {
        Node::Leaf(window) => Some(*window),
        Node::Container(container) => {
            if container.children.is_empty() {
                return None;
            }
            let index = if container.layout.axis() == direction.axis() {
                if direction.is_forward() {
                    0
                } else {
                    container.children.len() - 1
                }
            } else {
                container.active.min(container.children.len() - 1)
            };
            descend_direction(&container.children[index].node, direction)
        }
    }
}

/// Remove the leaf at `path`, leaving empty containers for `prune` to clean up.
/// Returns the removed node.
fn detach_leaf_in(container: &mut Container, path: &[usize]) -> Option<Node> {
    let index = *path.first()?;
    if path.len() == 1 {
        if index >= container.children.len() {
            return None;
        }
        let child = container.children.remove(index);
        if container.active > index {
            container.active -= 1;
        }
        fix_weights(container);
        return Some(child.node);
    }
    let Node::Container(inner) = &mut container.children.get_mut(index)?.node else {
        return None;
    };
    detach_leaf_in(inner, &path[1..])
}

fn prune_container(container: &mut Container) {
    let mut kept = Vec::with_capacity(container.children.len());
    for child in std::mem::take(&mut container.children) {
        match child.node {
            Node::Container(mut inner) => {
                prune_container(&mut inner);
                if inner.children.is_empty() {
                    continue;
                }
                kept.push(Child {
                    node: Node::Container(inner),
                    weight: child.weight,
                });
            }
            leaf => kept.push(Child {
                node: leaf,
                weight: child.weight,
            }),
        }
    }
    container.children = kept;
    flatten(container);
    fix_weights(container);
}

/// Collapse a redundant pair of single-child split containers, i3's
/// `tree_flatten`.
///
/// A child container that holds exactly one child, where both are splits of
/// opposite axes and the inner one runs the same way as this container, adds a
/// level without changing what is shown: `H [ A, V [ H [ B, C ] ] ]` is
/// `H [ A, B, C ]`. Closing a window or moving one out can leave such a pair
/// behind; splicing the inner children up removes it. A tabbed or stacked
/// container is never itself unfolded: the wrapper and its single child must
/// both be splits, so a tabbed/stacked node is a visible layout of its own, not
/// a wrapper around another orientation.
fn flatten(container: &mut Container) {
    let parent_axis = container.layout.axis();
    let mut flattened = Vec::with_capacity(container.children.len());
    let mut active_position: Option<usize> = None;
    let active = container.active;
    for (index, child) in std::mem::take(&mut container.children)
        .into_iter()
        .enumerate()
    {
        // `(children, active)` of a redundant wrapper, when this child is one.
        let flattened_wrapper = match &child.node {
            Node::Container(con) if con.layout.is_split() && con.children.len() == 1 => {
                match &con.children[0].node {
                    Node::Container(inner)
                        if inner.layout.is_split()
                            && con.layout.axis() != inner.layout.axis()
                            && inner.layout.axis() == parent_axis =>
                    {
                        Some((inner.children.clone(), inner.active))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((children, inner_active)) = flattened_wrapper {
            if index == active {
                // The active path went through the wrapper: keep pointing at
                // the same leaf by offsetting into the spliced children by the
                // inner container's active index, not at the first of them.
                let offset = inner_active.min(children.len().saturating_sub(1));
                active_position = Some(flattened.len() + offset);
            }
            flattened.extend(children);
        } else {
            if index == active {
                active_position = Some(flattened.len());
            }
            flattened.push(child);
        }
    }
    container.children = flattened;
    container.active = active_position
        .unwrap_or(active)
        .min(container.children.len().saturating_sub(1));
}

/// Split `total` pixels between children by weight with `gap` between each
/// pair. The last child takes the remainder, so rounding never leaves a seam.
fn split_lengths(total: i32, weights: &[f32], gap: i32) -> Vec<i32> {
    let count = weights.len();
    if count == 0 {
        return Vec::new();
    }
    let gaps = gap.saturating_mul(count as i32 - 1);
    let usable = (total - gaps).max(1);
    let sum: f32 = weights.iter().map(|weight| weight.max(0.0001)).sum();
    let mut lengths = Vec::with_capacity(count);
    let mut used = 0i32;
    for (index, weight) in weights.iter().enumerate() {
        let length = if index + 1 == count {
            (usable - used).max(1)
        } else {
            let share = ((usable as f32) * weight.max(0.0001) / sum).round() as i32;
            let remaining = (count - 1 - index) as i32;
            share.clamp(1, (usable - used - remaining).max(1))
        };
        lengths.push(length);
        used += length;
    }
    lengths
}

fn arrange_container(
    container: &Container,
    rect: Rect,
    gap: i32,
    tab_row: i32,
    out: &mut Arrangement,
) {
    let count = container.children.len();
    if count == 0 {
        return;
    }
    match container.layout {
        LayoutKind::SplitH | LayoutKind::SplitV => {
            let horizontal = container.layout == LayoutKind::SplitH;
            let weights: Vec<f32> = container
                .children
                .iter()
                .map(|child| child.weight)
                .collect();
            let total = if horizontal {
                i32::from(rect.width)
            } else {
                i32::from(rect.height)
            };
            let lengths = split_lengths(total, &weights, gap);
            let mut offset = if horizontal {
                i32::from(rect.x)
            } else {
                i32::from(rect.y)
            };
            for (index, child) in container.children.iter().enumerate() {
                let length = lengths[index].max(1) as u16;
                let child_rect = if horizontal {
                    Rect {
                        x: offset as i16,
                        y: rect.y,
                        width: length,
                        height: rect.height,
                    }
                } else {
                    Rect {
                        x: rect.x,
                        y: offset as i16,
                        width: rect.width,
                        height: length,
                    }
                };
                arrange_node(&child.node, child_rect, gap, tab_row, out);
                offset += lengths[index].max(1) + gap;
            }
        }
        LayoutKind::Tabbed | LayoutKind::Stacked => {
            let active = container.active.min(count - 1);
            let strip_height = match container.layout {
                LayoutKind::Tabbed => tab_row,
                LayoutKind::Stacked => tab_row.saturating_mul(count as i32),
                _ => unreachable!(),
            }
            .clamp(0, i32::from(rect.height));
            let strip_rect = Rect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: strip_height as u16,
            };
            let content = Rect {
                x: rect.x,
                y: (i32::from(rect.y) + strip_height) as i16,
                width: rect.width,
                height: (i32::from(rect.height) - strip_height).max(0) as u16,
            };
            let mut targets = Vec::with_capacity(count);
            let mut members = Vec::with_capacity(count);
            let mut child_layouts = Vec::with_capacity(count);
            for child in &container.children {
                let mut leaves = Vec::new();
                match &child.node {
                    Node::Leaf(window) => leaves.push(*window),
                    Node::Container(inner) => collect_leaves(inner, &mut leaves),
                }
                targets.push(descend_active(&child.node).unwrap_or(0));
                members.push(leaves);
                child_layouts.push(match &child.node {
                    Node::Container(inner) => Some(inner.layout),
                    Node::Leaf(_) => None,
                });
            }
            out.strips.push(TabStrip {
                container: container.id,
                layout: container.layout,
                rect: strip_rect,
                active,
                targets,
                members,
                child_layouts,
            });
            arrange_node(&container.children[active].node, content, gap, tab_row, out);
        }
    }
}

fn arrange_node(node: &Node, rect: Rect, gap: i32, tab_row: i32, out: &mut Arrangement) {
    match node {
        Node::Leaf(window) => {
            out.placements.push(Placement {
                window: *window,
                rect,
            });
            out.visible.push(*window);
        }
        Node::Container(container) => arrange_container(container, rect, gap, tab_row, out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i16, y: i16, width: u16, height: u16) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn placement(arrangement: &Arrangement, window: Window) -> &Rect {
        &arrangement
            .placements
            .iter()
            .find(|placement| placement.window == window)
            .unwrap_or_else(|| panic!("window {window} was not placed"))
            .rect
    }

    /// A workspace like the default: two windows side by side.
    fn two_side_by_side() -> Tiling {
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling
    }

    #[test]
    fn a_second_window_opens_beside_the_first() {
        let tiling = two_side_by_side();
        assert_eq!(tiling.leaves(), vec![1, 2]);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 10, 24);
        let one = placement(&arranged, 1);
        let two = placement(&arranged, 2);
        assert_eq!(one.y, two.y, "same row");
        assert_eq!(one.y, 0);
        assert_eq!(one.height, 600);
        assert_eq!(one.x, 0);
        assert_eq!(two.x, one.x + one.width as i16 + 10, "one gap between them");
        assert_eq!(
            i32::from(two.x) + i32::from(two.width),
            1000,
            "the second fills to the edge"
        );
    }

    #[test]
    fn a_third_window_opens_beside_the_window_with_focus() {
        let mut tiling = two_side_by_side();
        tiling.insert(3, Some(1));
        assert_eq!(tiling.leaves(), vec![1, 3, 2]);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 10, 24);
        let (one, three, two) = (
            placement(&arranged, 1),
            placement(&arranged, 3),
            placement(&arranged, 2),
        );
        assert!(one.x < three.x && three.x < two.x, "1, 3, 2 left to right");
    }

    #[test]
    fn split_toggle_wraps_a_window_so_the_next_one_stacks_below_it() {
        let mut tiling = two_side_by_side();
        // Focus window 2 and split it vertically, then open window 3.
        assert!(tiling.split_toggle(2));
        tiling.insert(3, Some(2));
        assert_eq!(tiling.leaves(), vec![1, 2, 3]);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        let (one, two, three) = (
            placement(&arranged, 1),
            placement(&arranged, 2),
            placement(&arranged, 3),
        );
        // 1 is on the left, 2 and 3 are stacked on the right.
        assert_eq!(one.x, 0);
        assert_eq!(one.height, 600);
        assert_eq!(two.x, three.x);
        assert_eq!(two.y, 0);
        assert_eq!(three.y, two.height as i16);
    }

    #[test]
    fn splitting_the_only_window_flips_the_workspace_orientation() {
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        assert!(tiling.split_toggle(1));
        assert_eq!(tiling.root.layout, LayoutKind::SplitV);
        tiling.insert(2, Some(1));
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        assert!(placement(&arranged, 2).y > 0, "second one below");
    }

    #[test]
    fn focus_moves_through_the_tree_in_each_direction() {
        // Layout: splith [ 1, splitv [ 2, 3 ] ].
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        tiling.focus(1);

        // Descending into the right-hand column picks its last focused child,
        // which was 3 when it opened.
        assert_eq!(tiling.focus_dir(Some(1), Direction::Right), Some(3));
        // The root runs horizontally, so there is nothing above or below 1 to
        // move focus to; down only moves within the vertical container.
        assert_eq!(tiling.focus_dir(Some(1), Direction::Down), None);
        assert_eq!(tiling.focus_dir(Some(1), Direction::Up), None);
        assert_eq!(tiling.focus_dir(Some(1), Direction::Left), None);
        assert_eq!(tiling.focus_dir(Some(2), Direction::Down), Some(3));
        assert_eq!(tiling.focus_dir(Some(3), Direction::Up), Some(2));
        assert_eq!(tiling.focus_dir(Some(2), Direction::Up), None);
        assert_eq!(tiling.focus_dir(Some(3), Direction::Left), Some(1));
        assert_eq!(tiling.focus_dir(Some(2), Direction::Left), Some(1));
        assert_eq!(tiling.focus_dir(Some(3), Direction::Right), None);
        // Once 2 has been focused, it is what focus right from 1 lands on.
        tiling.focus(2);
        assert_eq!(tiling.focus_dir(Some(1), Direction::Right), Some(2));
    }

    #[test]
    fn moving_right_swaps_siblings_and_moving_left_swaps_back() {
        let mut tiling = two_side_by_side();
        assert!(tiling.move_dir(1, Direction::Right));
        assert_eq!(tiling.leaves(), vec![2, 1]);
        assert!(tiling.move_dir(1, Direction::Left));
        assert_eq!(tiling.leaves(), vec![1, 2]);
    }

    #[test]
    fn moving_off_the_edge_of_the_workspace_does_nothing() {
        let mut tiling = two_side_by_side();
        // Along the workspace's own axis there is no neighbour to swap with.
        assert!(!tiling.move_dir(1, Direction::Left));
        assert!(!tiling.move_dir(2, Direction::Right));
        assert_eq!(tiling.leaves(), vec![1, 2]);
    }

    #[test]
    fn moving_across_the_workspace_axis_adds_an_outer_split() {
        // i3's guide: moving a window up or down on a horizontal workspace
        // turns the workspace vertical and leaves the other windows in a row.
        let mut tiling = two_side_by_side();
        assert!(tiling.move_dir(1, Direction::Up));
        assert_eq!(tiling.root.layout, LayoutKind::SplitV);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        let one = placement(&arranged, 1);
        let two = placement(&arranged, 2);
        assert_eq!(one.y, 0, "1 is on top");
        assert!(two.y > 0, "2 is below it");
        assert_eq!(one.width, 1000, "both span the width");
    }

    #[test]
    fn moving_out_of_a_perpendicular_container_leaves_the_branch() {
        // splith [ 1, splitv [ 2, 3 ] ]; focus 3 and move left: it should end
        // up left of the branch it came from, not swap with 2.
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));

        assert!(tiling.move_dir(3, Direction::Left));
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        // 3 left its branch and sits between the branch it was in (now 2) and
        // the window that was to its left.
        assert!(placement(&arranged, 1).x < placement(&arranged, 3).x);
        assert!(placement(&arranged, 3).x < placement(&arranged, 2).x);
    }

    #[test]
    fn moving_at_the_edge_of_a_nested_container_climbs_to_the_next_axis_container() {
        // splith [ 1, splitv [ 2, splith [ 3, 4 ] ] ]; focus 4 and move left:
        // the parent splith [3,4] has no left sibling for 4, so the move climbs
        // to the outer splitv (vertical) and then to the root splith, where the
        // whole branch holding 4 is to the right of 1 and moves before it.
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        tiling.split_toggle(3);
        tiling.insert(4, Some(3));
        assert_eq!(tiling.leaves(), vec![1, 2, 3, 4]);

        assert!(tiling.move_dir(4, Direction::Left));
        // 4 left its inner container and is now a direct child of the root,
        // left of the branch it came from.
        let arranged = tiling.arrange(rect(0, 0, 1200, 600), 0, 24);
        let one = placement(&arranged, 1);
        let four = placement(&arranged, 4);
        assert!(
            one.x < four.x,
            "4 stays right of 1 (x {} vs {})",
            one.x,
            four.x
        );
        assert!(four.x < placement(&arranged, 3).x);
    }

    #[test]
    fn moving_down_forces_a_vertical_workspace_with_an_implicit_container() {
        // i3's guide example: three terminals side by side, move one down; the
        // workspace becomes vertical and a horizontal container keeps the other
        // two.
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.insert(3, Some(2));
        assert!(tiling.move_dir(3, Direction::Down));

        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        let (one, two, three) = (
            placement(&arranged, 1),
            placement(&arranged, 2),
            placement(&arranged, 3),
        );
        assert_eq!(one.y, two.y, "1 and 2 stay side by side");
        assert_eq!(one.x, 0);
        assert!(two.x > 0);
        assert!(three.y > 0, "3 is now below them");
        assert_eq!(three.x, 0);
        assert_eq!(three.width, 1000, "3 spans the width underneath");
        assert_eq!(tiling.root.layout, LayoutKind::SplitV);
    }

    #[test]
    fn moving_right_into_a_branch_places_the_window_on_its_near_side() {
        // splith [ 1, splitv [ 2, 3 ] ]; focus 1 and move right: it enters the
        // vertical branch instead of swapping past it.
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));

        assert!(tiling.move_dir(1, Direction::Right));
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        let (one, two, three) = (
            placement(&arranged, 1),
            placement(&arranged, 2),
            placement(&arranged, 3),
        );
        // 1 joined the vertical branch, after the leaf it descends to (3).
        assert_eq!(one.x, two.x);
        assert_eq!(two.x, three.x);
        assert!(two.y < three.y);
        assert!(three.y < one.y);
    }

    #[test]
    fn resizing_changes_the_split_ratio_not_the_window_size() {
        let mut tiling = two_side_by_side();
        let before = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        let width_before = placement(&before, 1).width;
        assert!(tiling.resize(1, Axis::Horizontal, true, 0.15));
        let after = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        assert!(placement(&after, 1).width > width_before);
        assert_eq!(
            i32::from(placement(&after, 1).width) + i32::from(placement(&after, 2).width),
            1000
        );

        // Shrinking goes back down.
        assert!(tiling.resize(1, Axis::Horizontal, false, 0.15));
        let back = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        assert_eq!(placement(&back, 1).width, width_before);
    }

    #[test]
    fn resizing_in_a_direction_the_container_does_not_run_does_nothing() {
        let mut tiling = two_side_by_side();
        assert!(!tiling.resize(1, Axis::Vertical, true, 0.15));
    }

    #[test]
    fn layout_cycle_turns_a_workspace_into_tabs_and_back() {
        let mut tiling = two_side_by_side();
        let forward = [LayoutKind::SplitH, LayoutKind::Tabbed, LayoutKind::SplitV];
        let reverse = [LayoutKind::SplitV, LayoutKind::SplitH, LayoutKind::Tabbed];

        assert!(tiling.cycle_layout(1, &forward));
        // The workspace children were wrapped in a tabbed container.
        assert_eq!(tiling.root.children.len(), 1);
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("expected a container");
        };
        assert_eq!(tabs.layout, LayoutKind::Tabbed);

        // Next press: tabbed → splitv on the same container.
        assert!(tiling.cycle_layout(1, &forward));
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("expected a container");
        };
        assert_eq!(tabs.layout, LayoutKind::SplitV);

        // `layout toggle splitv splith tabbed` from splitv goes to splith.
        assert!(tiling.cycle_layout(1, &reverse));
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("expected a container");
        };
        assert_eq!(tabs.layout, LayoutKind::SplitH);
        // And the forward cycle from splith goes to tabbed again.
        assert!(tiling.cycle_layout(1, &forward));
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("expected a container");
        };
        assert_eq!(tabs.layout, LayoutKind::Tabbed);
    }

    #[test]
    fn inserting_with_no_anchor_joins_a_wrapped_root_container() {
        // The review's case: `layout tabbed` on a workspace wraps its children
        // in a tabbed container under the root. A window moved to the workspace
        // (or opened with nothing focused) has no anchor; appending it to the
        // root would put it beside the tab container instead of in it. The
        // fallback anchor is the tree's active leaf, which lives inside the
        // wrapper, so the window becomes another tab.
        let mut tiling = two_side_by_side();
        tiling.focus(1);
        assert!(tiling.set_layout(1, LayoutKind::Tabbed));
        assert_eq!(tiling.root.children.len(), 1, "root holds the wrapper");

        tiling.insert(3, None);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        assert_eq!(arranged.strips.len(), 1);
        assert_eq!(
            arranged.strips[0].targets,
            vec![1, 3, 2],
            "3 is a tab in the same container, not beside it"
        );
        // 3 follows the active tab (1) and becomes the visible one.
        assert_eq!(arranged.visible, vec![3]);
        assert!(placed_or_visible(&arranged, 3));
        assert!(!placed_or_visible(&arranged, 1));
        // No new sibling was added at the workspace root.
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("expected the tabbed wrapper");
        };
        assert_eq!(tabs.children.len(), 3);
    }

    #[test]
    fn inserting_with_no_anchor_into_a_stacked_root_wrapper_joins_it() {
        let mut tiling = two_side_by_side();
        tiling.focus(2);
        assert!(tiling.set_layout(2, LayoutKind::Stacked));
        tiling.insert(3, None);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 20);
        assert_eq!(arranged.strips.len(), 1);
        assert_eq!(arranged.strips[0].layout, LayoutKind::Stacked);
        assert_eq!(arranged.strips[0].targets, vec![1, 2, 3]);
        assert_eq!(arranged.strips[0].rect.height, 60, "three title rows");
    }

    #[test]
    fn closing_a_window_collapses_a_redundant_split_wrapper() {
        // H [ 1, V [ H [ 2, 4 ], 3 ] ] is i3's tree_flatten example. When 3
        // closes, V holds only H[2,4]; V is a vertical wrapper around a
        // horizontal container inside a horizontal parent, so it adds a level
        // and nothing else, and flattening removes it: H [ 1, 2, 4 ].
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        tiling.split_toggle(2);
        tiling.insert(4, Some(2));
        assert_eq!(tiling.leaves(), vec![1, 2, 4, 3]);
        assert!(tiling.remove(3));
        assert_eq!(tiling.leaves(), vec![1, 2, 4]);
        assert_eq!(tiling.root.children.len(), 3, "the wrapper is gone");
        assert!(matches!(tiling.root.children[0].node, Node::Leaf(1)));
        // All three now share one horizontal row.
        let arranged = tiling.arrange(rect(0, 0, 1200, 600), 0, 24);
        let (one, two, four) = (
            placement(&arranged, 1),
            placement(&arranged, 2),
            placement(&arranged, 4),
        );
        assert_eq!(one.y, two.y);
        assert_eq!(two.y, four.y);
        assert!(one.x < two.x && two.x < four.x);
    }

    #[test]
    fn flattening_keeps_the_active_leaf_through_the_spliced_wrapper() {
        // H [ 1, V [ H [ 2, 4 ], 3 ] ] with 4 focused: the active path runs
        // through the vertical wrapper and into the second child of the inner
        // horizontal container. Removing 3 flattens the wrapper; the active
        // index must land on 4, not on the first spliced child (2).
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        tiling.split_toggle(2);
        tiling.insert(4, Some(2));
        tiling.focus(4);
        assert_eq!(tiling.active_leaf(), Some(4));
        assert_eq!(tiling.leaves(), vec![1, 2, 4, 3]);

        assert!(tiling.remove(3));
        assert_eq!(tiling.leaves(), vec![1, 2, 4]);
        assert_eq!(tiling.root.children.len(), 3, "the wrapper is gone");
        assert_eq!(
            tiling.active_leaf(),
            Some(4),
            "the active leaf follows the spliced container's active child"
        );
        // Focus direction from the root container agrees: left of 4 is 2.
        assert_eq!(tiling.focus_dir(Some(4), Direction::Left), Some(2));
    }

    #[test]
    fn flattening_leaves_a_tabbed_container_alone() {
        // A tabbed container is a visible layout, not a wrapper: it is never
        // unfolded even when it holds a single child.
        let mut tiling = two_side_by_side();
        tiling.focus(1);
        tiling.set_layout(1, LayoutKind::Tabbed);
        // Remove one tab so the tabbed container has a single child, then make
        // an unrelated change that runs prune.
        assert!(tiling.remove(2));
        assert_eq!(tiling.root.children.len(), 1);
        let Node::Container(tabs) = &tiling.root.children[0].node else {
            panic!("the wrapper should stay");
        };
        assert_eq!(tabs.layout, LayoutKind::Tabbed);
        assert_eq!(tabs.children.len(), 1);
    }

    #[test]
    fn set_layout_wraps_a_workspace_with_several_direct_children() {
        let mut tiling = two_side_by_side();
        tiling.focus(1);
        assert!(tiling.set_layout(1, LayoutKind::Tabbed));
        assert_eq!(tiling.root.children.len(), 1);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 24);
        assert_eq!(arranged.strips.len(), 1);
        assert_eq!(arranged.strips[0].layout, LayoutKind::Tabbed);
        assert_eq!(arranged.visible, vec![1], "only the active tab is shown");
        assert!(arranged.placements.iter().all(|p| p.window != 2));
        // The visible child is placed below the strip.
        assert_eq!(placement(&arranged, 1).y, 24);
        assert_eq!(placement(&arranged, 1).height, 576);
    }

    #[test]
    fn a_tabbed_container_shows_one_child_and_focus_switches_the_tab() {
        let mut tiling = two_side_by_side();
        tiling.set_layout(1, LayoutKind::Tabbed);
        tiling.focus(1);
        let first = tiling.arrange(rect(0, 0, 1000, 600), 0, 20);
        assert_eq!(first.visible, vec![1]);
        assert_eq!(first.strips[0].active, 0);
        assert_eq!(first.strips[0].targets, vec![1, 2]);

        assert!(tiling.focus(2), "changing tab is a visible change");
        let second = tiling.arrange(rect(0, 0, 1000, 600), 0, 20);
        assert_eq!(second.visible, vec![2]);
        assert_eq!(second.strips[0].active, 1);
    }

    #[test]
    fn focus_left_right_cycles_tabs_and_stacked_titles() {
        let mut tiling = two_side_by_side();
        tiling.set_layout(1, LayoutKind::Tabbed);
        tiling.focus(1);
        assert_eq!(tiling.focus_dir(Some(1), Direction::Right), Some(2));
        assert_eq!(tiling.focus_dir(Some(2), Direction::Left), Some(1));

        tiling.set_layout(1, LayoutKind::Stacked);
        tiling.focus(1);
        assert_eq!(tiling.focus_dir(Some(1), Direction::Down), Some(2));
        assert_eq!(tiling.focus_dir(Some(2), Direction::Up), Some(1));
    }

    #[test]
    fn a_stacked_container_gives_each_title_a_row() {
        let mut tiling = two_side_by_side();
        tiling.focus(1);
        tiling.set_layout(1, LayoutKind::Stacked);
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 20);
        assert_eq!(arranged.strips.len(), 1);
        assert_eq!(arranged.strips[0].rect.height, 40, "two rows");
        assert_eq!(placement(&arranged, 1).y, 40);
        assert_eq!(placement(&arranged, 1).height, 560);
    }

    #[test]
    fn removing_a_window_collapses_only_what_became_empty() {
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        assert!(tiling.remove(3));
        // The single-child vertical container stays, keeping the split.
        assert_eq!(tiling.leaves(), vec![1, 2]);
        assert!(tiling.remove(2));
        assert_eq!(tiling.leaves(), vec![1]);
        assert_eq!(tiling.root.children.len(), 1, "empty containers are gone");
        assert!(tiling.remove(1));
        assert!(tiling.is_empty());
    }

    #[test]
    fn a_tabbed_container_removes_a_closed_tab_and_shows_another() {
        let mut tiling = two_side_by_side();
        tiling.set_layout(1, LayoutKind::Tabbed);
        tiling.focus(2);
        assert!(tiling.remove(2));
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 0, 20);
        assert_eq!(arranged.strips[0].targets, vec![1]);
        assert!(placed_or_visible(&arranged, 1));
    }

    fn placed_or_visible(arrangement: &Arrangement, window: Window) -> bool {
        arrangement.placements.iter().any(|p| p.window == window)
    }

    #[test]
    fn gaps_between_windows_are_kept_at_every_depth() {
        // splith [ 1, splitv [ 2, 3 ] ] with a gap of 10: 1 and the right
        // column are 10 apart, and 2 and 3 are 10 apart.
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.split_toggle(2);
        tiling.insert(3, Some(2));
        let arranged = tiling.arrange(rect(0, 0, 1000, 600), 10, 24);
        let one = placement(&arranged, 1);
        let two = placement(&arranged, 2);
        let three = placement(&arranged, 3);
        assert_eq!(two.x, one.x + one.width as i16 + 10);
        assert_eq!(three.y, two.y + two.height as i16 + 10);
        assert_eq!(i32::from(two.x) + i32::from(two.width), 1000);
        assert_eq!(i32::from(three.y) + i32::from(three.height), 600);
    }

    #[test]
    fn weights_always_sum_to_one_and_never_leave_a_seam() {
        let mut tiling = Tiling::new();
        tiling.insert(1, None);
        tiling.insert(2, Some(1));
        tiling.insert(3, Some(2));
        for _ in 0..4 {
            tiling.resize(1, Axis::Horizontal, true, 0.15);
        }
        // Even after heavy resizing, the children fill the area exactly.
        let arranged = tiling.arrange(rect(0, 0, 901, 600), 7, 24);
        let mut x = 0i32;
        let mut sorted: Vec<&Placement> = arranged.placements.iter().collect();
        sorted.sort_by_key(|placement| placement.rect.x);
        for placement in sorted {
            assert_eq!(placement.rect.x as i32, x);
            x += i32::from(placement.rect.width) + 7;
        }
        assert_eq!(x - 7, 901);
    }
}
