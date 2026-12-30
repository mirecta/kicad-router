//! Current-carrying nets: the track width a current needs (IPC-2221's
//! curve fit, the one KiCad's calculator uses) and, once routed, how
//! narrow the net's tracks got and the resistance of its worst pad-to-pad
//! path.

use tessera_geom::{Circle, Point, Segment};
use tessera_model::{Board, LayerId, NetId, PadId, PadShape};

/// Copper resistivity at 20 °C, Ω·m.
const RHO_20C: f64 = 1.72e-8;
/// Its temperature coefficient, per °C.
const ALPHA: f64 = 0.003_93;
/// Plating thickness of a via barrel.
const PLATING_NM: f64 = 25_000.0;
/// Board thickness a via barrel spans, when nothing better is known.
const BOARD_THICKNESS_NM: f64 = 1_600_000.0;
/// Widths are rounded up to this.
const WIDTH_STEP_NM: i64 = 10_000;

/// The width IPC-2221 asks for `amps` on a layer of `thickness_nm` copper
/// for a `temp_rise_c` rise: `I = k · ΔT^0.44 · A^0.725` (A in mil²),
/// `k` = 0.048 on an outer layer, 0.024 on an inner one.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn ipc2221_width_nm(amps: f64, temp_rise_c: f64, thickness_nm: i64, outer: bool) -> i64 {
    let k = if outer { 0.048 } else { 0.024 };
    let area_mil2 = (amps / (k * temp_rise_c.powf(0.44))).powf(1.0 / 0.725);
    #[allow(clippy::cast_precision_loss)]
    let thickness_mil = thickness_nm as f64 / 25_400.0;
    let width_nm = (area_mil2 / thickness_mil * 25_400.0).ceil() as i64;
    (width_nm + WIDTH_STEP_NM - 1) / WIDTH_STEP_NM * WIDTH_STEP_NM
}

/// The width `amps` needs on each signal layer of `board`.
#[must_use]
pub fn required_widths(board: &Board, amps: f64, temp_rise_c: f64) -> Vec<(LayerId, i64)> {
    let copper: Vec<LayerId> = board.layers.iter().map(|l| l.id).collect();
    let outer = |id: LayerId| copper.first() == Some(&id) || copper.last() == Some(&id);
    board
        .signal_layers()
        .into_iter()
        .filter_map(|id| {
            let layer = board.layers.iter().find(|l| l.id == id)?;
            Some((
                id,
                ipc2221_width_nm(amps, temp_rise_c, layer.thickness_nm(), outer(id)),
            ))
        })
        .collect()
}

/// What a current-carrying net looks like once routed.
#[derive(Debug, Clone)]
pub struct CurrentCheck {
    pub net: NetId,
    pub amps: f64,
    /// Width needed per signal layer.
    pub required: Vec<(LayerId, i64)>,
    /// Tracks of the net narrower than their layer needs: segment, layer,
    /// width.
    pub narrow: Vec<(Segment, LayerId, i64)>,
    /// The pad-to-pad path of highest resistance (each pair through its
    /// least-resistance path): the two pads, ohms and track length. `None`
    /// if the net has a pour or plane (current spreads there), or fewer
    /// than two of its pads are joined by tracks.
    pub worst: Option<(PadId, PadId, f64, i64)>,
}

/// Checks `net` routed on `board` for `amps` at `temp_rise_c`.
#[must_use]
pub fn check_current(board: &Board, net: NetId, amps: f64, temp_rise_c: f64) -> CurrentCheck {
    let required = required_widths(board, amps, temp_rise_c);
    let need = |layer: LayerId| {
        required
            .iter()
            .find(|(l, _)| *l == layer)
            .map_or(0, |(_, w)| *w)
    };
    let narrow = board
        .tracks
        .iter()
        .filter(|t| t.net == net && t.width_nm < need(t.layer))
        .map(|t| (t.segment, t.layer, t.width_nm))
        .collect();
    let poured = board.is_plane_net(net)
        || board.is_pour_net(net)
        || board.zone_fills.iter().any(|f| f.net == net);
    let worst = if poured {
        None
    } else {
        worst_path(board, net, temp_rise_c)
    };
    CurrentCheck {
        net,
        amps,
        required,
        narrow,
        worst,
    }
}

/// A resistor network of the net's tracks, vias and pads.
struct Network {
    /// (position, layer) per node; pads are nodes too (layer `None`).
    nodes: Vec<(Point, Option<LayerId>)>,
    /// node, node, ohms, length
    edges: Vec<(usize, usize, f64, i64)>,
}

fn worst_path(board: &Board, net: NetId, temp_rise_c: f64) -> Option<(PadId, PadId, f64, i64)> {
    let rho = RHO_20C * (1.0 + ALPHA * temp_rise_c);
    let network = network(board, net, rho);
    let pads: Vec<(PadId, usize)> = board
        .pads
        .iter()
        .filter(|p| p.net == net)
        .enumerate()
        .map(|(k, p)| (p.id, k))
        .collect();
    let mut worst: Option<(PadId, PadId, f64, i64)> = None;
    for (i, &(a, na)) in pads.iter().enumerate() {
        let reach = dijkstra(&network, na);
        for &(b, nb) in &pads[i + 1..] {
            if let Some((ohms, length)) = reach[nb] {
                if worst.is_none_or(|(_, _, w, _)| ohms > w) {
                    worst = Some((a, b, ohms, length));
                }
            }
        }
    }
    worst
}

#[allow(clippy::cast_precision_loss)]
fn network(board: &Board, net: NetId, rho: f64) -> Network {
    let thickness = |layer: LayerId| {
        board
            .layers
            .iter()
            .find(|l| l.id == layer)
            .map_or(35_000, tessera_model::Layer::thickness_nm) as f64
    };
    // pads first, so pad k is node k
    let mut nodes: Vec<(Point, Option<LayerId>)> = board
        .pads
        .iter()
        .filter(|p| p.net == net)
        .map(|p| (p.shape.center(), None))
        .collect();
    let tracks: Vec<_> = board.tracks.iter().filter(|t| t.net == net).collect();
    let node = |nodes: &mut Vec<(Point, Option<LayerId>)>, p: Point, layer: LayerId| {
        nodes
            .iter()
            .position(|&n| n == (p, Some(layer)))
            .unwrap_or_else(|| {
                nodes.push((p, Some(layer)));
                nodes.len() - 1
            })
    };
    for t in &tracks {
        node(&mut nodes, t.segment.a, t.layer);
        node(&mut nodes, t.segment.b, t.layer);
    }
    let vias: Vec<_> = board.vias.iter().filter(|v| v.net == net).collect();
    for v in &vias {
        for t in &tracks {
            if !t.segment.clears_point(v.position, t.width_nm / 2) {
                node(&mut nodes, v.position, t.layer);
            }
        }
    }
    let mut edges = Vec::new();
    // each track, split at every node of its layer lying on it
    for t in &tracks {
        let mut on: Vec<(f64, usize)> = nodes
            .iter()
            .enumerate()
            .filter(|(_, (p, l))| {
                *l == Some(t.layer) && !t.segment.clears_point(*p, t.width_nm / 2)
            })
            .map(|(k, (p, _))| (along(t.segment, *p), k))
            .collect();
        on.sort_by(|a, b| a.0.total_cmp(&b.0));
        let area = t.width_nm as f64 * 1e-9 * thickness(t.layer) * 1e-9;
        for pair in on.windows(2) {
            let (a, b) = (pair[0].1, pair[1].1);
            let length = Segment::new(nodes[a].0, nodes[b].0).length_nm();
            edges.push((a, b, rho * length as f64 * 1e-9 / area, length));
        }
    }
    // a via joins its nodes on every layer
    for v in &vias {
        let barrel = rho * BOARD_THICKNESS_NM * 1e-9
            / (std::f64::consts::PI * v.drill_nm as f64 * 1e-9 * PLATING_NM * 1e-9);
        let at: Vec<usize> = (0..nodes.len())
            .filter(|&k| nodes[k].1.is_some() && nodes[k].0 == v.position)
            .collect();
        for pair in at.windows(2) {
            edges.push((pair[0], pair[1], barrel, 0));
        }
    }
    // a pad joins every track end on it, of a layer it's on
    for (k, pad) in board.pads.iter().filter(|p| p.net == net).enumerate() {
        for (m, &(p, layer)) in nodes.iter().enumerate() {
            if layer.is_some_and(|l| pad.layers.contains(&l)) && on_pad(&pad.shape, p) {
                edges.push((k, m, 0.0, 0));
            }
        }
    }
    Network { nodes, edges }
}

/// Least resistance (and its length) from `from` to every node.
fn dijkstra(network: &Network, from: usize) -> Vec<Option<(f64, i64)>> {
    let n = network.nodes.len();
    let mut best: Vec<Option<(f64, i64)>> = vec![None; n];
    let mut done = vec![false; n];
    best[from] = Some((0.0, 0));
    loop {
        let next = (0..n)
            .filter(|&k| !done[k] && best[k].is_some())
            .min_by(|&a, &b| {
                let r = |k: usize| best[k].map_or(f64::INFINITY, |x| x.0);
                r(a).total_cmp(&r(b))
            });
        let Some(k) = next else { break };
        done[k] = true;
        let (r, l) = best[k].unwrap_or((0.0, 0));
        for &(a, b, ohms, length) in &network.edges {
            let other = if a == k {
                b
            } else if b == k {
                a
            } else {
                continue;
            };
            if done[other] {
                continue;
            }
            let candidate = (r + ohms, l + length);
            if best[other].is_none_or(|x| candidate.0 < x.0) {
                best[other] = Some(candidate);
            }
        }
    }
    best
}

/// Where `p` lies along `s`, 0 at `a` to 1 at `b`.
#[allow(clippy::cast_precision_loss)]
fn along(s: Segment, p: Point) -> f64 {
    let (dx, dy) = ((s.b.x - s.a.x) as f64, (s.b.y - s.a.y) as f64);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return 0.0;
    }
    (((p.x - s.a.x) as f64) * dx + ((p.y - s.a.y) as f64) * dy) / len2
}

fn on_pad(shape: &PadShape, p: Point) -> bool {
    let dot = Circle::new(p, 1);
    match shape {
        PadShape::Circle(c) => !c.clears_circle(dot, 0),
        PadShape::Rect(r) => !r.clears_circle(dot, 0),
        PadShape::Oval(o) => !o.clears_circle(dot, 0),
        PadShape::Polygon { polygon, .. } => !polygon.clears_circle(dot, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_amp_on_outer_one_ounce_copper_is_about_0_3_mm() {
        // KiCad's calculator: 1 A, 10 °C, 35 µm, external → 0.30 mm
        let w = ipc2221_width_nm(1.0, 10.0, 35_000, true);
        assert!((290_000..=310_000).contains(&w), "{w}");
        // an inner layer needs about 2.6 times as much
        let inner = ipc2221_width_nm(1.0, 10.0, 35_000, false);
        assert!(inner > 2 * w && inner < 3 * w, "{inner}");
    }

    /// An SMD pad at (0, 0) mm on F.Cu and a through-hole one at (10, 0)
    /// mm, joined by a 0.25 mm track that goes down to B.Cu through a via
    /// at (5, 0) mm.
    fn two_pads_via_track() -> (Board, NetId) {
        use tessera_geom::Rect;
        use tessera_model::{Layer, Net, NetClass, Pad, Track, TrackId, Via, ViaId};
        let (f, b, net) = (LayerId(0), LayerId(1), NetId(1));
        let mut board = Board::new();
        board.layers.push(Layer::copper(f, "F.Cu"));
        board.layers.push(Layer::copper(b, "B.Cu"));
        board
            .net_classes
            .insert("Default".into(), NetClass::default_placeholder());
        board.nets.insert(
            net,
            Net {
                id: net,
                name: "VIN".into(),
                net_class: "Default".into(),
            },
        );
        for (id, x) in [(1, 0), (2, 10_000_000)] {
            board.pads.push(Pad {
                id: PadId(id),
                shape: PadShape::Rect(Rect::new(Point::new(x, 0), 1_000_000, 1_000_000)),
                layers: if id == 1 { vec![f] } else { vec![f, b] },
                net,
                locked: false,
                reference: Some("J1".into()),
                number: Some(id.to_string()),
                drill_nm: None,
            });
        }
        let mid = Point::new(5_000_000, 0);
        for (id, (a, z, layer)) in [
            (Point::new(0, 0), mid, f),
            (mid, Point::new(10_000_000, 0), b),
        ]
        .into_iter()
        .enumerate()
        {
            board.tracks.push(Track {
                id: TrackId(u32::try_from(id).unwrap()),
                segment: Segment::new(a, z),
                width_nm: 250_000,
                layer,
                net,
                locked: false,
            });
        }
        board.vias.push(Via {
            id: ViaId(0),
            position: mid,
            diameter_nm: 600_000,
            drill_nm: 300_000,
            from_layer: f,
            to_layer: b,
            net,
            locked: false,
        });
        (board, net)
    }

    #[test]
    fn worst_path_sums_the_tracks_and_the_via_barrel() {
        let (board, net) = two_pads_via_track();
        let check = check_current(&board, net, 1.0, 10.0);
        let (a, b, ohms, length) = check.worst.expect("the pads are joined");
        assert_eq!((a, b), (PadId(1), PadId(2)));
        assert_eq!(length, 10_000_000);
        // 10 mm of 0.25 mm x 35 um copper at 30 C is 20.4 mOhm, the barrel ~1.2
        assert!((0.0210..0.0222).contains(&ohms), "{ohms}");
        // 1 A needs 0.30 mm on an outer layer: both tracks are too narrow
        assert_eq!(check.narrow.len(), 2);
    }

    #[test]
    fn unjoined_pads_have_no_path() {
        let (mut board, net) = two_pads_via_track();
        board.vias.clear();
        assert!(check_current(&board, net, 1.0, 10.0).worst.is_none());
    }
}
