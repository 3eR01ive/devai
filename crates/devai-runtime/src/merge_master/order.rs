//! Queue ordering (REQ-MM-01): the dependency graph first, acceptance time as
//! the ONLY tie-break. Two reads give the same rows in the same order — no
//! clock, no randomness, no hand configuration.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use devai_core::types::Id;

/// One accepted branch waiting in the queue.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub task_id: Id,
    pub name: String,
    pub branch: String,
    pub accepted_at: DateTime<Utc>,
}

/// One ordered row: the candidate and the dependencies that keep it waiting.
#[derive(Debug, Clone)]
pub struct OrderedRow {
    pub candidate: Candidate,
    /// Dependencies NOT satisfied by already-merged work — named, so the row
    /// can say what it waits for instead of an anonymous hold. A dependency
    /// inside the queue that itself waits is named too: waiting is
    /// TRANSITIVE (a branch is not placed before the branch it builds on).
    pub wait_on: Vec<Id>,
}

/// A dependency edge among the queue: `task` needs `needs`.
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub task: Id,
    pub needs: Id,
}

#[derive(Debug, Clone)]
pub struct Cycle {
    pub tasks: Vec<Id>,
}

/// Kahn's algorithm over a deterministic ready set: a `BTreeSet` keyed by
/// (acceptance time, id) hands out the next row in O(log n), so the whole pass
/// is O((V + E) log V) instead of rescanning every candidate per step.
///
/// A dependency inside the queue orders rows; a dependency OUTSIDE it marks
/// the row waiting. The wait is then propagated forward in the produced order.
/// When no row can be picked while rows remain, the remaining vertices form a
/// cycle — returned with their ids, never silently reordered.
pub fn order(candidates: &[Candidate], edges: &[Edge]) -> Result<Vec<OrderedRow>, Cycle> {
    let by_id: BTreeMap<Id, &Candidate> = candidates.iter().map(|c| (c.task_id, c)).collect();
    let mut preds: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut succs: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut external: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    for id in by_id.keys() {
        preds.insert(*id, Vec::new());
        succs.insert(*id, Vec::new());
        external.insert(*id, Vec::new());
    }
    for edge in edges {
        if by_id.contains_key(&edge.needs) {
            preds.entry(edge.task).or_default().push(edge.needs);
            succs.entry(edge.needs).or_default().push(edge.task);
        } else if by_id.contains_key(&edge.task) {
            external.entry(edge.task).or_default().push(edge.needs);
        }
    }
    let ordered_ids = topological(candidates, &preds, &succs)?;
    Ok(with_waiting(candidates, &ordered_ids, &preds, &external))
}

/// The graph order itself: only the vertices, or the cycle that blocks them.
fn topological(
    candidates: &[Candidate],
    preds: &BTreeMap<Id, Vec<Id>>,
    succs: &BTreeMap<Id, Vec<Id>>,
) -> Result<Vec<Id>, Cycle> {
    let mut pending: BTreeMap<Id, usize> = candidates
        .iter()
        .map(|c| (c.task_id, preds[&c.task_id].len()))
        .collect();
    let accepted: BTreeMap<Id, DateTime<Utc>> = candidates
        .iter()
        .map(|c| (c.task_id, c.accepted_at))
        .collect();
    let mut ready = ready_set(candidates, &pending);
    let mut out = Vec::with_capacity(candidates.len());
    while let Some((_, _, id)) = ready.pop_first() {
        out.push(id);
        release(&succs[&id], &mut pending, &accepted, &mut ready);
    }
    if out.len() == candidates.len() {
        return Ok(out);
    }
    Err(Cycle {
        tasks: candidates
            .iter()
            .filter(|c| !out.contains(&c.task_id))
            .map(|c| c.task_id)
            .collect(),
    })
}

/// The rows with no predecessor left, in the ONLY tie-break order.
fn ready_set(
    candidates: &[Candidate],
    pending: &BTreeMap<Id, usize>,
) -> BTreeSet<(DateTime<Utc>, String, Id)> {
    candidates
        .iter()
        .filter(|c| pending[&c.task_id] == 0)
        .map(|c| (c.accepted_at, c.task_id.to_string(), c.task_id))
        .collect()
}

/// One vertex is done: its successors lose an edge, and the ones that lose the
/// last one become ready — the map lookup is total (both ends are candidates),
/// so no clock and no fallback order ever enters the queue.
fn release(
    successors: &[Id],
    pending: &mut BTreeMap<Id, usize>,
    accepted: &BTreeMap<Id, DateTime<Utc>>,
    ready: &mut BTreeSet<(DateTime<Utc>, String, Id)>,
) {
    for next in successors {
        if let Some(count) = pending.get_mut(next) {
            *count -= 1;
            if *count == 0 {
                ready.insert((accepted[next], next.to_string(), *next));
            }
        }
    }
}

/// Attach the named waits to the graph order. A row waits on its unmet
/// external dependencies PLUS any predecessor that itself waits — the closure
/// is computed in one forward pass, not by rescanning the graph per row.
fn with_waiting(
    candidates: &[Candidate],
    ordered_ids: &[Id],
    preds: &BTreeMap<Id, Vec<Id>>,
    external: &BTreeMap<Id, Vec<Id>>,
) -> Vec<OrderedRow> {
    let by_id: BTreeMap<Id, &Candidate> = candidates.iter().map(|c| (c.task_id, c)).collect();
    let mut waits: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut out = Vec::with_capacity(ordered_ids.len());
    for id in ordered_ids {
        let mut wait_on: Vec<Id> = external.get(id).cloned().unwrap_or_default();
        for pred in preds.get(id).into_iter().flatten() {
            if waits.get(pred).is_some_and(|w| !w.is_empty()) && !wait_on.contains(pred) {
                wait_on.push(*pred);
            }
        }
        wait_on.sort_by_key(|w| w.to_string());
        wait_on.dedup();
        waits.insert(*id, wait_on.clone());
        out.push(OrderedRow {
            candidate: (*by_id[id]).clone(),
            wait_on,
        });
    }
    out
}
