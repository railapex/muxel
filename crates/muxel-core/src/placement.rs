//! Where a file, diff or web page opens when the request names no tab or split.

use crate::InstanceKind;
use crate::pane::{
    EDGE_EPSILON, LeafData, PaneNode, Rect, SplitDirection, add_tab, append_column, leaf_rects,
    remove, set_active_tab, side_neighbor, side_neighbor_where, split,
};
use uuid::Uuid;

/// Who asked for a resource (a file, diff or web page) to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceOrigin {
    /// A pane opened it through a link or its diff button.
    Pane(Uuid),
    /// An editor asked to open a preview alongside its source.
    Preview(Uuid),
    /// muxel's own chrome opened it: the file browser, palette, find panel,
    /// sidebar or git panel. `near` is usually the focused pane.
    Chrome { near: Option<Uuid> },
}

impl ResourceOrigin {
    /// The pane for an explicit tab or split, or a narrow-window fallback.
    pub fn anchor(self) -> Option<Uuid> {
        match self {
            Self::Pane(opener) | Self::Preview(opener) => Some(opener),
            Self::Chrome { near } => near,
        }
    }
}

/// A new page column must leave every pane at least this many terminal columns.
pub const PAGE_SPLIT_FLOOR_COLUMNS: u16 = 80;

/// Place a file, diff or web page that names no tab or split. Use the rightmost
/// pages-only group (topmost when right edges tie), a new full-height column
/// if it fits, or the previous caller-specific placement.
///
/// A docked preview prefers another pages-only group beside its source, then
/// any other pages-only group, then a split beside the source if it fits.
/// Otherwise it uses the previous placement, which keeps the source visible.
///
/// `layout_fits` accepts a candidate only when its measured width is enough.
/// An empty layout takes the page as its only pane.
pub fn place_resource(
    layout: &mut Option<PaneNode>,
    iid: Uuid,
    kind: InstanceKind,
    origin: ResourceOrigin,
    layout_fits: impl FnOnce(&PaneNode) -> bool,
    kind_of: impl Fn(Uuid) -> Option<InstanceKind>,
) -> bool {
    let Some(root) = layout.as_ref() else {
        *layout = Some(PaneNode::leaf(iid));
        return true;
    };
    let pages_only = |leaf: &LeafData| {
        !leaf.tabs.is_empty()
            && leaf.tabs.iter().all(|&tab| {
                matches!(
                    kind_of(tab),
                    Some(InstanceKind::Editor | InstanceKind::Diff | InstanceKind::Browser)
                )
            })
    };
    if let ResourceOrigin::Preview(source) = origin
        && let Some(tabs) = root.tab_group(source)
    {
        if !tabs.contains(&iid) {
            return place_preview(layout, iid, source, layout_fits, pages_only);
        }
        // Move a preview previously tabbed with its source as one change.
        let mut moved = layout.clone();
        if iid == source
            || !remove(&mut moved, iid)
            || !place_preview(&mut moved, iid, source, layout_fits, pages_only)
        {
            return false;
        }
        *layout = moved;
        return true;
    }

    if let Some(target) = pages_group(root, pages_only) {
        return add_tab(layout, target, iid);
    }
    let widened = append_column(root.clone(), iid);
    if layout_fits(&widened) {
        *layout = Some(widened);
        return true;
    }

    if let ResourceOrigin::Pane(opener) | ResourceOrigin::Preview(opener) = origin
        && root.leaf_containing(opener).is_some()
    {
        return match side_neighbor(root, opener) {
            Some(neighbor) => add_tab(layout, neighbor, iid),
            None => split(layout, opener, SplitDirection::Horizontal, iid),
        };
    }
    let instances: Vec<_> = root
        .collect_instances()
        .into_iter()
        .filter_map(|candidate| kind_of(candidate).map(|kind| (candidate, kind)))
        .collect();
    let near = origin.anchor();
    if let Some(group) = nearest_kind_instance(&instances, kind, near) {
        return add_tab(layout, group, iid);
    }
    let anchor = near
        .filter(|near| root.leaf_containing(*near).is_some())
        .or_else(|| root.first_instance());
    anchor.is_some_and(|anchor| split(layout, anchor, SplitDirection::Horizontal, iid))
}

fn place_preview(
    layout: &mut Option<PaneNode>,
    iid: Uuid,
    source: Uuid,
    layout_fits: impl FnOnce(&PaneNode) -> bool,
    pages_only: impl Fn(&LeafData) -> bool,
) -> bool {
    let Some(root) = layout.as_ref() else {
        return false;
    };
    let target = side_neighbor_where(root, source, &pages_only).or_else(|| {
        pages_group(root, |leaf| {
            pages_only(leaf) && !leaf.tabs.contains(&source)
        })
    });
    let placed = if let Some(target) = target {
        add_tab(layout, target, iid)
    } else if let Some(neighbor) = side_neighbor(root, source) {
        let mut candidate = layout.clone();
        if !split(&mut candidate, source, SplitDirection::Horizontal, iid) {
            return false;
        }
        if candidate.as_ref().is_some_and(layout_fits) {
            *layout = candidate;
            true
        } else {
            add_tab(layout, neighbor, iid)
        }
    } else {
        // A source alone in its row gets the same split at every width.
        split(layout, source, SplitDirection::Horizontal, iid)
    };
    placed && set_active_tab(layout, source)
}

fn pages_group(root: &PaneNode, eligible: impl Fn(&LeafData) -> bool) -> Option<Uuid> {
    let mut best: Option<(Rect, Uuid)> = None;
    for (rect, leaf) in leaf_rects(root) {
        if !eligible(leaf) {
            continue;
        }
        if best.is_none_or(|(held, _)| {
            let (right, held_right) = (rect.x + rect.w, held.x + held.w);
            right > held_right + EDGE_EPSILON
                || ((right - held_right).abs() <= EDGE_EPSILON && rect.y < held.y - EDGE_EPSILON)
        }) {
            best = Some((rect, leaf.active_instance()));
        }
    }
    best.map(|(_, tab)| tab)
}

/// The instance of `kind` closest to `near` in reading order (the first one when
/// `near` isn't listed).
fn nearest_kind_instance(
    instances: &[(Uuid, InstanceKind)],
    kind: InstanceKind,
    near: Option<Uuid>,
) -> Option<Uuid> {
    let near_index = near.and_then(|near| {
        instances
            .iter()
            .position(|(candidate, _)| *candidate == near)
    });
    instances
        .iter()
        .enumerate()
        .filter(|(_, (_, candidate_kind))| *candidate_kind == kind)
        .min_by_key(|(index, _)| near_index.map_or(*index, |near| index.abs_diff(near)))
        .map(|(_, (candidate, _))| *candidate)
}

#[cfg(test)]
mod tests {
    use super::{
        InstanceKind, PAGE_SPLIT_FLOOR_COLUMNS, PaneNode, ResourceOrigin, Uuid, leaf_rects,
        place_resource,
    };
    use crate::pane::{SplitDirection, add_tab, set_active_tab, split};
    use std::collections::HashMap;

    use InstanceKind::{Browser, Diff, Editor, Terminal};

    /// A layout plus the kind of every instance in it.
    #[derive(Default)]
    struct Fixture {
        layout: Option<PaneNode>,
        kinds: HashMap<Uuid, InstanceKind>,
    }

    impl Fixture {
        /// One pane holding a single instance of `kind`.
        fn with(kind: InstanceKind) -> (Self, Uuid) {
            let mut fixture = Self::default();
            let iid = fixture.instance(kind);
            fixture.layout = Some(PaneNode::leaf(iid));
            (fixture, iid)
        }

        fn instance(&mut self, kind: InstanceKind) -> Uuid {
            let iid = Uuid::new_v4();
            self.kinds.insert(iid, kind);
            iid
        }

        /// A new pane of `kind`, split from `beside`'s pane.
        fn split(&mut self, beside: Uuid, direction: SplitDirection, kind: InstanceKind) -> Uuid {
            let iid = self.instance(kind);
            assert!(split(&mut self.layout, beside, direction, iid));
            iid
        }

        /// A new tab of `kind` in `group`'s pane.
        fn tab(&mut self, group: Uuid, kind: InstanceKind) -> Uuid {
            let iid = self.instance(kind);
            assert!(add_tab(&mut self.layout, group, iid));
            iid
        }

        /// Open a resource of `kind` with no explicit placement.
        fn open(&mut self, kind: InstanceKind, origin: ResourceOrigin) -> Uuid {
            self.open_in(Some(1_000.0), kind, origin)
        }

        fn open_in(
            &mut self,
            width_cols: Option<f32>,
            kind: InstanceKind,
            origin: ResourceOrigin,
        ) -> Uuid {
            let iid = Uuid::new_v4();
            let kinds = &self.kinds;
            assert!(place_resource(
                &mut self.layout,
                iid,
                kind,
                origin,
                |widened| width_cols.is_some_and(|cols| {
                    leaf_rects(widened)
                        .iter()
                        .all(|(rect, _)| rect.w * cols >= f32::from(PAGE_SPLIT_FLOOR_COLUMNS))
                }),
                |id| kinds.get(&id).copied(),
            ));
            self.kinds.insert(iid, kind);
            iid
        }

        fn group(&self, iid: Uuid) -> Vec<Uuid> {
            self.root().tab_group(iid).expect("placed").to_vec()
        }

        fn root(&self) -> &PaneNode {
            self.layout.as_ref().expect("layout")
        }

        /// The panes left to right when the root is one row of columns.
        fn columns(&self) -> usize {
            match self.root() {
                PaneNode::Split {
                    direction: SplitDirection::Horizontal,
                    children,
                    ..
                } => children.len(),
                _ => 1,
            }
        }
    }

    /// A split of `children` sized `sizes`.
    fn sized(direction: SplitDirection, sizes: [f32; 2], children: [PaneNode; 2]) -> PaneNode {
        PaneNode::Split {
            direction,
            sizes: sizes.to_vec(),
            children: children.to_vec(),
        }
    }

    #[test]
    fn a_browser_alone_opens_a_new_page_as_a_tab() {
        let (mut f, browser) = Fixture::with(Browser);
        let popup = f.open(Browser, ResourceOrigin::Pane(browser));
        assert_eq!(f.group(popup), [browser, popup]);
        assert_eq!(f.columns(), 1);
    }

    #[test]
    fn a_browser_in_the_pages_group_opens_a_new_page_in_that_group() {
        let (mut f, terminal) = Fixture::with(Terminal);
        let browser = f.split(terminal, SplitDirection::Horizontal, Browser);
        let popup = f.open(Browser, ResourceOrigin::Pane(browser));
        assert_eq!(f.group(popup), [browser, popup]);
    }

    #[test]
    fn a_narrow_open_skips_a_rightmost_mixed_group_with_a_session_in_front() {
        let (mut f, notes) = Fixture::with(Editor);
        let opener = f.split(notes, SplitDirection::Horizontal, Terminal);
        let middle = f.split(opener, SplitDirection::Horizontal, Terminal);
        let right = f.split(middle, SplitDirection::Horizontal, Terminal);
        let diff = f.tab(right, Diff);
        assert!(set_active_tab(&mut f.layout, right));

        let page = f.open_in(Some(230.0), Browser, ResourceOrigin::Pane(opener));
        assert_eq!(f.group(page), [notes, page]);
        assert_eq!(f.group(right), [right, diff]);
    }

    #[test]
    fn the_top_pages_group_wins_when_pages_share_the_same_right_edge() {
        let (mut f, top) = Fixture::with(Terminal);
        let bottom = f.split(top, SplitDirection::Vertical, Terminal);
        let top_page = f.split(top, SplitDirection::Horizontal, Browser);
        let bottom_page = f.split(bottom, SplitDirection::Horizontal, Editor);

        let page = f.open(Diff, ResourceOrigin::Pane(bottom));
        assert_eq!(f.group(page), [top_page, page]);
        assert_eq!(f.group(bottom_page), [bottom_page]);
    }

    #[test]
    fn the_first_page_takes_one_column_of_the_widest_row_at_the_right_edge() {
        let (mut f, top_left) = Fixture::with(Terminal);
        let bottom = f.split(top_left, SplitDirection::Vertical, Terminal);
        let top_right = f.split(top_left, SplitDirection::Horizontal, Terminal);

        let first = f.open(Editor, ResourceOrigin::Pane(top_left));
        let PaneNode::Split {
            direction: SplitDirection::Horizontal,
            children,
            sizes,
        } = f.root()
        else {
            panic!("a row of columns");
        };
        assert_eq!(children.len(), 2);
        assert_eq!(
            children[0].collect_instances(),
            [top_left, top_right, bottom]
        );
        assert_eq!(children[1].collect_instances(), [first]);
        // The top row has two terminals. All three columns, including the
        // full-height page, should receive a third of the available width.
        assert_eq!(sizes[0], 2.0 * sizes[1]);
        let next = f.open(Browser, ResourceOrigin::Pane(bottom));
        assert_eq!(f.group(next), [first, next]);
    }

    #[test]
    fn a_new_column_takes_an_even_share_without_equalizing_the_old_columns() {
        let mut f = Fixture::default();
        let [left, right] = [(); 2].map(|_| f.instance(Terminal));
        f.layout = Some(sized(
            SplitDirection::Horizontal,
            [3.0, 2.0],
            [PaneNode::leaf(left), PaneNode::leaf(right)],
        ));

        let page = f.open(Editor, ResourceOrigin::Pane(left));
        assert_eq!(f.root().collect_instances(), [left, right, page]);
        assert_eq!(f.group(page), [page]);
        let PaneNode::Split { sizes, .. } = f.root() else {
            panic!("a row of columns");
        };
        let total: f32 = sizes.iter().sum();
        assert!((sizes[0] / total - 0.4).abs() < 1e-4);
        assert!((sizes[1] / total - 4.0 / 15.0).abs() < 1e-4);
        assert!((sizes[2] / total - 1.0 / 3.0).abs() < 1e-4);
    }

    #[test]
    fn a_new_column_fits_at_the_eighty_column_floor() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open_in(Some(240.0), Editor, ResourceOrigin::Pane(left));
        assert_eq!(f.root().collect_instances(), [left, right, page]);
        assert_eq!(f.group(page), [page]);
        assert_eq!(f.columns(), 3);
    }

    #[test]
    fn chrome_opens_use_the_pages_group_regardless_of_kind_or_nearby_pane() {
        let (mut f, left) = Fixture::with(Browser);
        let terminal = f.split(left, SplitDirection::Horizontal, Terminal);
        let right = f.split(terminal, SplitDirection::Horizontal, Diff);
        let page = f.open(Browser, ResourceOrigin::Chrome { near: Some(left) });
        assert_eq!(f.group(page), [right, page]);
        assert_eq!(f.group(left), [left]);
    }

    #[test]
    fn the_first_chrome_page_opens_at_the_right_edge() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open(Editor, ResourceOrigin::Chrome { near: Some(left) });
        assert_eq!(f.root().collect_instances(), [left, right, page]);
    }

    #[test]
    fn a_page_whose_opener_closed_can_join_the_pages_group() {
        let (mut f, terminal) = Fixture::with(Terminal);
        let browser = f.split(terminal, SplitDirection::Horizontal, Browser);
        let page = f.open(Editor, ResourceOrigin::Pane(Uuid::new_v4()));
        assert_eq!(f.group(page), [browser, page]);
    }

    #[test]
    fn a_first_page_whose_opener_closed_makes_a_column_at_the_right_edge() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open(Editor, ResourceOrigin::Pane(Uuid::new_v4()));
        assert_eq!(f.root().collect_instances(), [left, right, page]);
    }

    #[test]
    fn an_empty_layout_takes_the_page_as_its_only_pane() {
        let mut f = Fixture::default();
        let page = f.open(Editor, ResourceOrigin::Pane(Uuid::new_v4()));
        assert_eq!(f.root().collect_instances(), [page]);
    }

    #[test]
    fn a_first_link_in_a_150_column_window_splits_beside_the_agent() {
        let (mut f, agent) = Fixture::with(Terminal);
        let page = f.open_in(Some(150.0), Browser, ResourceOrigin::Pane(agent));
        assert_eq!(f.group(agent), [agent]);
        assert_eq!(f.group(page), [page]);
        assert_eq!(f.root().collect_instances(), [agent, page]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn a_second_link_in_a_narrow_window_reuses_the_first_links_pane() {
        let (mut f, agent) = Fixture::with(Terminal);
        let first = f.open_in(Some(150.0), Browser, ResourceOrigin::Pane(agent));
        let second = f.open_in(Some(150.0), Browser, ResourceOrigin::Pane(agent));
        assert_eq!(f.group(second), [first, second]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn a_first_link_in_a_230_column_two_agent_window_tabs_with_its_neighbor() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open_in(Some(230.0), Browser, ResourceOrigin::Pane(left));
        assert_eq!(f.group(page), [right, page]);
        assert_eq!(f.group(left), [left]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn the_rightmost_opener_uses_the_left_neighbor_when_a_column_wont_fit() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open_in(Some(230.0), Browser, ResourceOrigin::Pane(right));
        assert_eq!(f.group(page), [left, page]);
        assert_eq!(f.group(right), [right]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn narrow_fallback_uses_the_longest_shared_edge_then_reading_order() {
        for (heights, prefer_bottom) in [([1.0, 3.0], true), ([1.0, 1.0], false)] {
            let mut f = Fixture::default();
            let [left, top, bottom] = [(); 3].map(|_| f.instance(Terminal));
            f.layout = Some(sized(
                SplitDirection::Horizontal,
                [1.0, 1.0],
                [
                    PaneNode::leaf(left),
                    sized(
                        SplitDirection::Vertical,
                        heights,
                        [PaneNode::leaf(top), PaneNode::leaf(bottom)],
                    ),
                ],
            ));
            let page = f.open_in(Some(230.0), Editor, ResourceOrigin::Pane(left));
            let neighbor = if prefer_bottom { bottom } else { top };
            assert_eq!(f.group(page), [neighbor, page]);
            assert_eq!(leaf_rects(f.root()).len(), 3);
        }
    }

    #[test]
    fn a_narrow_panel_open_splits_beside_its_anchor_even_with_a_neighbor() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open_in(
            Some(230.0),
            Editor,
            ResourceOrigin::Chrome { near: Some(left) },
        );
        assert_eq!(f.root().collect_instances(), [left, page, right]);
        assert_eq!(f.group(page), [page]);
        assert_eq!(f.columns(), 3);
    }

    #[test]
    fn first_narrow_opens_without_a_valid_anchor_split_beside_the_first_pane() {
        let missing = Uuid::new_v4();
        for origin in [
            ResourceOrigin::Pane(missing),
            ResourceOrigin::Chrome {
                near: Some(missing),
            },
            ResourceOrigin::Chrome { near: None },
        ] {
            let (mut f, left) = Fixture::with(Terminal);
            let right = f.split(left, SplitDirection::Horizontal, Terminal);
            let page = f.open_in(Some(230.0), Editor, origin);
            assert_eq!(f.root().collect_instances(), [left, page, right]);
            assert_eq!(f.group(page), [page]);
            assert_eq!(f.columns(), 3);
        }
    }

    #[test]
    fn widening_to_250_columns_gives_new_pages_a_column_beside_a_mixed_group() {
        let (mut f, agent) = Fixture::with(Terminal);
        let old_page = f.tab(agent, Browser);
        assert!(set_active_tab(&mut f.layout, agent));
        let page = f.open_in(Some(250.0), Editor, ResourceOrigin::Pane(agent));
        assert_eq!(f.group(agent), [agent, old_page]);
        assert_eq!(f.group(page), [page]);
        assert_eq!(f.columns(), 2);

        let next = f.open_in(Some(250.0), Diff, ResourceOrigin::Pane(agent));
        assert_eq!(f.group(next), [page, next]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn unknown_width_uses_the_same_neighbor_as_a_known_narrow_window() {
        let (mut f, left) = Fixture::with(Terminal);
        let right = f.split(left, SplitDirection::Horizontal, Terminal);
        let page = f.open_in(None, Editor, ResourceOrigin::Pane(left));
        assert_eq!(f.group(page), [right, page]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn a_pages_only_group_is_reused_without_measuring_the_width() {
        let (mut f, agent) = Fixture::with(Terminal);
        let first = f.split(agent, SplitDirection::Horizontal, Browser);
        let page = f.instance(Editor);
        let kinds = &f.kinds;
        assert!(place_resource(
            &mut f.layout,
            page,
            Editor,
            ResourceOrigin::Pane(agent),
            |_| panic!("a pages-only group needs no width check"),
            |id| kinds.get(&id).copied(),
        ));
        assert_eq!(f.group(page), [first, page]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn the_opener_alone_in_its_row_splits_inside_that_row() {
        let (mut f, top) = Fixture::with(Terminal);
        let bottom = f.split(top, SplitDirection::Vertical, Terminal);
        let top_right = f.split(top, SplitDirection::Horizontal, Terminal);

        let first = f.open_in(Some(230.0), Browser, ResourceOrigin::Pane(bottom));
        let next = f.open_in(Some(230.0), Editor, ResourceOrigin::Pane(bottom));
        let PaneNode::Split { children, .. } = f.root() else {
            panic!("expected two rows");
        };
        assert_eq!(children[0].collect_instances(), [top, top_right]);
        assert_eq!(children[1].collect_instances(), [bottom, first, next]);
        assert_eq!(f.group(next), [first, next]);
        assert_eq!(leaf_rects(f.root()).len(), 4);
    }

    #[test]
    fn a_narrow_link_never_tabs_over_its_opener_inside_a_mixed_group() {
        let (mut f, left) = Fixture::with(Terminal);
        let agent = f.split(left, SplitDirection::Horizontal, Terminal);
        let old_page = f.tab(agent, Browser);
        assert!(set_active_tab(&mut f.layout, agent));

        let page = f.open_in(Some(230.0), Browser, ResourceOrigin::Pane(agent));
        assert_eq!(f.group(agent), [agent, old_page]);
        assert_eq!(f.group(page), [left, page]);
        assert_eq!(f.columns(), 2);
    }

    #[test]
    fn narrow_panel_and_missing_opener_use_masters_same_kind_match() {
        let missing = Uuid::new_v4();
        for is_panel in [true, false] {
            let (mut f, left) = Fixture::with(Terminal);
            let left_editor = f.tab(left, Editor);
            let divider = f.split(left, SplitDirection::Horizontal, Terminal);
            let right = f.split(divider, SplitDirection::Horizontal, Terminal);
            let right_editor = f.tab(right, Editor);
            let edge = f.split(right, SplitDirection::Horizontal, Terminal);
            f.tab(edge, Browser);

            let (origin, agent, editor) = if is_panel {
                (
                    ResourceOrigin::Chrome { near: Some(right) },
                    right,
                    right_editor,
                )
            } else {
                (ResourceOrigin::Pane(missing), left, left_editor)
            };
            let file = f.open_in(Some(230.0), Editor, origin);
            assert_eq!(f.group(file), [agent, editor, file]);
            assert_eq!(f.columns(), 4);
        }
    }

    #[test]
    fn preview_prefers_a_pages_only_side_neighbor_even_with_a_mixed_right_neighbor() {
        let (mut f, left) = Fixture::with(Browser);
        let editor = f.split(left, SplitDirection::Horizontal, Editor);
        let session = f.split(editor, SplitDirection::Horizontal, Terminal);
        f.tab(session, Browser);
        let distant_page = f.split(session, SplitDirection::Horizontal, Browser);

        let first = f.open_in(Some(230.0), Browser, ResourceOrigin::Preview(editor));
        let next_editor = f.tab(editor, Editor);
        let next = f.open_in(Some(230.0), Browser, ResourceOrigin::Preview(next_editor));
        assert_eq!(f.group(next), [left, first, next]);
        assert_eq!(f.group(distant_page), [distant_page]);
        assert_eq!(f.group(editor), [editor, next_editor]);
        assert_eq!(f.columns(), 4);
    }

    #[test]
    fn a_preview_without_a_pages_only_side_neighbor_uses_another_pages_group() {
        let (mut f, page) = Fixture::with(Browser);
        let session = f.split(page, SplitDirection::Horizontal, Terminal);
        let editor = f.split(session, SplitDirection::Horizontal, Editor);
        let preview = f.open_in(Some(230.0), Browser, ResourceOrigin::Preview(editor));
        assert_eq!(f.group(preview), [page, preview]);
        assert_eq!(f.group(editor), [editor]);
        assert_eq!(f.columns(), 3);
    }

    #[test]
    fn reopening_a_preview_moves_only_that_tab_out_of_its_source_group() {
        for has_neighbor in [true, false] {
            let (mut f, source) = Fixture::with(Editor);
            let other = f.tab(source, Editor);
            let preview = f.tab(source, Browser);
            let neighbor =
                has_neighbor.then(|| f.split(source, SplitDirection::Horizontal, Browser));

            let kinds = &f.kinds;
            assert!(place_resource(
                &mut f.layout,
                preview,
                Browser,
                ResourceOrigin::Preview(source),
                |_| false,
                |id| kinds.get(&id).copied(),
            ));

            assert_eq!(f.group(source), [source, other]);
            let expected: Vec<_> = neighbor.into_iter().chain([preview]).collect();
            assert_eq!(f.group(preview), expected);
            assert_eq!(f.columns(), 2);
            let leaves = leaf_rects(f.root());
            assert_eq!(leaves[0].1.active_instance(), source);
            assert_eq!(leaves[1].1.active_instance(), preview);
        }
    }

    #[test]
    fn repeated_previews_without_another_pages_group_use_masters_neighbor_below_the_floor() {
        for cols in [Some(230.0), None] {
            let (mut f, agent) = Fixture::with(Terminal);
            let editor = f.split(agent, SplitDirection::Horizontal, Editor);
            let first = f.open_in(cols, Browser, ResourceOrigin::Preview(editor));
            assert_eq!(f.group(first), [agent, first]);

            let next_editor = f.tab(editor, Editor);
            let next = f.open_in(cols, Browser, ResourceOrigin::Preview(next_editor));
            assert_eq!(f.group(next), [agent, first, next]);
            assert_eq!(f.group(editor), [editor, next_editor]);
            assert_eq!(f.columns(), 2);
        }
    }

    #[test]
    fn a_preview_with_room_splits_the_sources_pane_then_reuses_the_preview_group() {
        let (mut f, agent) = Fixture::with(Terminal);
        let editor = f.split(agent, SplitDirection::Horizontal, Editor);
        let bottom = f.split(editor, SplitDirection::Vertical, Terminal);
        let session = f.tab(editor, Terminal);
        let first = f.open_in(Some(320.0), Browser, ResourceOrigin::Preview(editor));
        let next_editor = f.tab(editor, Editor);
        let next = f.open_in(Some(320.0), Browser, ResourceOrigin::Preview(next_editor));

        assert_eq!(f.group(next), [first, next]);
        assert_eq!(f.group(editor), [editor, session, next_editor]);
        assert_eq!(
            f.root().collect_instances(),
            [agent, editor, session, next_editor, first, next, bottom]
        );
        assert_eq!(f.columns(), 2);
        let leaves = leaf_rects(f.root());
        assert!(
            leaves
                .iter()
                .any(|(_, leaf)| leaf.active_instance() == next_editor)
        );
    }
}
