// SPDX-License-Identifier: AGPL-3.0-or-later
//! A mob's way around solids: a search over the level's floors when its straight way is closed.
//!
//! The server has no navigation mesh (no file of the client holds the retail server's), so the
//! search walks a grid of [`CELL_M`] cells around the mob on the floors the mob may stand on: each
//! step between two cells is a [`floor_line`] (the slope, the step height, the walls at knee
//! height, the edges, and [`nw_sim_core::Ground::no_stand`]: the solids, the level designers'
//! navigation marks such as a town gate, deep water). A cell has one place per floor: a bridge
//! and the ground under it are two places. The search is A* with the straight distance as its
//! estimate, held to [`SEARCH_RADIUS_M`] around the mob and [`MAX_EXPANDED`] cells (our
//! engineering limits: a sim runs hundreds of mobs). A caller with more time for one search
//! gives it wider bounds ([`SearchOptions`], [`find_path_with`]).
//!
//! A goal it cannot reach gives the way to the place nearest the goal that it can reach (a
//! partial way): the mob goes there and stands, and its tree decides when to give up (the
//! trees' `Time_Since_Target_Reachable` against their `TargetUnreachableResetTime`).
//!
//! The live sim runs the searches off the tick ([`PathPool`]): a mob asks, stands, and walks the
//! way from the tick its answer comes in.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::atomic::{self, AtomicU64};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use nw_sim_core::walk_map::{OffMap, SizedGround};
use nw_sim_core::{Ground, Position};

use crate::mob_ai::floor_line;

/// The side of a search cell, m (Inferred: a mob's body is about 1 m wide, the default capsule's
/// radius 0.5 m; a gap narrower than that holds no mob).
pub const CELL_M: f32 = 1.0;
/// How far from the mob the search goes, m (our engineering limit).
pub const SEARCH_RADIUS_M: f32 = 48.0;
/// The most cells one search takes from its queue (our engineering limit: a search of a few
/// milliseconds).
pub const MAX_EXPANDED: usize = 2_000;

/// How one search goes: the distance from its start, the cells it takes from its queue, and how
/// its way is pulled straight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchOptions {
    /// How far from the start the search goes, m.
    pub radius_m: f32,
    /// The most cells it takes from its queue.
    pub max_expanded: usize,
    /// The way is pulled straight to a place only by a floor line that ends on that place's
    /// floor (within one floor band of it). Without it a line that ends on another floor over or under
    /// the place pulls too: run 12 (2026-11-30), Windsward, a way from 7340.0 5413.5 z 83.2 to
    /// 7338.0 5410.5 z 78.1, a place under a gallery that the line reached on the gallery at
    /// z 83.3, and a player walking it stood on the gallery at its rail.
    pub same_floor_pulls: bool,
}

/// The options of a mob's search ([`SEARCH_RADIUS_M`], [`MAX_EXPANDED`]; its way pulled as its
/// ways were proven, with [`SearchOptions::same_floor_pulls`] off).
pub const MOB_SEARCH: SearchOptions = SearchOptions {
    radius_m: SEARCH_RADIUS_M,
    max_expanded: MAX_EXPANDED,
    same_floor_pulls: false,
};
/// The height of one floor band of a cell, m (our engineering limit: two floors of one cell are
/// at least a body's height apart).
const FLOOR_BAND_M: f32 = 1.5;
/// A search over the walk map that reaches at most this many places and not its goal started
/// in a pocket of the map (our engineering limit: the place itself and three more 1 m cells;
/// the two live pockets of 2026-11-26 were 1 and about 3 cells). A dozen was too many: a
/// javelin thrower on a ruin platform then left the map from a part of the platform of that
/// size and stood on a brick pile again (real-level test of the platform, 2026-11-26).
const POCKET_PLACES: usize = 4;
/// A goal this near (ground plane) ends the search, with a straight floor line to it.
pub const GOAL_REACH_M: f32 = CELL_M * 1.5;
/// A goal this far above or below a place is on another floor, m.
const GOAL_HEIGHT_M: f32 = FLOOR_BAND_M;
/// The furthest a way is pulled straight in one look, in points (our engineering limit).
const PULL_LOOKAHEAD: usize = 12;
/// The eight neighbours of a cell.
const NEIGHBOURS: [(i32, i32); 8] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
];

/// A way a search found.
#[derive(Debug, Clone, PartialEq)]
pub struct PathPlan {
    /// The goal it was searched for.
    pub goal: Position,
    /// Its places after the start, the last at the goal (or nearest to it).
    pub points: Vec<Position>,
    /// The next place to walk to.
    pub next: usize,
    /// It ends at the goal (`false`: at the place nearest to it).
    pub complete: bool,
    /// It was found without the walk map ([`find_path`]): the mob walks it without the map.
    pub off_map: bool,
}

impl PathPlan {
    /// The next place to walk to; `None` once the way is walked.
    pub fn next_point(&self) -> Option<Position> {
        self.points.get(self.next).copied()
    }

    /// The next place is reached.
    pub const fn advance(&mut self) {
        self.next += 1;
    }

    /// The way is walked.
    pub fn walked(&self) -> bool {
        self.next >= self.points.len()
    }
}

/// A cell of the search: its column, row and floor band.
type CellKey = (i32, i32, i32);

/// A place the search reached.
#[derive(Debug, Clone, Copy)]
struct Node {
    at: Position,
    cost: f32,
    parent: Option<usize>,
}

/// A node in the queue by its estimated total.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Queued {
    estimate: f32,
    node: usize,
}

impl Eq for Queued {}

impl Ord for Queued {
    fn cmp(&self, other: &Self) -> Ordering {
        other.estimate.total_cmp(&self.estimate)
    }
}

impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The way over the floors of `ground` from `from` to `to` for a mob of the slope limit
/// `max_slope_deg`; a partial way to the reachable place nearest `to` when `to` cannot be
/// reached. `None` when no step from `from` gets nearer to `to`. With `off_map` the walk map
/// closes no place ([`OffMap`]: the way home of a mob that the map gives none).
///
/// A mob in a pocket of the walk map (the search over the map reaches at most
/// [`POCKET_PLACES`] places and not the goal) gets the way without the map: the map let it in
/// (a drop from a closed place into an open one), and no step leads out over the map. Live
/// 2026-11-26 01:57:16 to 01:58:09: a sailor of a cave stood on a thin mesh inside a crate's
/// box, 1.2 m from its spawn, with a player 6.5 m away, and its run failed 1,002 times, 19 a
/// second, with no step.
pub fn find_path(
    ground: &dyn Ground,
    from: Position,
    to: Position,
    max_slope_deg: Option<f32>,
    off_map: bool,
) -> Option<PathPlan> {
    find_path_with(ground, from, to, max_slope_deg, off_map, MOB_SEARCH)
}

/// [`find_path`] with `options` in place of a mob's [`MOB_SEARCH`].
pub fn find_path_with(
    ground: &dyn Ground,
    from: Position,
    to: Position,
    max_slope_deg: Option<f32>,
    off_map: bool,
    options: SearchOptions,
) -> Option<PathPlan> {
    let plain = OffMap(ground);
    let without_map = || {
        search(&plain, from, to, max_slope_deg, options)
            .0
            .map(|plan| PathPlan {
                off_map: true,
                ..plan
            })
    };
    if off_map {
        return without_map();
    }
    let (plan, places) = search(ground, from, to, max_slope_deg, options);
    let pocket = places <= POCKET_PLACES && !plan.as_ref().is_some_and(|plan| plan.complete);
    if pocket {
        without_map()
            .map(|way| out_of_the_pocket(ground, way))
            .or(plan)
    } else {
        plan
    }
}

/// The way `way` found without the walk map, cut at its first place on the map past a place the
/// map closes: the mob leaves its pocket by the shortest way over closed places and searches on
/// over the map from there (`steer_along` drops a walked way that is off the map). A way that
/// never comes back onto the map stays whole.
fn out_of_the_pocket(ground: &dyn Ground, way: PathPlan) -> PathPlan {
    let mut crossed = false;
    let out = way.points.iter().position(|point| {
        let closed = ground.closed_by_walk_map(*point);
        let out = crossed && !closed;
        crossed |= closed;
        out
    });
    match out {
        Some(last) if last + 1 < way.points.len() => PathPlan {
            points: way.points[..=last].to_vec(),
            complete: false,
            ..way
        },
        _ => way,
    }
}

/// The way of [`find_path_with`] over `ground` as it is, with `options`, and the number of
/// places the search reached.
fn search(
    ground: &dyn Ground,
    from: Position,
    to: Position,
    max_slope_deg: Option<f32>,
    options: SearchOptions,
) -> (Option<PathPlan>, usize) {
    // Cells of a search of tens of metres.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "cells of a search of tens of metres"
    )]
    let key_of = |at: Position| -> CellKey {
        (
            ((at.x - from.x) / CELL_M).round() as i32,
            ((at.y - from.y) / CELL_M).round() as i32,
            ((at.z - from.z) / FLOOR_BAND_M).round() as i32,
        )
    };
    // Cells of a search of tens of metres.
    #[allow(
        clippy::cast_precision_loss,
        reason = "cells of a search of tens of metres"
    )]
    let centre_of = |column: i32, row: i32, z: f32| Position {
        x: from.x + column as f32 * CELL_M,
        y: from.y + row as f32 * CELL_M,
        z,
    };
    let estimate = |at: Position| at.horizontal_distance(to);
    let goal_closed_by_map = ground.closed_by_walk_map(to);
    let mut nodes = vec![Node {
        at: from,
        cost: 0.0,
        parent: None,
    }];
    let mut best_at: HashMap<CellKey, usize> = HashMap::from([(key_of(from), 0)]);
    let mut queue = BinaryHeap::from([Queued {
        estimate: estimate(from),
        node: 0,
    }]);
    let mut nearest = 0;
    let mut expanded = 0;
    while let Some(Queued { node, .. }) = queue.pop() {
        if expanded >= options.max_expanded {
            break;
        }
        expanded += 1;
        let here = nodes[node];
        if estimate(here.at) < estimate(nodes[nearest].at) {
            nearest = node;
        }
        // A goal that only the walk map closes (a player beside a wall: a mob's body does not
        // fit there) is reached at the place of the map nearest to it: the mob's attacks reach
        // from there (live sim test 2026-11-24: the beach officer dropped a player who stood
        // 10 m away on such a place, the way ended 1 m short of it).
        let near_goal = here.at.horizontal_distance(to) <= GOAL_REACH_M
            && (here.at.z - to.z).abs() <= GOAL_HEIGHT_M;
        if near_goal && goal_closed_by_map {
            let way = plan(ground, &nodes, node, to, true, max_slope_deg, options);
            return (Some(way), nodes.len());
        }
        if near_goal && let Some(end) = floor_line(ground, here.at, to, max_slope_deg) {
            nodes.push(Node {
                at: end,
                cost: here.cost + here.at.horizontal_distance(end),
                parent: Some(node),
            });
            let way = plan(
                ground,
                &nodes,
                nodes.len() - 1,
                to,
                true,
                max_slope_deg,
                options,
            );
            return (Some(way), nodes.len());
        }
        let (column, row, _) = key_of(here.at);
        for (step_column, step_row) in NEIGHBOURS {
            let cell = centre_of(column + step_column, row + step_row, here.at.z);
            if cell.horizontal_distance(from) > options.radius_m {
                continue;
            }
            let Some(end) = floor_line(ground, here.at, cell, max_slope_deg) else {
                continue;
            };
            let cost = here.cost + here.at.horizontal_distance(end) + (end.z - here.at.z).abs();
            let key = key_of(end);
            if best_at
                .get(&key)
                .is_some_and(|&known| nodes[known].cost <= cost)
            {
                continue;
            }
            nodes.push(Node {
                at: end,
                cost,
                parent: Some(node),
            });
            let index = nodes.len() - 1;
            best_at.insert(key, index);
            queue.push(Queued {
                estimate: cost + estimate(end),
                node: index,
            });
        }
    }
    let way = (estimate(nodes[nearest].at) + CELL_M < estimate(from))
        .then(|| plan(ground, &nodes, nearest, to, false, max_slope_deg, options));
    (way, nodes.len())
}

/// The way to node `last`, pulled straight where a floor line allows it (one that ends on the
/// floor of the place it skips to, with [`SearchOptions::same_floor_pulls`]).
fn plan(
    ground: &dyn Ground,
    nodes: &[Node],
    last: usize,
    goal: Position,
    complete: bool,
    max_slope_deg: Option<f32>,
    options: SearchOptions,
) -> PathPlan {
    let mut chain = Vec::new();
    let mut next = Some(last);
    while let Some(index) = next {
        chain.push(nodes[index].at);
        next = nodes[index].parent;
    }
    chain.reverse();
    let mut points = Vec::new();
    let mut at = 0;
    while at + 1 < chain.len() {
        let furthest = (at + 2..chain.len().min(at + 1 + PULL_LOOKAHEAD))
            .rev()
            .find(|&ahead| {
                floor_line(ground, chain[at], chain[ahead], max_slope_deg).is_some_and(|end| {
                    !options.same_floor_pulls || (end.z - chain[ahead].z).abs() <= GOAL_HEIGHT_M
                })
            })
            .unwrap_or(at + 1);
        points.push(chain[furthest]);
        at = furthest;
    }
    PathPlan {
        goal,
        points,
        next: 0,
        complete,
        off_map: false,
    }
}

/// The name of a thread of a [`PathPool`].
const PATH_THREAD_NAME: &str = "path-search";
/// The cores a [`PathPool`] leaves to the tick and to the network tasks, and the most threads it
/// takes (our engineering limits). Measured on the game VM 2026-11-28: a pool of 8 threads on 8
/// cores took 91 % of the sim's CPU time, and the tick, which needs less than one core, ran late
/// 807 times in 28 minutes.
const SPARE_CORES: usize = 2;
const MAX_POOL_THREADS: usize = 4;
/// Metric: way searches off the tick, by result.
pub const METRIC_PATH_SEARCHES: &str = "sim_path_searches_total";
/// Metric: the time the way searches off the tick took, in microseconds.
pub const METRIC_PATH_SEARCH_MICROS: &str = "sim_path_search_microseconds_total";
const RESULT_LABEL: &str = "result";
/// The search found a whole way; a part of a way or none; its ask was too old to search.
const RESULT_FOUND: &str = "found";
const RESULT_NONE: &str = "none";
const RESULT_STALE: &str = "stale";

/// The threads of a [`PathPool`] on a machine whose tick may use `cores` threads: all but
/// [`SPARE_CORES`], at least one and at most [`MAX_POOL_THREADS`].
pub fn pool_threads(cores: usize) -> usize {
    cores.saturating_sub(SPARE_CORES).clamp(1, MAX_POOL_THREADS)
}

/// A way search a mob asked off the tick.
#[derive(Debug, Clone, Copy)]
struct PathJob {
    mob: u64,
    id: u64,
    from: Position,
    to: Position,
    max_slope_deg: Option<f32>,
    /// The body radius of the mob's walk map ([`SizedGround`]).
    radius_m: f32,
    off_map: bool,
    asked: Instant,
}

/// The answer to ask `id` of mob `mob`: the way [`find_path_with`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct PathAnswer {
    /// The mob's entity.
    pub mob: u64,
    /// The ask ([`PathPool::ask`]).
    pub id: u64,
    /// The way.
    pub plan: Option<PathPlan>,
}

/// Way searches off the tick, on threads of their own over the mobs' ground. A search that finds
/// no way walks all its [`MAX_EXPANDED`] cells; on the tick, one such search held every mob of
/// the sim up to 325 ms (open world, load run of 110 players, 2026-11-15). An ask older than the
/// pool's life is dropped unsearched: its mob gave it up and asks again. A pool searches with
/// its [`SearchOptions`] ([`MOB_SEARCH`] for the mobs, [`Self::new`]).
pub struct PathPool {
    jobs: mpsc::Sender<PathJob>,
    answers: Mutex<mpsc::Receiver<PathAnswer>>,
    next_id: AtomicU64,
}

impl PathPool {
    /// A pool of `threads` threads (at least one) over `ground`, its asks living `life`, that
    /// searches as [`find_path`] does ([`MOB_SEARCH`]).
    ///
    /// # Errors
    ///
    /// The system refused a thread.
    pub fn new(
        ground: Arc<dyn Ground + Send + Sync>,
        threads: usize,
        life: Duration,
    ) -> std::io::Result<Self> {
        Self::with_options(ground, threads, life, MOB_SEARCH)
    }

    /// [`Self::new`] with searches of `options` ([`find_path_with`]).
    ///
    /// # Errors
    ///
    /// The system refused a thread.
    pub fn with_options(
        ground: Arc<dyn Ground + Send + Sync>,
        threads: usize,
        life: Duration,
        options: SearchOptions,
    ) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel();
        let (done, answers) = mpsc::channel();
        let queue = Arc::new(Mutex::new(queue));
        for _ in 0..threads.max(1) {
            let (queue, done, ground) = (Arc::clone(&queue), done.clone(), Arc::clone(&ground));
            std::thread::Builder::new()
                .name(PATH_THREAD_NAME.to_owned())
                .spawn(move || search_jobs(&queue, &done, &*ground, life, options))?;
        }
        Ok(Self {
            jobs,
            answers: Mutex::new(answers),
            next_id: AtomicU64::new(0),
        })
    }

    /// Asks the way of mob `mob` from `from` to `to` for its slope limit `max_slope_deg` on the
    /// walk map of body radius `radius_m`, without the walk map when `off_map`
    /// ([`find_path_with`]);
    /// the ask's id, which its answer carries ([`Self::answers`]).
    pub fn ask(
        &self,
        mob: u64,
        from: Position,
        to: Position,
        max_slope_deg: Option<f32>,
        radius_m: f32,
        off_map: bool,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, atomic::Ordering::Relaxed);
        let job = PathJob {
            mob,
            id,
            from,
            to,
            max_slope_deg,
            radius_m,
            off_map,
            asked: Instant::now(),
        };
        if self.jobs.send(job).is_err() {
            // Every thread ended (a search panicked): the mob gets no answer and asks again.
            tracing::warn!(mob, "no path search thread is left");
        }
        id
    }

    /// The answers that came in since the last call.
    pub fn answers(&self) -> Vec<PathAnswer> {
        self.answers
            .lock()
            .map(|answers| answers.try_iter().collect())
            .unwrap_or_default()
    }
}

/// A thread of a [`PathPool`]: it searches the asks of `queue` over `ground` with `options` and
/// sends their answers to `done`, until the pool is gone.
fn search_jobs(
    queue: &Mutex<mpsc::Receiver<PathJob>>,
    done: &mpsc::Sender<PathAnswer>,
    ground: &dyn Ground,
    life: Duration,
    options: SearchOptions,
) {
    loop {
        let job = match queue.lock() {
            Ok(queue) => queue.recv(),
            Err(_) => return,
        };
        let Ok(job) = job else {
            return;
        };
        if job.asked.elapsed() > life {
            metrics::counter!(METRIC_PATH_SEARCHES, RESULT_LABEL => RESULT_STALE).increment(1);
            continue;
        }
        let started = Instant::now();
        let plan = find_path_with(
            &SizedGround::new(ground, job.radius_m),
            job.from,
            job.to,
            job.max_slope_deg,
            job.off_map,
            options,
        );
        let result = if plan.as_ref().is_some_and(|plan| plan.complete) {
            RESULT_FOUND
        } else {
            RESULT_NONE
        };
        metrics::counter!(METRIC_PATH_SEARCHES, RESULT_LABEL => result).increment(1);
        metrics::counter!(METRIC_PATH_SEARCH_MICROS)
            .increment(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        let answer = PathAnswer {
            mob: job.mob,
            id: job.id,
            plan,
        };
        if done.send(answer).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use nw_sim_core::walk_map::MOB_BODY;

    use super::*;

    const GROUND_Z: f32 = 10.0;

    fn at(x: f32, y: f32) -> Position {
        Position { x, y, z: GROUND_Z }
    }

    /// Flat ground with walls: a mob may not stand inside any of `walls` (x and y ranges).
    struct Walls(Vec<([f32; 2], [f32; 2])>);

    impl Ground for Walls {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(GROUND_Z)
        }

        fn no_stand(&self, feet: Position) -> bool {
            self.0
                .iter()
                .any(|(x, y)| (x[0]..=x[1]).contains(&feet.x) && (y[0]..=y[1]).contains(&feet.y))
        }
    }

    #[test]
    fn a_pool_leaves_cores_to_the_tick_and_takes_few_threads() {
        assert_eq!(pool_threads(1), 1, "at least one thread");
        assert_eq!(pool_threads(SPARE_CORES), 1);
        assert_eq!(pool_threads(SPARE_CORES + 3), 3);
        assert_eq!(pool_threads(8), MAX_POOL_THREADS, "the game VM's 8 cores");
        assert_eq!(pool_threads(64), MAX_POOL_THREADS);
    }

    /// Two walls across the straight way, with gaps at opposite ends: no one turn passes.
    fn two_walls() -> Walls {
        Walls(vec![
            ([4.0, 5.0], [-20.0, 6.0]),
            ([9.0, 10.0], [-6.0, 20.0]),
        ])
    }

    /// Flat ground whose walk map closes a ring around the origin, the middle open.
    struct MapRing;

    impl MapRing {
        const FROM_M: f32 = 1.0;
        const TO_M: f32 = 3.0;

        fn closed(feet: Position) -> bool {
            (Self::FROM_M..=Self::TO_M).contains(&feet.horizontal_distance(at(0.0, 0.0)))
        }
    }

    impl Ground for MapRing {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(GROUND_Z)
        }

        fn no_stand(&self, feet: Position) -> bool {
            Self::closed(feet)
        }

        fn closed_by_walk_map(&self, feet: Position) -> bool {
            Self::closed(feet)
        }
    }

    #[test]
    fn a_search_from_a_pocket_of_the_walk_map_gives_the_way_without_the_map() {
        let plan = find_path(&MapRing, at(0.0, 0.0), at(10.0, 0.0), None, false).expect("a way");
        assert!(plan.complete && plan.off_map, "{plan:?}");
        // A wall of solids is no pocket of the map: the search stays on the map.
        let around = find_path(&two_walls(), at(0.0, 0.0), at(14.0, 0.0), None, false)
            .expect("a way around");
        assert!(!around.off_map);
    }

    fn walk_is_free(ground: &dyn Ground, from: Position, plan: &PathPlan) -> bool {
        let mut last = from;
        plan.points.iter().all(|point| {
            let free = floor_line(ground, last, *point, None).is_some();
            last = *point;
            free
        })
    }

    #[test]
    fn a_way_goes_around_two_walls_that_no_one_turn_passes() {
        let ground = two_walls();
        let (from, to) = (at(0.0, 0.0), at(14.0, 0.0));
        assert!(
            floor_line(&ground, from, to, None).is_none(),
            "the straight way is closed"
        );
        let plan = find_path(&ground, from, to, None, false).expect("a way");
        assert!(plan.complete);
        let end = *plan.points.last().expect("points");
        assert!(end.horizontal_distance(to) < 0.1, "{end:?}");
        assert!(walk_is_free(&ground, from, &plan));
        assert!(
            plan.points.len() < 12,
            "pulled straight: {}",
            plan.points.len()
        );
    }

    #[test]
    fn a_closed_goal_gives_the_way_to_the_place_nearest_it() {
        // A box of walls around the goal; its west wall is the nearest to the goal.
        let ground = Walls(vec![
            ([18.0, 19.0], [-6.0, 6.0]),
            ([25.0, 26.0], [-6.0, 6.0]),
            ([18.0, 26.0], [5.0, 6.0]),
            ([18.0, 26.0], [-6.0, -5.0]),
        ]);
        let (from, to) = (at(0.0, 0.0), at(22.0, 0.0));
        let plan = find_path(&ground, from, to, None, false).expect("a partial way");
        assert!(!plan.complete);
        let end = *plan.points.last().expect("points");
        assert!(end.x < 18.0 && end.x > 15.5, "stands at the wall: {end:?}");
        assert!(walk_is_free(&ground, from, &plan));
    }

    #[test]
    fn no_step_nearer_gives_no_way_and_a_walked_way_ends() {
        let ground = Walls(vec![([-2.0, 2.0], [-2.0, 2.0])]);
        // The mob stands in a closed place it may walk out of: the goal is behind it.
        let shut = Walls(vec![([0.5, 100.0], [-100.0, 100.0])]);
        assert!(find_path(&shut, at(0.0, 0.0), at(10.0, 0.0), None, false).is_none());
        let mut plan = find_path(&ground, at(-6.0, 0.0), at(6.0, 0.0), None, false).expect("a way");
        while plan.next_point().is_some() {
            plan.advance();
        }
        assert!(plan.walked());
    }

    /// How long a test waits for the answers of a pool, at most.
    const ANSWER_WAIT: Duration = Duration::from_secs(10);
    /// How often a test looks for the answers of a pool.
    const ANSWER_POLL: Duration = Duration::from_millis(5);

    /// The first `count` answers of `pool`, waited for up to [`ANSWER_WAIT`].
    fn answers_of(pool: &PathPool, count: usize) -> Vec<PathAnswer> {
        let until = Instant::now() + ANSWER_WAIT;
        let mut answers = Vec::new();
        while answers.len() < count && Instant::now() < until {
            answers.extend(pool.answers());
            std::thread::sleep(ANSWER_POLL);
        }
        answers
    }

    #[test]
    fn a_pool_gives_each_ask_the_way_of_a_search_on_the_tick() {
        const MOB: u64 = 9;
        const THREADS: usize = 2;
        let pool = PathPool::new(Arc::new(two_walls()), THREADS, ANSWER_WAIT).expect("a pool");
        let asks = [(at(0.0, 0.0), at(14.0, 0.0)), (at(-6.0, 0.0), at(6.0, 0.0))];
        let ids: Vec<u64> = asks
            .iter()
            .map(|&(from, to)| pool.ask(MOB, from, to, None, MOB_BODY.radius_m, false))
            .collect();
        let mut answers = answers_of(&pool, asks.len());
        answers.sort_by_key(|answer| answer.id);
        assert_eq!(answers.len(), asks.len(), "every ask is answered");
        for ((answer, id), (from, to)) in answers.iter().zip(ids).zip(asks) {
            assert_eq!((answer.mob, answer.id), (MOB, id));
            assert_eq!(answer.plan, find_path(&two_walls(), from, to, None, false));
        }
    }

    /// Ground with a deck [`Deck::RISE_M`] over it (x and y within [`Deck::SIDE_M`] of the
    /// origin): a body on the deck stands on it, one under it on the ground.
    struct Deck;

    impl Deck {
        const RISE_M: f32 = 2.5;
        const SIDE_M: f32 = 6.0;
        /// How far over its feet a body finds a floor (the level ground's search, Inferred for
        /// the test).
        const SEARCH_ABOVE_M: f32 = 1.3;
    }

    impl Ground for Deck {
        fn height_at(&self, _: f32, _: f32) -> Option<f32> {
            Some(GROUND_Z)
        }

        fn floor_at(&self, x: f32, y: f32, z: f32) -> Option<f32> {
            let deck = GROUND_Z + Deck::RISE_M;
            let over = x.abs() <= Deck::SIDE_M && y.abs() <= Deck::SIDE_M;
            Some(if over && deck <= z + Deck::SEARCH_ABOVE_M {
                deck
            } else {
                GROUND_Z
            })
        }
    }

    /// The options of a search whose way is pulled straight on its own floors.
    const SAME_FLOOR: SearchOptions = SearchOptions {
        same_floor_pulls: true,
        ..MOB_SEARCH
    };

    #[test]
    fn a_same_floor_way_reaches_each_place_on_its_floor() {
        let from = Position {
            z: GROUND_Z + Deck::RISE_M,
            ..at(1.0, 1.0)
        };
        let to = at(3.0, 3.0);
        let plan = find_path_with(&Deck, from, to, None, false, SAME_FLOOR).expect("a way");
        assert!(plan.complete, "{plan:?}");
        let mut last = from;
        for point in &plan.points {
            let end = floor_line(&Deck, last, *point, None).expect("a free leg");
            assert!(
                (end.z - point.z).abs() <= GOAL_HEIGHT_M,
                "the leg from {last:?} ends at {end:?}, on another floor than {point:?}"
            );
            last = *point;
        }
    }

    #[test]
    fn a_pool_with_options_answers_as_its_search() {
        let pool =
            PathPool::with_options(Arc::new(Deck), 1, ANSWER_WAIT, SAME_FLOOR).expect("a pool");
        let from = Position {
            z: GROUND_Z + Deck::RISE_M,
            ..at(1.0, 1.0)
        };
        let to = at(3.0, 3.0);
        let id = pool.ask(1, from, to, None, MOB_BODY.radius_m, false);
        let answers = answers_of(&pool, 1);
        assert_eq!(answers.len(), 1, "the ask is answered");
        assert_eq!(answers[0].id, id);
        assert_eq!(
            answers[0].plan,
            find_path_with(&Deck, from, to, None, false, SAME_FLOOR)
        );
    }

    #[test]
    fn a_pool_drops_an_ask_older_than_its_life() {
        let pool = PathPool::new(Arc::new(two_walls()), 1, Duration::ZERO).expect("a pool");
        pool.ask(
            1,
            at(0.0, 0.0),
            at(14.0, 0.0),
            None,
            MOB_BODY.radius_m,
            false,
        );
        std::thread::sleep(ANSWER_POLL * 20);
        assert_eq!(pool.answers(), Vec::new(), "no answer to an old ask");
    }
}
