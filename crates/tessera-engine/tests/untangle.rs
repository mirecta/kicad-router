use tessera_drc::check_clearance;
use tessera_engine::route_board;
use tessera_geom::{Point, Rect};
use tessera_model::{Board, Layer, LayerId, Net, NetClass, NetId, Pad, PadId, PadShape};

const F: LayerId = LayerId(0);
const BK: LayerId = LayerId(1);
const A: NetId = NetId(1);
const B: NetId = NetId(2);

fn pad(id: u32, net: NetId, center: Point, w: i64, h: i64, layers: Vec<LayerId>) -> Pad {
    Pad {
        id: PadId(id),
        shape: PadShape::Rect(Rect::new(center, w, h)),
        layers,
        net,
        locked: false,
        reference: None,
        number: None,
        drill_nm: None,
    }
}

/// Two layers, a wall at x = 5 mm on both with two 0.8 mm gaps — one
/// track each — at y = 0 and y = 3 mm. Net A runs at y = 1.4 mm, a hair
/// nearer the y = 0 gap; net B at y = -1 mm needs that gap far more.
/// Routed in net order, A takes the y = 0 gap and B, which can't cross A
/// to the other gap on one layer, goes through on the back with two vias.
fn board_with_one_gap_for_two() -> Board {
    let mut board = Board::new();
    board.layers.push(Layer::copper(F, "F.Cu"));
    board.layers.push(Layer::copper(BK, "B.Cu"));
    let mut class = NetClass::default_placeholder();
    class.clearance_nm = 200_000;
    class.track_width_nm = 250_000;
    board.net_classes.insert("Default".to_string(), class);
    for (id, name) in [(1, "A"), (2, "B")] {
        board.nets.insert(
            NetId(id),
            Net {
                id: NetId(id),
                name: name.to_string(),
                net_class: "Default".to_string(),
            },
        );
    }
    let ends = [(A, 1_400_000), (B, -1_000_000)];
    for (k, (net, y)) in ends.into_iter().enumerate() {
        let k = u32::try_from(k).unwrap();
        board.pads.push(pad(
            10 + 2 * k,
            net,
            Point::new(0, y),
            400_000,
            400_000,
            vec![F],
        ));
        board.pads.push(pad(
            11 + 2 * k,
            net,
            Point::new(10_000_000, y),
            400_000,
            400_000,
            vec![F],
        ));
    }
    // wall pieces (y ranges, mm): [-10, -0.4], [0.4, 2.6], [3.4, 10]
    for (id, (lo, hi)) in [
        (-10_000_000, -400_000),
        (400_000, 2_600_000),
        (3_400_000, 10_000_000),
    ]
    .into_iter()
    .enumerate()
    {
        board.pads.push(pad(
            20 + u32::try_from(id).unwrap(),
            NetId::NONE,
            Point::new(5_000_000, i64::midpoint(lo, hi)),
            1_000_000,
            hi - lo,
            vec![F, BK],
        ));
    }
    board
}

fn net_vias(board: &Board, net: NetId) -> usize {
    board.vias.iter().filter(|v| v.net == net).count()
}

#[test]
fn the_net_that_needs_a_gap_more_gets_it() {
    let mut board = board_with_one_gap_for_two();
    let report = route_board(&mut board);
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(net_vias(&board, A), 0, "A goes through the other gap");
    assert_eq!(
        net_vias(&board, B),
        0,
        "B goes straight through its own gap"
    );
    assert!(check_clearance(&board).is_empty());
}
