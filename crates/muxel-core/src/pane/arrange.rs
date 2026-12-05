use super::{EDGE_EPSILON, LeafData, PaneNode, SplitDirection, leaf_rects};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// The kind of an open tab. A session may carry its opener's instance ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrangeTab {
    Session(Option<Uuid>),
    Page,
}

/// Group the existing tabs into sessions on the left and pages on the right.
/// Tabs without a classification go with sessions. Returns `None` when the
/// layout already matches the arrangement. Use drawn left and top edges
/// keyed by pane ID when the caller measured every pane.
pub fn arrange_project_layout(
    root: &PaneNode,
    focused: Option<Uuid>,
    kinds: &HashMap<Uuid, ArrangeTab>,
    positions: Option<&HashMap<Uuid, (f32, f32)>>,
) -> Option<PaneNode> {
    let mut leaves = leaf_rects(root);
    let positions = positions.filter(|positions| {
        positions.len() == leaves.len()
            && leaves
                .iter()
                .all(|(_, leaf)| positions.contains_key(&leaf.pane_id))
    });
    for (rect, leaf) in &mut leaves {
        if let Some(positions) = positions {
            (rect.x, rect.y) = positions[&leaf.pane_id];
        } else {
            // Summing saved split fractions can add a rounding step.
            rect.x = (rect.x / EDGE_EPSILON).round();
        }
    }
    leaves.sort_by(|(a, _), (b, _)| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    let mut reserved_panes: HashSet<_> = leaves.iter().map(|(_, leaf)| leaf.pane_id).collect();
    let mut columns: [Column; 2] = Default::default();
    for (_, leaf) in leaves {
        let mut contributions = [None, None];
        for (index, &tab) in leaf.tabs.iter().enumerate() {
            let column = match kinds.get(&tab) {
                Some(ArrangeTab::Page) => 1,
                _ => 0,
            };
            columns[column].tabs.push(tab);
            let source = contributions[column].get_or_insert(Source {
                pane_id: leaf.pane_id,
                count: 0,
                front: tab,
            });
            source.count += 1;
            if index == leaf.active {
                source.front = tab;
            }
        }
        for (column, source) in columns.iter_mut().zip(contributions) {
            column.sources.extend(source);
        }
    }

    let mut used_panes = HashSet::new();
    let mut children: Vec<_> = columns
        .into_iter()
        .filter_map(|column| column.into_leaf(focused, &mut used_panes, &mut reserved_panes))
        .collect();
    let sizes = match children.len() {
        0 => return None,
        1 => {
            let leaf = children.pop()?;
            return (root != &leaf).then_some(leaf);
        }
        _ => vec![1.0, 1.0],
    };
    if let PaneNode::Split {
        direction: SplitDirection::Horizontal,
        sizes: old_sizes,
        children: old_children,
    } = root
        && old_children == &children
        && equal_proportions(old_sizes)
    {
        return None;
    }
    Some(PaneNode::Split {
        direction: SplitDirection::Horizontal,
        sizes,
        children,
    })
}

fn equal_proportions(sizes: &[f32]) -> bool {
    let total: f32 = sizes.iter().sum();
    sizes.len() == 2
        && total > 0.0
        && sizes
            .iter()
            .all(|size| (size / total - 0.5).abs() <= f32::EPSILON)
}

#[derive(Default)]
struct Column {
    tabs: Vec<Uuid>,
    sources: Vec<Source>,
}

struct Source {
    pane_id: Uuid,
    count: usize,
    front: Uuid,
}

impl Column {
    fn into_leaf(
        self,
        focused: Option<Uuid>,
        used_panes: &mut HashSet<Uuid>,
        reserved_panes: &mut HashSet<Uuid>,
    ) -> Option<PaneNode> {
        // The source with the most contributing tabs wins. Ties go to the
        // first source in reading order.
        let by_contribution = |(index, source): &(usize, &Source)| (source.count, Reverse(*index));
        let front = self
            .sources
            .iter()
            .enumerate()
            .max_by_key(by_contribution)?
            .1
            .front;
        let active = focused
            .and_then(|focused| self.tabs.iter().position(|&tab| tab == focused))
            .or_else(|| self.tabs.iter().position(|&tab| tab == front))
            .unwrap_or(0);
        // A source can contribute to both columns, but only one keeps
        // its pane identity. Arrangement starts a new split history.
        let pane_id = self
            .sources
            .iter()
            .enumerate()
            .filter(|(_, source)| !used_panes.contains(&source.pane_id))
            .max_by_key(by_contribution)
            .map_or_else(
                || {
                    let mut candidate = self.tabs[0];
                    while !reserved_panes.insert(candidate) {
                        candidate = Uuid::from_u128(candidate.as_u128().wrapping_add(1));
                    }
                    candidate
                },
                |(_, source)| source.pane_id,
            );
        used_panes.insert(pane_id);
        Some(PaneNode::Leaf(LeafData {
            pane_id,
            tabs: self.tabs,
            active,
            split_from: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ArrangeTab, HashMap, LeafData, PaneNode, SplitDirection, Uuid, arrange_project_layout,
        leaf_rects,
    };

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn group(tabs: &[u128], active: usize) -> PaneNode {
        PaneNode::Leaf(LeafData {
            pane_id: id(tabs[0] + 100),
            tabs: tabs.iter().copied().map(id).collect(),
            active,
            split_from: None,
        })
    }

    fn split(direction: SplitDirection, children: Vec<PaneNode>) -> PaneNode {
        PaneNode::Split {
            direction,
            sizes: vec![1.0; children.len()],
            children,
        }
    }

    #[test]
    fn mixed_groups_arrange_every_tab_once_and_keep_focus_and_front_tabs() {
        let root = split(
            SplitDirection::Vertical,
            vec![
                group(&[1, 5], 1),
                split(
                    SplitDirection::Horizontal,
                    vec![group(&[2, 6, 7], 2), group(&[3, 4, 8], 1)],
                ),
            ],
        );
        let kinds = HashMap::from([
            (id(1), ArrangeTab::Session(None)),
            (id(2), ArrangeTab::Session(Some(id(1)))),
            (id(3), ArrangeTab::Session(None)),
            (id(5), ArrangeTab::Page),
            (id(6), ArrangeTab::Page),
            (id(7), ArrangeTab::Page),
            (id(8), ArrangeTab::Page),
        ]);
        let actual = arrange_project_layout(&root, Some(id(2)), &kinds, None).unwrap();
        assert_eq!(
            actual,
            split(
                SplitDirection::Horizontal,
                vec![group(&[1, 2, 3, 4], 1), group(&[5, 6, 7, 8], 2)],
            )
        );
    }

    #[test]
    fn one_kind_uses_one_group_in_reading_order_and_keeps_its_first_sources_front() {
        let root = split(
            SplitDirection::Vertical,
            vec![
                split(
                    SplitDirection::Horizontal,
                    vec![group(&[1, 2], 1), group(&[5], 0)],
                ),
                split(
                    SplitDirection::Horizontal,
                    vec![group(&[3, 4], 0), group(&[6], 0)],
                ),
            ],
        );
        let kinds = (1..=6).map(|tab| (id(tab), ArrangeTab::Page)).collect();
        assert_eq!(
            arrange_project_layout(&root, None, &kinds, None),
            Some(group(&[1, 2, 3, 4, 5, 6], 1))
        );
    }

    #[test]
    fn aligning_left_edges_ignores_rounding_noise_in_split_fractions() {
        let row = |sizes, tabs: &[u128]| PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes,
            children: tabs.iter().map(|&tab| group(&[tab], 0)).collect(),
        };
        let root = split(
            SplitDirection::Vertical,
            vec![
                row(vec![1.0, 4.0, 1.0], &[1, 2, 3]),
                row(vec![5.0, 1.0], &[4, 5]),
            ],
        );
        // The top right edge is 1/6 + 4/6, one f32 step above 5/6.
        assert_eq!(
            arrange_project_layout(&root, None, &HashMap::new(), None),
            Some(group(&[1, 4, 2, 3, 5], 0))
        );
    }

    #[test]
    fn equivalent_pixel_widths_are_already_arranged() {
        let root = PaneNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![400.0, 400.0],
            children: vec![group(&[1, 2], 1), group(&[3], 0)],
        };
        let kinds = HashMap::from([(id(3), ArrangeTab::Page)]);
        assert_eq!(
            arrange_project_layout(&root, Some(id(2)), &kinds, None),
            None
        );
    }

    #[test]
    fn splitting_a_mixed_group_assigns_distinct_deterministic_pane_ids() {
        let root = PaneNode::Leaf(LeafData {
            pane_id: id(2),
            tabs: vec![id(1), id(2)],
            active: 0,
            split_from: Some(id(99)),
        });
        let kinds = HashMap::from([(id(2), ArrangeTab::Page)]);
        let arranged = arrange_project_layout(&root, None, &kinds, None).unwrap();
        let pane_ids: Vec<_> = leaf_rects(&arranged)
            .into_iter()
            .map(|(_, leaf)| (leaf.pane_id, leaf.split_from))
            .collect();
        assert_eq!(pane_ids, [(id(2), None), (id(3), None)]);
    }
}
