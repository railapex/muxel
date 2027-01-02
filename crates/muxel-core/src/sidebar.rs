//! A project's sidebar is a reading order, independent of the docking layout.
use crate::{Instance, InstanceKind};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Waiting(i64),
    Running(Reverse<Option<i64>>),
    Stopped(Reverse<Option<i64>>),
    Resource,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub id: Uuid,
    parent: Option<Uuid>,
    place: Place,
}

impl Entry {
    /// A newer move can't displace the first running sibling.
    pub fn advances(self, previous: Self) -> bool {
        self.parent == previous.parent
            && matches!((self.place, previous.place),
                (Place::Running(Reverse(now)), Place::Running(Reverse(then))) if now > then)
    }

    pub fn after_move(self, pane: &Instance) -> Self {
        Self::new(
            pane,
            matches!(self.place, Place::Running(_) | Place::Waiting(_)),
            self.waiting_since(),
        )
    }

    pub fn waiting_since(self) -> Option<i64> {
        match self.place {
            Place::Waiting(since) => Some(since),
            _ => None,
        }
    }

    pub fn new(pane: &Instance, running: bool, waiting_since: Option<i64>) -> Self {
        let started = pane.last_move_at.or(pane.created_at);
        let place = if pane.kind != InstanceKind::Terminal {
            Place::Resource
        } else if !running {
            let work = pane
                .activity
                .last_spoke_at()
                .max(pane.activity.work_started_at);
            Place::Stopped(Reverse(work.or(started)))
        } else if let Some(since) = waiting_since {
            Place::Waiting(since)
        } else {
            Place::Running(Reverse(started))
        };
        Self {
            id: pane.id,
            parent: pane.opened_by,
            place,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub id: Uuid,
    pub depth: usize,
    pub waiting: bool,
    pub waiting_workers: usize,
}

/// Stable ties follow the layout. Sort once, then put each row on its own
/// sibling list. A worker's place never enters the comparison of two parents.
pub fn ordered(entries: &[Entry], mut first_running: impl FnMut(Uuid)) -> Vec<Row> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|e| e.place);
    let owners: HashSet<_> = sorted
        .iter()
        .filter(|e| e.place != Place::Resource)
        .map(|e| e.id)
        .collect();
    let mut children: HashMap<Uuid, Vec<Entry>> = HashMap::new();
    let mut roots = Vec::new();
    for &entry in &sorted {
        let siblings = if entry.place != Place::Resource
            && let Some(parent) = entry.parent.filter(|p| owners.contains(p))
        {
            children.entry(parent).or_default()
        } else {
            &mut roots
        };
        if matches!(entry.place, Place::Running(_))
            && siblings
                .last()
                .is_none_or(|e| !matches!(e.place, Place::Running(_)))
        {
            first_running(entry.id);
        }
        siblings.push(entry);
    }
    let mut rows = Vec::with_capacity(entries.len());
    let mut seen = HashSet::new();
    let mut stack = Vec::new();
    // Also emit orphan cycles from an old workspace once, without recursing.
    for root in roots.into_iter().chain(sorted) {
        if rows.len() == entries.len() {
            break;
        }
        stack.push((root, 0));
        while let Some((entry, depth)) = stack.pop() {
            if !seen.insert(entry.id) {
                continue;
            }
            rows.push(Row {
                id: entry.id,
                depth,
                waiting: matches!(entry.place, Place::Waiting(_)),
                waiting_workers: 0,
            });
            if let Some(group) = children.remove(&entry.id) {
                stack.extend(group.into_iter().rev().map(|e| (e, depth + 1)));
            }
        }
    }
    // Each subtree is contiguous. Finish children before adding their totals.
    let mut totals = vec![0; rows.len() + 1];
    for row in rows.iter_mut().rev() {
        row.waiting_workers = std::mem::take(&mut totals[row.depth + 1]);
        totals[row.depth] += row.waiting_workers + usize::from(row.waiting);
    }
    rows
}
