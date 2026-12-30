//! Untangling, after `optimize`: a route that had to go round routes laid
//! before it — a detour or extra vias where a direct path would fit if
//! those weren't there — is taken out together with the routes in that
//! direct path's way, routed first, and the others routed again after
//! it. `optimize` can't do this: it reroutes one route at a time against
//! all the others as they stand, so two routes that block each other's
//! best path stay as they were laid.

use tessera_detail::RoutedPath;
use tessera_model::{Board, Connection, LayerId};

use super::{board_pair_follower, route_and_commit, route_metrics, Ids, MIN_LENGTH_SAVING_NM};
use crate::ripup::{self, OwnRoute};

/// A route is looked at when it has a via, or is longer than the
/// octilinear distance between its ends by this share plus
/// [`SLACK_NM`] — anything closer to its ideal has nothing to gain.
const SLACK_PERCENT: i64 = 15;
const SLACK_NM: i64 = 1_000_000;
/// The least share of its length a direct path must save to be worth
/// ripping up the routes in its way (with as many vias).
const MIN_SAVING_PERCENT: i64 = 10;

/// Returns how many untanglings were kept. Each is kept only if every
/// route of the group still routes and the group as a whole has fewer
/// vias, or as many and is shorter by [`MIN_LENGTH_SAVING_NM`]; otherwise
/// the board is put back as it was.
pub(super) fn untangle(
    board: &mut Board,
    connections: &[Connection],
    routes: &mut [Option<OwnRoute>],
    ids: &mut Ids,
    full_span: (LayerId, LayerId),
    paired: &[tessera_model::NetId],
) -> usize {
    let fixed: Vec<bool> = connections
        .iter()
        .map(|c| board_pair_follower(board, connections, c.net) || paired.contains(&c.net))
        .collect();
    // this run's routes are all the copper untangling moves, so the board
    // without them stays the same throughout
    let mut ghost_board = board.clone();
    for route in routes.iter().flatten() {
        ripup::remove(&mut ghost_board, route);
    }
    let mut kept = 0;
    for i in 0..connections.len() {
        if fixed[i] {
            continue;
        }
        let Some(route) = &routes[i] else {
            continue;
        };
        let connection = &connections[i];
        let (vias, length) = route_metrics(board, route);
        let ideal = octilinear_nm(connection);
        if vias == 0 && length * 100 <= ideal * (100 + SLACK_PERCENT) + SLACK_NM * 100 {
            continue;
        }
        // the path it would take if no route of this run were there — not
        // steered round them (as rip-up's ghost of a failed link is): what
        // matters is how good the direct path is, and a steered one hops
        // layers to dodge routes and comes out worse than what is there
        let Some(ghost) = tessera_detail::route_connection(&ghost_board, connection, &[]) else {
            continue;
        };
        let (ghost_vias, ghost_length) = path_metrics(&ghost);
        let saving = MIN_LENGTH_SAVING_NM.max(length * MIN_SAVING_PERCENT / 100);
        if !(ghost_vias < vias || (ghost_vias == vias && ghost_length + saving <= length)) {
            continue;
        }
        let mut group = ripup::blockers(board, connections, routes, &ghost, connection.net);
        group.retain(|&b| b != i);
        if group.is_empty() || group.len() > ripup::MAX_BLOCKERS || group.iter().any(|&b| fixed[b])
        {
            continue;
        }
        // the blockers in their order, else the other way round (the one
        // nearest the end of the direct path often has to go first)
        let forward: Vec<usize> = std::iter::once(i).chain(group.iter().copied()).collect();
        let backward: Vec<usize> = std::iter::once(i)
            .chain(group.iter().rev().copied())
            .collect();
        if reroute_group(board, connections, routes, ids, full_span, &forward)
            || (group.len() > 1
                && reroute_group(board, connections, routes, ids, full_span, &backward))
        {
            kept += 1;
        }
    }
    kept
}

/// Takes the routes of `group` out and routes them again in that order;
/// keeps the result (returning true) if all route and the group got
/// better, else puts everything back.
fn reroute_group(
    board: &mut Board,
    connections: &[Connection],
    routes: &mut [Option<OwnRoute>],
    ids: &mut Ids,
    full_span: (LayerId, LayerId),
    group: &[usize],
) -> bool {
    let metrics = |board: &Board, routes: &[Option<OwnRoute>]| {
        group.iter().fold((0, 0), |(v, l), &k| {
            let (rv, rl) = routes[k]
                .as_ref()
                .map_or((0, 0), |r| route_metrics(board, r));
            (v + rv, l + rl)
        })
    };
    let (vias_before, length_before) = metrics(board, routes);
    let snapshot = (board.clone(), routes.to_vec(), ids.clone());
    for &k in group {
        if let Some(route) = routes[k].take() {
            ripup::remove(board, &route);
        }
    }
    let mut all = true;
    for &k in group {
        routes[k] = route_and_commit(board, &connections[k], &[], ids, full_span);
        if routes[k].is_none() {
            all = false;
            break;
        }
    }
    if all {
        let (vias, length) = metrics(board, routes);
        if vias < vias_before
            || (vias == vias_before && length + MIN_LENGTH_SAVING_NM <= length_before)
        {
            return true;
        }
    }
    let (old_board, old_routes, old_ids) = snapshot;
    *board = old_board;
    routes.clone_from_slice(&old_routes);
    *ids = old_ids;
    false
}

fn path_metrics(path: &RoutedPath) -> (usize, i64) {
    (
        path.vias.len(),
        path.segments.iter().map(|(s, _)| s.length_nm()).sum(),
    )
}

/// The shortest octilinear length between the ends of `connection`.
fn octilinear_nm(connection: &Connection) -> i64 {
    let dx = (connection.from.position.x - connection.to.position.x).abs();
    let dy = (connection.from.position.y - connection.to.position.y).abs();
    let (long, short) = (dx.max(dy), dx.min(dy));
    long + short * 41_421 / 100_000
}
