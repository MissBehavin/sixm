//! Traffic leases: the server picks one player's game to make the people and
//! traffic of each 128 m cell (docs/history/traffic-replication.md, step 3). Off by
//! default ([`crate::server::Server::set_traffic_leases`]) and only in a copy
//! of the world where every game said it can ([`TRAFFIC_FORMAT`]): two kinds
//! of maker never share one area.
//!
//! - A cell near a player (its own and the eight around it) gets a holder:
//!   the nearest player with a recent pose, the lowest id on a tie.
//! - A holder keeps its cell while the cell stays within two cells of it and
//!   its poses are recent, so leaders don't flip at a boundary.
//! - A holder that goes quiet is not taken for gone: its lease runs out at
//!   [`LEASE_TTL_MS`] and only then goes to someone else. One that leaves
//!   the server loses its cells at once.
//! - Every grant has a new generation, from the same counter as the
//!   registry's serials, so a stale lease can always be told from a newer one.
use std::collections::{BTreeMap, BTreeSet};

use crate::ambient_registry::{Cell, Lease, Registry};
use crate::proto::TrafficCell;

/// The traffic format this build speaks. A game says it in its hello, the
/// server in its welcome when leases are on.
pub const TRAFFIC_FORMAT: u32 = 1;
/// How long a grant holds without a renewal (ms).
pub const LEASE_TTL_MS: u64 = 6_000;
/// A holder's list is sent again this often (ms), even unchanged, so its
/// game can keep [`LEASE_TTL_MS`] as its own deadline.
pub const RENEW_EVERY_MS: u64 = 2_000;
/// Most cells leased at once in one server.
const MAX_CELLS: usize = 4096;
/// Cells around a player that want a holder, and that a holder keeps.
const WANT: i32 = 1;
const KEEP: i32 = 2;

/// A player as the director sees it.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    pub id: u32,
    pub zone: u32,
    pub pos: [f32; 3],
    /// Its last pose is recent.
    pub fresh: bool,
}

pub struct Director {
    registry: Registry,
    held: BTreeMap<Cell, (u32, Lease)>,
    /// What each player was last sent, and when.
    sent: BTreeMap<u32, (Vec<TrafficCell>, u64)>,
}

fn near(a: Cell, b: Cell, r: i32) -> bool {
    a.instance == b.instance && (a.x - b.x).abs() <= r && (a.y - b.y).abs() <= r
}

fn around(c: Cell, r: i32) -> impl Iterator<Item = Cell> {
    (-r..=r).flat_map(move |dx| {
        (-r..=r).filter_map(move |dy| {
            Some(Cell {
                instance: c.instance,
                x: c.x.checked_add(dx)?,
                y: c.y.checked_add(dy)?,
            })
        })
    })
}

/// Squared distance (m) from `p` to the middle of `c`.
fn to_middle(c: Cell, p: [f32; 3]) -> f64 {
    let mx = (f64::from(c.x) + 0.5) * 128.0 - f64::from(p[0]);
    let my = (f64::from(c.y) + 0.5) * 128.0 - f64::from(p[1]);
    mx * mx + my * my
}

impl Director {
    pub fn new(boot: u64) -> Self {
        Self {
            registry: Registry::new(boot, MAX_CELLS),
            held: BTreeMap::new(),
            sent: BTreeMap::new(),
        }
    }

    /// Who holds the cell at `pos` in `zone` now, if anyone.
    pub fn holder(&self, zone: u32, pos: [f32; 3]) -> Option<u32> {
        let cell = Cell::at(zone, pos[0], pos[1])?;
        self.held.get(&cell).map(|(id, _)| *id)
    }

    /// Settles every cell for `players` at `now` (ms), in the zones in
    /// `on` only (every lease elsewhere ends). Returns what to send: each
    /// player whose list changed or is due again, with all its cells.
    pub fn step(
        &mut self,
        now: u64,
        players: &[Seen],
        on: &BTreeSet<u32>,
    ) -> Vec<(u32, Vec<TrafficCell>)> {
        let by_id: BTreeMap<u32, Seen> = players
            .iter()
            .filter(|p| on.contains(&p.zone))
            .map(|p| (p.id, *p))
            .collect();
        let cell_of = |p: &Seen| Cell::at(p.zone, p.pos[0], p.pos[1]);
        let mut wanted: BTreeSet<Cell> = BTreeSet::new();
        for p in by_id.values().filter(|p| p.fresh) {
            if let Some(c) = cell_of(p) {
                wanted.extend(around(c, WANT));
            }
        }
        // Who would take `cell` now: the nearest fresh player wanting it.
        let best = |cell: Cell| {
            by_id
                .values()
                .filter(|p| p.fresh && cell_of(p).is_some_and(|c| near(c, cell, WANT)))
                .min_by(|a, b| {
                    to_middle(cell, a.pos)
                        .total_cmp(&to_middle(cell, b.pos))
                        .then(a.id.cmp(&b.id))
                })
                .map(|p| p.id)
        };
        let cells: Vec<Cell> = self.held.keys().copied().collect();
        for cell in cells {
            let (id, lease) = self.held[&cell];
            match by_id.get(&id) {
                // A quiet holder keeps what it has until the lease runs out.
                Some(p) if !p.fresh => {
                    if self.registry.holds(lease, now) {
                        continue;
                    }
                }
                Some(p) if cell_of(p).is_some_and(|c| near(c, cell, KEEP)) => {
                    if let Ok(renewed) = self.registry.claim(cell, u64::from(id), now, LEASE_TTL_MS)
                    {
                        self.held.insert(cell, (id, renewed));
                        continue;
                    }
                }
                // Gone from the server, from a zone with leases, or too far.
                _ => {}
            }
            let _ = self.registry.release(lease, now);
            self.held.remove(&cell);
        }
        for cell in wanted {
            if self.held.contains_key(&cell) {
                continue;
            }
            let Some(id) = best(cell) else { continue };
            if let Ok(lease) = self.registry.claim(cell, u64::from(id), now, LEASE_TTL_MS) {
                self.held.insert(cell, (id, lease));
            }
        }
        let mut lists: BTreeMap<u32, Vec<TrafficCell>> =
            by_id.keys().map(|id| (*id, Vec::new())).collect();
        for (cell, (id, lease)) in &self.held {
            lists.entry(*id).or_default().push(TrafficCell {
                instance: cell.instance,
                x: cell.x,
                y: cell.y,
                generation: lease.generation,
            });
        }
        // One that left any zone with leases is told it has none, once.
        for id in self.sent.keys() {
            lists.entry(*id).or_default();
        }
        let mut out = Vec::new();
        for (id, list) in lists {
            let due = match self.sent.get(&id) {
                Some((was, at)) => {
                    *was != list || (!list.is_empty() && now.saturating_sub(*at) >= RENEW_EVERY_MS)
                }
                None => !list.is_empty(),
            };
            if due {
                out.push((id, list.clone()));
                if list.is_empty() && !by_id.contains_key(&id) {
                    self.sent.remove(&id);
                } else {
                    self.sent.insert(id, (list, now));
                }
            }
        }
        out
    }

    /// Forgets a player at once (it left the server).
    pub fn forget(&mut self, id: u32, now: u64) {
        let mine: Vec<(Cell, Lease)> = self
            .held
            .iter()
            .filter(|(_, (h, _))| *h == id)
            .map(|(c, (_, l))| (*c, *l))
            .collect();
        for (cell, lease) in mine {
            let _ = self.registry.release(lease, now);
            self.held.remove(&cell);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: u32, x: f32, y: f32) -> Seen {
        Seen {
            id,
            zone: 0,
            pos: [x, y, 0.0],
            fresh: true,
        }
    }
    fn zone0() -> BTreeSet<u32> {
        [0].into()
    }
    fn holders(d: &Director) -> BTreeMap<Cell, u32> {
        d.held.iter().map(|(c, (id, _))| (*c, *id)).collect()
    }

    #[test]
    fn one_player_holds_the_nine_cells_around_it() {
        let mut d = Director::new(1);
        let out = d.step(0, &[seen(1, 64.0, 64.0)], &zone0());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1.len(), 9);
        assert_eq!(d.holder(0, [64.0, 64.0, 0.0]), Some(1));
        assert_eq!(d.holder(0, [-64.0, 200.0, 0.0]), Some(1));
        assert_eq!(d.holder(0, [400.0, 64.0, 0.0]), None);
        // Unchanged and not due: nothing sent.
        assert!(d.step(1000, &[seen(1, 64.0, 64.0)], &zone0()).is_empty());
        // Due: the same list again.
        let again = d.step(2000, &[seen(1, 64.0, 64.0)], &zone0());
        assert_eq!(again, out);
    }

    #[test]
    fn two_near_players_split_cells_and_never_share_one() {
        let mut d = Director::new(1);
        d.step(0, &[seen(1, 10.0, 64.0), seen(2, 250.0, 64.0)], &zone0());
        let h = holders(&d);
        // Cells 0..=1 on x are wanted by both: each goes to the nearer.
        assert_eq!(
            h[&Cell {
                instance: 0,
                x: 0,
                y: 0
            }],
            1
        );
        assert_eq!(
            h[&Cell {
                instance: 0,
                x: 1,
                y: 0
            }],
            2
        );
        assert_eq!(
            h[&Cell {
                instance: 0,
                x: -1,
                y: 0
            }],
            1
        );
        assert_eq!(
            h[&Cell {
                instance: 0,
                x: 2,
                y: 0
            }],
            2
        );
    }

    #[test]
    fn a_holder_keeps_its_cell_until_two_cells_away() {
        let mut d = Director::new(1);
        d.step(0, &[seen(1, 64.0, 64.0)], &zone0());
        let cell = Cell {
            instance: 0,
            x: 0,
            y: 0,
        };
        let first = d.held[&cell].1.generation;
        // Player 2 arrives nearer the cell's middle: 1 still holds it.
        d.step(1000, &[seen(1, 200.0, 64.0), seen(2, 64.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell], (1, d.held[&cell].1));
        assert_eq!(d.held[&cell].1.generation, first);
        // Player 1 goes three cells away: the cell goes to 2, a newer generation.
        d.step(2000, &[seen(1, 450.0, 64.0), seen(2, 64.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell].0, 2);
        assert!(d.held[&cell].1.generation > first);
    }

    #[test]
    fn a_quiet_holder_keeps_its_lease_until_it_runs_out() {
        let mut d = Director::new(1);
        let cell = Cell {
            instance: 0,
            x: 0,
            y: 0,
        };
        d.step(0, &[seen(1, 64.0, 64.0)], &zone0());
        let quiet = Seen {
            fresh: false,
            ..seen(1, 64.0, 64.0)
        };
        d.step(3000, &[quiet, seen(2, 70.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell].0, 1, "silence is not leaving");
        d.step(LEASE_TTL_MS, &[quiet, seen(2, 70.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell].0, 2, "the lease ran out");
    }

    #[test]
    fn leaving_the_server_hands_cells_on_at_once() {
        let mut d = Director::new(1);
        let cell = Cell {
            instance: 0,
            x: 0,
            y: 0,
        };
        d.step(0, &[seen(1, 64.0, 64.0), seen(2, 200.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell].0, 1);
        let out = d.step(1000, &[seen(2, 200.0, 64.0)], &zone0());
        assert_eq!(d.held[&cell].0, 2);
        // The one that left is told it holds nothing, once.
        assert!(out.iter().any(|(id, l)| *id == 1 && l.is_empty()));
        assert!(
            !d.step(2000, &[seen(2, 200.0, 64.0)], &zone0())
                .iter()
                .any(|(id, _)| *id == 1)
        );
    }

    #[test]
    fn a_zone_without_leases_holds_nothing() {
        let mut d = Director::new(1);
        d.step(0, &[seen(1, 64.0, 64.0)], &zone0());
        let out = d.step(1000, &[seen(1, 64.0, 64.0)], &BTreeSet::new());
        assert!(d.held.is_empty());
        assert_eq!(out, vec![(1, vec![])]);
        // Zones are separate copies of the world.
        d.step(
            2000,
            &[
                Seen {
                    zone: 5,
                    ..seen(1, 64.0, 64.0)
                },
                seen(2, 64.0, 64.0),
            ],
            &[0, 5].into(),
        );
        assert_eq!(d.holder(0, [64.0, 64.0, 0.0]), Some(2));
        assert_eq!(d.holder(5, [64.0, 64.0, 0.0]), Some(1));
    }

    #[test]
    fn generations_only_go_up() {
        let mut d = Director::new(1);
        let cell = Cell {
            instance: 0,
            x: 0,
            y: 0,
        };
        let mut last = 0;
        for (t, who) in [(0, 1), (1000, 2), (2000, 1), (3000, 2)] {
            let far = if who == 1 { 800.0 } else { 64.0 };
            let near = if who == 1 { 64.0 } else { 800.0 };
            d.step(t, &[seen(1, near, 64.0), seen(2, far, 64.0)], &zone0());
            let (id, lease) = d.held[&cell];
            assert_eq!(id, who);
            assert!(lease.generation > last);
            last = lease.generation;
        }
    }
}
