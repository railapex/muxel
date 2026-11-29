//! The grid each pane gives its terminal, measured where the pane is laid out.
//!
//! A terminal's PTY opens before its view exists, and the view isn't painted
//! until the program has drawn something visible: until then the pane shows
//! "Starting terminal…". A shell's first prompt is therefore drawn at whatever
//! size the PTY opened with. A prompt drawn at any other width than its pane's
//! is reflowed by the later resize, and PowerShell's line editor then draws the
//! first command over it. So a launch opens its PTY at the size measured here,
//! waiting at most one frame for its pane to be laid out.

use gpui::{App, IntoElement, Pixels, SharedString, Styled, Window, WindowId, canvas, px};
use muxel_core::geometry::proportional_sizes;
use muxel_core::placement::PAGE_SPLIT_FLOOR_COLUMNS;
use muxel_core::{PaneNode, SplitDirection};
use muxel_terminal::{PaneGridMetrics, TerminalSession};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// The longest a launch waits for its project's next layout. A shown project
/// is laid out in its window's next frame, so this only bounds a window that
/// draws nothing (one started hidden, say); the launch then opens at its best
/// earlier guess, as it always did.
pub(super) const PANE_LAYOUT_WAIT: Duration = Duration::from_millis(250);

/// Shared with the measuring elements, which run while a window draws.
pub(super) type SharedPaneGrids = Rc<RefCell<PaneGrids>>;

/// A new sample for each pane-area draw. The pane bodies set it when measured.
pub(super) type LayoutGridSample = Rc<Cell<Option<(Uuid, PaneGridMetrics)>>>;

/// The padding outside the card, per side. The card adds a one-pixel border.
pub(super) const PANE_CARD_PADDING: Pixels = px(3.0);

#[derive(Default)]
pub(super) struct PaneGrids {
    /// The grid each tab's pane gave its terminal at the pane's latest layout.
    grids: HashMap<Uuid, (u16, u16)>,
    /// The most recent pane-area draw in each window, for one project and a
    /// pane which measured its grid there.
    layouts: HashMap<WindowId, DrawnPageLayout>,
    /// Launches waiting for their project's next layout, by project. Dropping
    /// a sender wakes its launch.
    waiting: HashMap<Uuid, Vec<async_channel::Sender<()>>>,
}

impl PaneGrids {
    /// The grid `iid`'s pane gave its terminal when it was last laid out.
    pub(super) fn grid(&self, iid: Uuid) -> Option<(u16, u16)> {
        self.grids.get(&iid).copied()
    }

    pub(super) fn forget_layout(&mut self, window: WindowId) {
        self.layouts.remove(&window);
    }

    pub(super) fn clear_layouts(&mut self) {
        self.layouts.clear();
    }

    /// The latest pane-area draw in a project window, if it drew `pid`.
    pub(super) fn layout(
        &self,
        pid: Uuid,
        window: WindowId,
    ) -> Option<(PageLayout, &PageLayoutInputs)> {
        let drawn = self.layouts.get(&window)?;
        (drawn.project == pid).then_some((drawn.layout, &drawn.inputs))
    }

    /// The latest pane-area draw in the main window, whichever project it
    /// drew: that window's pane area is as wide for every project it shows.
    pub(super) fn main_layout(&self, window: WindowId) -> Option<(PageLayout, &PageLayoutInputs)> {
        let drawn = self.layouts.get(&window)?;
        Some((drawn.layout, &drawn.inputs))
    }

    /// Resolves once `pid`'s panes have next been laid out.
    pub(super) fn next_layout(&mut self, pid: Uuid) -> async_channel::Receiver<()> {
        let (wake, woken) = async_channel::bounded(1);
        self.waiting.entry(pid).or_default().push(wake);
        woken
    }

    /// Forget panes that no longer exist, and launches that stopped waiting: one
    /// that timed out (its window drew nothing) dropped its receiver, and its
    /// project may never draw again to clear it.
    pub(super) fn prune(&mut self, live: &HashSet<Uuid>) {
        self.grids.retain(|iid, _| live.contains(iid));
        self.layouts.retain(|_, drawn| live.contains(&drawn.pane));
        self.waiting.retain(|_, wakes| {
            wakes.retain(|wake| !wake.is_closed());
            !wakes.is_empty()
        });
    }
}

/// Measures a pane's body as it is laid out: records the grid its tabs'
/// terminals get there, and moves any of its terminals that hasn't drawn yet
/// to that size, so a pane resized while its program starts still opens at the
/// right size. Place it inside the pane body, which must be `relative`.
pub(super) fn measure_pane(
    grids: SharedPaneGrids,
    sample: LayoutGridSample,
    tabs: Vec<Uuid>,
    starting: Vec<Arc<TerminalSession>>,
    font_family: SharedString,
    font_size: f32,
) -> impl IntoElement {
    canvas(
        move |bounds, window: &mut Window, cx: &mut App| {
            let metrics = PaneGridMetrics::new(window, &font_family, font_size);
            let grid = metrics.grid(bounds.size);
            if bounds.size.width > px(0.0)
                && bounds.size.height > px(0.0)
                && let Some(&pane) = tabs.first()
            {
                sample.set(Some((pane, metrics)));
            }
            let mut state = grids.borrow_mut();
            for tab in tabs {
                state.grids.insert(tab, grid);
            }
            drop(state);
            // A drag churns the layout; the terminal element waits it out too.
            if cx.has_active_drag() {
                return;
            }
            let mut settling = false;
            for session in starting {
                settling |= session.resize(grid.0, grid.1);
            }
            if settling {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// Records the viewport width, independently of the scroll strip's width.
/// Place this after its pane bodies so their measured grid supplies the font.
pub(super) fn measure_layout(
    grids: SharedPaneGrids,
    pid: Uuid,
    sample: LayoutGridSample,
    inputs: PageLayoutInputs,
) -> impl IntoElement {
    canvas(
        move |bounds, window: &mut Window, cx: &mut App| {
            // During a splitter drag the drawn width can differ from the
            // saved panel widths. Wait for the completed drag's next frame.
            if !cx.has_active_drag()
                && let Some((pane, metrics)) = sample.take()
                && bounds.size.width > px(0.0)
            {
                let scale = window.scale_factor();
                // Match GPUI's layout border snapping, including its one-device-pixel floor.
                let border = window.pixel_snap(px(1.0)).max(px(1.0 / scale));
                let layout = PageLayout {
                    width: f32::from(bounds.size.width),
                    metrics,
                    scale,
                    frame_inset: window.pixel_snap(PANE_CARD_PADDING) + border,
                };
                grids.borrow_mut().layouts.insert(
                    window.window_handle().window_id(),
                    DrawnPageLayout {
                        project: pid,
                        pane,
                        layout,
                        inputs,
                    },
                );
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// The chrome and terminal font that determined a pane area's measured width
/// and grid. Changes here make a sample unusable before the next draw.
#[derive(PartialEq)]
pub(super) struct PageLayoutInputs {
    pub fullscreen: bool,
    pub sidebar_visible: bool,
    pub sidebar_width: Option<f32>,
    pub left_panel: Option<PageLayoutPanel>,
    pub right_panel: Option<PageLayoutPanel>,
    pub font_family: SharedString,
    pub font_size: f32,
    pub zoom: f32,
}

#[derive(PartialEq)]
pub(super) enum PageLayoutPanel {
    Files(Option<f32>),
    Memory(Option<f32>),
    Accomplishments(Option<f32>),
    Reminders(Option<f32>),
    Changes(Option<f32>),
    Tasks(Option<f32>),
}

struct DrawnPageLayout {
    project: Uuid,
    pane: Uuid,
    layout: PageLayout,
    inputs: PageLayoutInputs,
}

#[derive(Clone, Copy)]
pub(super) struct PageLayout {
    width: f32,
    metrics: PaneGridMetrics,
    scale: f32,
    frame_inset: Pixels,
}

impl PageLayout {
    pub(super) fn fits(self, layout: &PaneNode, pane_minimum: f32) -> bool {
        let mut minimums = HashMap::new();
        cache_minimum_widths(layout, pane_minimum, &mut minimums);
        self.panes_fit(layout, self.width, &minimums)
    }

    fn snap(self, width: f32) -> f32 {
        // Match GPUI's nearest device pixel, with half ties toward zero. Rounding
        // down can invent overflow even well above the column floor: at 128 DPI
        // a 680px two-pane minimum snaps to 680.25px, but floors to 679.5px.
        let pixels = width * self.scale;
        (pixels.abs() - 0.5).ceil().copysign(pixels) / self.scale
    }

    /// Project the split with the renderer's weights and clamps. Each split
    /// panel is its own Taffy root with an explicit width that snaps locally.
    fn panes_fit(
        self,
        layout: &PaneNode,
        width: f32,
        minimums: &HashMap<*const PaneNode, f32>,
    ) -> bool {
        let width = self.snap(width);
        match layout {
            PaneNode::Leaf(_) => {
                self.metrics
                    .painted_columns(px(width) - self.frame_inset * 2.0)
                    >= PAGE_SPLIT_FLOOR_COLUMNS
            }
            PaneNode::Split {
                direction: SplitDirection::Vertical,
                children,
                ..
            } => children
                .iter()
                .all(|child| self.panes_fit(child, width, minimums)),
            PaneNode::Split {
                direction: SplitDirection::Horizontal,
                sizes,
                children,
            } => {
                let child_minimums: Vec<_> = children
                    .iter()
                    .map(|child| minimums[&std::ptr::from_ref(child)])
                    .collect();
                // The strip can scroll if the minimums exceed the viewport.
                if width < child_minimums.iter().sum() {
                    return false;
                }
                let preferred: Vec<_> = (0..children.len())
                    .map(|i| sizes.get(i).copied().unwrap_or(1.0))
                    .collect();
                proportional_sizes(width, &preferred, &child_minimums)
                    .into_iter()
                    .zip(children)
                    .all(|(width, child)| self.panes_fit(child, width, minimums))
            }
        }
    }
}

/// Compute each subtree's minimum once for this projection. The tree is only
/// borrowed, so node addresses are stable until the projection finishes.
fn cache_minimum_widths(
    layout: &PaneNode,
    pane_minimum: f32,
    cached: &mut HashMap<*const PaneNode, f32>,
) -> f32 {
    let width = match layout {
        PaneNode::Leaf(_) => pane_minimum,
        PaneNode::Split {
            direction,
            children,
            ..
        } => {
            let widths = children
                .iter()
                .map(|child| cache_minimum_widths(child, pane_minimum, cached));
            match direction {
                SplitDirection::Horizontal => widths.sum(),
                SplitDirection::Vertical => widths.fold(0.0, f32::max),
            }
        }
    };
    cached.insert(std::ptr::from_ref(layout), width);
    width
}

/// Wakes the launches waiting on `pid`'s layout. Place it after the pane area
/// in the element tree: elements are measured in tree order, so every pane the
/// window shows has been measured by the time this runs.
pub(super) fn layout_done(grids: SharedPaneGrids, pid: Uuid) -> impl IntoElement {
    canvas(
        move |_, _, _| {
            grids.borrow_mut().waiting.remove(&pid);
        },
        |_, _, _, _| {},
    )
    .absolute()
}

#[cfg(test)]
mod tests {
    use super::PaneGrids;
    use std::collections::HashSet;
    use uuid::Uuid;

    #[test]
    fn pruning_forgets_gone_panes_and_launches_that_stopped_waiting() {
        let mut grids = PaneGrids::default();
        let (kept, gone) = (Uuid::new_v4(), Uuid::new_v4());
        grids.grids.insert(kept, (120, 30));
        grids.grids.insert(gone, (120, 30));
        let project = Uuid::new_v4();
        let waiting = grids.next_layout(project);
        // A launch whose window drew nothing gives up and drops its receiver.
        drop(grids.next_layout(project));
        let live = HashSet::from([kept]);

        grids.prune(&live);
        assert_eq!(grids.grid(kept), Some((120, 30)));
        assert_eq!(grids.grid(gone), None);
        assert_eq!(grids.waiting.get(&project).map(Vec::len), Some(1));

        drop(waiting);
        grids.prune(&live);
        assert!(grids.waiting.is_empty());
    }
}
