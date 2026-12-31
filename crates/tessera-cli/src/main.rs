#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tessera_model::Plane;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("route") {
        route_command(&args[2..])
    } else if args.get(1).map(String::as_str) == Some("current") {
        current_command(&args[2..])
    } else {
        eprintln!(
            "Usage: tessera-cli route [--plane LAYER=NET]... [--no-pours] [--track-net NET]... [--hard-fill NET]... [--keep-vias] [--no-zone-planes] [--via-in-pad] [--current NET=AMPS]... [--temp-rise C] [--reroutable-from ORIGINAL.kicad_pcb] [--new-items FILE.json] <input.kicad_pcb> <output.kicad_pcb>"
        );
        eprintln!(
            "       tessera-cli current --current NET=AMPS... [--temp-rise C] <board.kicad_pcb>"
        );
        std::process::exit(2);
    }
}

/// `tessera-cli current --current NET=AMPS... [--temp-rise C] <board>`:
/// the `--current` report of `route` for a board as it is (routed by hand
/// or earlier), without routing anything: width needed per layer and
/// routed, resistance and voltage drop of the worst pad-to-pad path, and
/// tracks narrower than needed.
fn current_command(args: &[String]) -> Result<()> {
    let mut currents = Vec::new();
    let mut temp_rise_c = DEFAULT_TEMP_RISE_C;
    let mut input = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--current" {
            let spec = rest.next().context("--current needs NET=AMPS")?;
            let (net, amps) = spec
                .rsplit_once('=')
                .with_context(|| format!("--current {spec}: expected NET=AMPS"))?;
            let amps: f64 = amps
                .parse()
                .ok()
                .filter(|a: &f64| *a > 0.0)
                .with_context(|| format!("--current {spec}: AMPS must be a positive number"))?;
            currents.push((net.to_string(), amps));
        } else if arg == "--temp-rise" {
            let value = rest.next().context("--temp-rise needs degrees C")?;
            temp_rise_c = value
                .parse()
                .ok()
                .filter(|t: &f64| *t > 0.0)
                .with_context(|| format!("--temp-rise {value}: expected a positive number"))?;
        } else if input.is_none() && !arg.starts_with("--") {
            input = Some(arg);
        } else {
            anyhow::bail!("current: unexpected argument {arg}");
        }
    }
    let input = PathBuf::from(input.context("current: no board given")?);
    anyhow::ensure!(
        !currents.is_empty(),
        "current: give at least one --current NET=AMPS"
    );
    let text =
        fs::read_to_string(&input).with_context(|| format!("reading {}", input.display()))?;
    let pro_text = fs::read_to_string(input.with_extension("kicad_pro")).ok();
    let board = tessera_io_kicad::parser::parse_board(&text, pro_text.as_deref())
        .with_context(|| format!("parsing {}", input.display()))?
        .board;
    let mut nets = Vec::new();
    for (name, amps) in &currents {
        let net = board
            .nets
            .values()
            .find(|n| &n.name == name)
            .with_context(|| format!("--current: no net named {name}"))?
            .id;
        nets.push((net, *amps));
    }
    print_currents(&board, &nets, temp_rise_c);
    Ok(())
}

/// `tessera-cli route <input.kicad_pcb> <output.kicad_pcb>`: ingest,
/// route every unrouted net, commit, write out. The output is your
/// *original* file's own text with only the newly-routed tracks/vias
/// spliced in (`tessera_io_kicad::commit::splice_new_geometry`) — copper
/// pours, board outline, silkscreen, everything else survives byte-for-
/// byte untouched, since routing never modifies anything except adding
/// new copper for previously-unrouted nets. A companion
/// `<input-stem>.kicad_pro` is read if present (for net-class clearance/
/// width, per ADR-0002) and copied unchanged to the output path — this
/// tool never modifies project settings, so there's nothing to
/// regenerate.
///
/// `--plane LAYER=NET` (repeatable, e.g. `--plane In1.Cu=+3.3V --plane
/// In2.Cu=GND`) reserves a copper layer as that net's plane: no signal is
/// routed on it, the net's surface pads get a short fanout via into it, and
/// if no zone of that net covers the layer yet an unfilled board-sized one
/// is added (fill it in KiCad with B).
///
/// A net with a copper zone (pour) is left to it, the way a designer
/// pours GND: pads on the pour layer connect through their thermals, the
/// rest get a fanout via into it, and no tracks are routed for it. KiCad
/// must refill the zones afterwards; if a pour ends up split into islands
/// by the new routing, rerun with `--track-net NET` to route that net as
/// tracks instead, or `--no-pours` for every net.
///
/// Zone fills block nothing: a fill is derived data, refilled around the
/// new copper afterwards (what "Unfill All" before routing does by hand in
/// KiCad). They still show which pads a pour already joins. Route, refill,
/// route again joins the pour islands the first pass cut off.
/// `--hard-fill NET` (repeatable) protects that net's fills instead: new
/// copper keeps the zone clearance from them, so a finished pour (e.g. a
/// buck converter's switch node) isn't carved up. A keepout rule area over
/// the pour does the same from the board itself. `--soft-fill NET`, the
/// old opt-in for the default, is accepted and ignored.
///
/// The user's stitching vias (free vias of a pour or plane net that no
/// track touches and no pad covers) step aside while routing: they are
/// put back where they were if that's still free, else at the nearest free
/// spot inside the same pour, and reported as moved or dropped.
/// `--keep-vias` keeps every via where it is (thermal vias, via fences).
///
/// New vias stay out of SMD pads; `--via-in-pad` allows them there (for a
/// board fabbed with filled, capped vias).
///
/// An inner layer not given as a `--plane` whose zones are of one net and
/// cover at least 80 % of the board is taken as that net's plane;
/// `--no-zone-planes` routes on such layers instead.
///
/// `--current NET=AMPS` (repeatable) routes that net as wide as IPC-2221
/// asks for the current on the most demanding signal layer, with
/// `--temp-rise C` (default 10) and the stackup's copper thickness, never
/// narrower than its class; it then reports the resistance and voltage
/// drop of the net's worst pad-to-pad path, and tracks narrower than
/// needed (`current:` / `current warning:` lines).
///
/// `--reroutable-from ORIGINAL.kicad_pcb`, for such a later pass: every
/// track and via of the input that isn't in the original is the router's
/// own earlier output, and rip-up may take it out and route its net again
/// (it's removed from the written file). The original's copper is never
/// touched.
fn route_command(args: &[String]) -> Result<()> {
    let args = parse_route_args(args)?;
    let input_path = PathBuf::from(args.input);
    let output_path = PathBuf::from(args.output);
    let new_items = args.new_items;

    let pcb_text = fs::read_to_string(&input_path)
        .with_context(|| format!("reading {}", input_path.display()))?;
    let pro_path = input_path.with_extension("kicad_pro");
    let pro_text = fs::read_to_string(&pro_path).ok();

    let parsed = tessera_io_kicad::parser::parse_board(&pcb_text, pro_text.as_deref())
        .with_context(|| format!("parsing {}", input_path.display()))?;
    for warning in &parsed.warnings {
        eprintln!("warning: {warning}");
    }

    let mut board = parsed.board;
    let dru_path = input_path.with_extension("kicad_dru");
    let dru_text = fs::read_to_string(&dru_path).ok();
    if let Some(text) = &dru_text {
        apply_custom_rules(&mut board, text)?;
    }
    let currents = set_up(&mut board, &args, pro_text.as_deref())?;
    let original_tracks = board.tracks.clone();
    let original_vias = board.vias.clone();

    let report = tessera_engine::route_board(&mut board);
    print_report(&board, &report);
    print_currents(&board, &currents, args.temp_rise_c);

    let changes = changes(&original_tracks, &original_vias, &board);
    let pcb_text = rip_out(&pcb_text, &board, &changes)?;
    let Changes {
        new_tracks,
        new_vias,
        removed_tracks,
        removed_vias,
    } = changes;
    let (new_tracks, new_vias) = (&new_tracks[..], &new_vias[..]);
    let new_planes: Vec<Plane> = board
        .planes
        .iter()
        .filter(|p| {
            !board
                .copper_zones
                .iter()
                .any(|z| z.net == p.net && z.layers.contains(&p.layer))
        })
        .copied()
        .collect();
    if !new_planes.is_empty() && board.outline.is_none() {
        bail!("can't add plane zones: the board outline couldn't be read");
    }

    let out_pcb = tessera_io_kicad::commit::splice_new_geometry(
        &pcb_text,
        &board,
        new_tracks,
        new_vias,
        &new_planes,
    )
    .context("could not splice new routing into the input file's own text")?;
    if !new_planes.is_empty() {
        eprintln!(
            "added {} unfilled plane zone(s) — fill them in KiCad (B)",
            new_planes.len()
        );
    }
    fs::write(&output_path, out_pcb)
        .with_context(|| format!("writing {}", output_path.display()))?;
    if let Some(path) = new_items {
        let json = new_items_json(
            &board,
            (new_tracks, new_vias),
            (&removed_tracks, &removed_vias),
            &new_planes,
        )?;
        fs::write(path, json).with_context(|| format!("writing {path}"))?;
    }

    write_project_files(&output_path, pro_text.as_deref(), dru_text.as_deref())
}

/// The input's project settings and custom rules, unchanged, next to the
/// output board.
fn write_project_files(
    output_path: &Path,
    pro_text: Option<&str>,
    dru_text: Option<&str>,
) -> Result<()> {
    if let Some(text) = dru_text {
        let out_dru = output_path.with_extension("kicad_dru");
        fs::write(&out_dru, text).with_context(|| format!("writing {}", out_dru.display()))?;
    }
    let out_pro_path = output_path.with_extension("kicad_pro");
    if let Some(pro_text) = pro_text {
        fs::write(&out_pro_path, pro_text)
            .with_context(|| format!("writing {}", out_pro_path.display()))?;
        println!(
            "wrote {} and {}",
            output_path.display(),
            out_pro_path.display()
        );
    } else {
        println!(
            "wrote {} (no input .kicad_pro found, so none was written)",
            output_path.display()
        );
    }
    Ok(())
}

fn print_report(board: &tessera_model::Board, report: &tessera_engine::RouteReport) {
    eprintln!(
        "routed {} net(s); {} failed; {} skipped",
        report.routed,
        report.failed.len(),
        report.skipped.len()
    );
    if !board.pour_nets.is_empty() {
        let names: Vec<&str> = board
            .pour_nets
            .iter()
            .filter_map(|n| board.nets.get(n).map(|n| n.name.as_str()))
            .collect();
        eprintln!("left to their copper pours: {}", names.join(", "));
    }
    if !board.planes.is_empty() || !board.pour_nets.is_empty() {
        eprintln!(
            "plane fanouts: {} pad(s) connected; {} could not be",
            report.fanouts,
            report.fanout_failed.len()
        );
    }
    if report.island_stitches > 0 {
        eprintln!("isolated pour islands joined: {}", report.island_stitches);
    }
    #[allow(clippy::cast_precision_loss)]
    let at = |p: tessera_geom::Point| format!("({:.3}, {:.3})", p.x as f64 / 1e6, p.y as f64 / 1e6);
    let net_name =
        |net: &tessera_model::NetId| board.nets.get(net).map_or("?", |n| n.name.as_str());
    for (net, from, to) in &report.moved_vias {
        eprintln!("moved via: {} {} -> {}", net_name(net), at(*from), at(*to));
    }
    for (net, from) in &report.dropped_vias {
        eprintln!("dropped via: {} {}", net_name(net), at(*from));
    }
    for note in &report.skipped {
        eprintln!("skipped: {note}");
    }
    if !report.failed.is_empty() {
        eprintln!("failed to route nets: {:?}", report.failed);
        if report.routed == 0 {
            eprintln!("nothing routed: {}", blocked_copper(board));
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let mm = |p: (i64, i64)| format!("({:.3}, {:.3})", p.0 as f64 / 1e6, p.1 as f64 / 1e6);
    for (net, a, b) in &report.failed_links {
        let name = board.nets.get(net).map_or("?", |n| n.name.as_str());
        eprintln!("unrouted: {name} {} -> {}", mm((a.x, a.y)), mm((b.x, b.y)));
    }
    for (net, a, b) in &report.via_in_pad_would_route {
        let name = board.nets.get(net).map_or("?", |n| n.name.as_str());
        eprintln!(
            "routes with a via in an SMD pad (--via-in-pad): {name} {} -> {}",
            mm((a.x, a.y)),
            mm((b.x, b.y))
        );
    }
}

/// A polygon's area (shoelace), nm².
#[allow(clippy::cast_precision_loss)]
fn area(polygon: &tessera_geom::Polygon) -> f64 {
    let v = &polygon.vertices;
    let twice: f64 = (0..v.len())
        .map(|i| {
            let (a, b) = (v[i], v[(i + 1) % v.len()]);
            a.x as f64 * b.y as f64 - b.x as f64 * a.y as f64
        })
        .sum();
    twice.abs() / 2.0
}

/// The share of the board an inner layer's zones of one net must cover
/// for that layer to be taken as the net's plane.
const ZONE_PLANE_SHARE: f64 = 0.8;

/// Each inner copper layer not given as a `--plane` whose zones are all of
/// one net and cover at least [`ZONE_PLANE_SHARE`] of the board becomes
/// that net's plane: a board drawn with a GND zone over all of In1.Cu
/// means a GND plane there, not a layer to route signals through.
/// Returns (layer, net, share) of each.
fn add_zone_planes(board: &mut tessera_model::Board) -> Vec<(String, String, f64)> {
    let Some(outline) = &board.outline else {
        return Vec::new();
    };
    let board_area = area(outline);
    if board_area <= 0.0 {
        return Vec::new();
    }
    let inner: Vec<tessera_model::LayerId> = board
        .layers
        .iter()
        .skip(1)
        .take(board.layers.len().saturating_sub(2))
        .map(|l| l.id)
        .collect();
    let mut added = Vec::new();
    for layer in inner {
        if board.planes.iter().any(|p| p.layer == layer) {
            continue;
        }
        let zones: Vec<&tessera_model::CopperZone> = board
            .copper_zones
            .iter()
            .filter(|z| z.layers.contains(&layer))
            .collect();
        let Some(net) = zones.first().map(|z| z.net) else {
            continue;
        };
        if net.is_none() || zones.iter().any(|z| z.net != net) {
            continue;
        }
        let share = zones
            .iter()
            .filter_map(|z| z.outline.as_ref())
            .map(|o| area(o) / board_area)
            .sum::<f64>()
            .min(1.0);
        if share >= ZONE_PLANE_SHARE {
            board.planes.push(Plane { layer, net });
            let name = |id| {
                board
                    .layers
                    .iter()
                    .find(|l| l.id == id)
                    .map_or("?".to_string(), |l| l.name.clone())
            };
            added.push((name(layer), board.nets[&net].name.clone(), share));
        }
    }
    added
}

/// Why a run that routed nothing may have failed: the share of each
/// routing layer that protected fills (`--hard-fill`) and track keepouts
/// cover, the obstacles a caller can lift.
fn blocked_copper(board: &tessera_model::Board) -> String {
    let Some(outline) = &board.outline else {
        return "no board outline".to_string();
    };
    let board_area = area(outline);
    let covered: Vec<String> = board
        .layers
        .iter()
        .filter(|l| l.kind == tessera_model::LayerKind::Copper)
        .filter(|l| !board.planes.iter().any(|p| p.layer == l.id))
        .filter_map(|l| {
            let fills: f64 = board
                .zone_fills
                .iter()
                .filter(|f| f.layer == l.id && board.hard_fill_nets.contains(&f.net))
                .map(|f| area(&f.polygon))
                .sum();
            let keepouts: f64 = board
                .rule_areas
                .iter()
                .filter(|a| !a.keepout.tracks_allowed && a.layers.contains(&l.id))
                .map(|a| area(&a.outline))
                .sum();
            let share = ((fills + keepouts) / board_area).min(1.0);
            (share >= 0.5).then(|| format!("{} {:.0}%", l.name, share * 100.0))
        })
        .collect();
    if covered.is_empty() {
        "no routing layer is mostly covered by protected fills or keepouts; see the unrouted links"
            .to_string()
    } else {
        format!(
            "protected fills (--hard-fill) and track keepouts cover {}",
            covered.join(", ")
        )
    }
}

/// What a pass added, and what of the input's (reroutable) copper rip-up
/// took out.
struct Changes {
    new_tracks: Vec<tessera_model::Track>,
    new_vias: Vec<tessera_model::Via>,
    removed_tracks: Vec<tessera_model::Track>,
    removed_vias: Vec<tessera_model::Via>,
}

/// `pcb_text` without the copper rip-up took out of it.
fn rip_out(pcb_text: &str, board: &tessera_model::Board, changes: &Changes) -> Result<String> {
    let (text, removed) = tessera_io_kicad::commit::remove_geometry(
        pcb_text,
        board,
        &changes.removed_tracks,
        &changes.removed_vias,
    );
    let expected = changes.removed_tracks.len() + changes.removed_vias.len();
    if removed != expected {
        bail!("rip-up removed {expected} item(s) but only {removed} were found in the file");
    }
    if removed > 0 {
        eprintln!("ripped up and rerouted {removed} item(s) of earlier passes");
    }
    Ok(text)
}

/// Reads the project's `.kicad_dru` custom rules into what routing uses
/// (see `tessera_io_kicad::dru_route`), reporting rules it can't apply.
fn apply_custom_rules(board: &mut tessera_model::Board, text: &str) -> Result<()> {
    let parsed = tessera_io_kicad::dru::parse_design_rules(text).context("parsing .kicad_dru")?;
    for warning in &parsed.warnings {
        eprintln!("warning: .kicad_dru: {warning}");
    }
    let (overrides, notes) =
        tessera_io_kicad::dru_route::routing_overrides(board, &parsed.design_rules);
    for note in &notes {
        eprintln!("note: {note}");
    }
    let n = overrides.clearance_nm.len() + overrides.track_width_nm.len() + overrides.via_nm.len();
    if n > 0 {
        eprintln!(
            "custom rules: {} net-pair clearance(s), {} track width(s), {} via size(s) applied",
            overrides.clearance_nm.len(),
            overrides.track_width_nm.len(),
            overrides.via_nm.len()
        );
    }
    board.overrides = overrides;
    Ok(())
}

fn set_hard_fills(board: &mut tessera_model::Board, names: &[&String]) -> Result<()> {
    for name in names {
        let net = board
            .nets
            .values()
            .find(|n| &&n.name == name)
            .with_context(|| format!("--hard-fill: no net named {name}"))?
            .id;
        board.hard_fill_nets.push(net);
    }
    Ok(())
}

/// [`Changes`] from the input's items to `board`'s — by id: ids are never
/// reused.
fn changes(
    tracks: &[tessera_model::Track],
    vias: &[tessera_model::Via],
    board: &tessera_model::Board,
) -> Changes {
    let missing_tracks = |from: &[tessera_model::Track], to: &[tessera_model::Track]| {
        from.iter()
            .filter(|t| !to.iter().any(|o| o.id == t.id))
            .cloned()
            .collect()
    };
    let missing_vias = |from: &[tessera_model::Via], to: &[tessera_model::Via]| {
        from.iter()
            .filter(|v| !to.iter().any(|o| o.id == v.id))
            .cloned()
            .collect()
    };
    Changes {
        new_tracks: missing_tracks(&board.tracks, tracks),
        new_vias: missing_vias(&board.vias, vias),
        removed_tracks: missing_tracks(tracks, &board.tracks),
        removed_vias: missing_vias(vias, &board.vias),
    }
}

/// A `--plane LAYER=NET` argument, as names.
type PlaneArg = (String, String);

#[allow(clippy::struct_excessive_bools)] // one per command-line switch
struct RouteArgs<'a> {
    input: &'a String,
    output: &'a String,
    planes: Vec<PlaneArg>,
    no_pours: bool,
    hard_fills: Vec<&'a String>,
    keep_vias: bool,
    track_nets: Vec<&'a String>,
    new_items: Option<&'a String>,
    reroutable_from: Option<&'a String>,
    currents: Vec<(String, f64)>,
    temp_rise_c: f64,
    zone_planes: bool,
    via_in_pad: bool,
}

/// `[--plane LAYER=NET]... [--new-items FILE] <input> <output>`.
fn parse_route_args(args: &[String]) -> Result<RouteArgs<'_>> {
    let mut plane_args = Vec::new();
    let mut new_items = None;
    let mut no_pours = false;
    let mut hard_fills = Vec::new();
    let mut keep_vias = false;
    let mut track_nets = Vec::new();
    let mut reroutable_from = None;
    let mut currents = Vec::new();
    let mut temp_rise_c = DEFAULT_TEMP_RISE_C;
    let mut zone_planes = true;
    let mut via_in_pad = false;
    let mut positional = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--new-items" {
            new_items = Some(rest.next().context("--new-items needs a file path")?);
        } else if arg == "--hard-fill" {
            hard_fills.push(rest.next().context("--hard-fill needs a net name")?);
        } else if arg == "--soft-fill" {
            rest.next().context("--soft-fill needs a net name")?;
        } else if arg == "--reroutable-from" {
            reroutable_from = Some(
                rest.next()
                    .context("--reroutable-from needs the original .kicad_pcb")?,
            );
        } else if arg == "--current" {
            let spec = rest.next().context("--current needs NET=AMPS")?;
            let (net, amps) = spec
                .rsplit_once('=')
                .with_context(|| format!("--current {spec}: expected NET=AMPS"))?;
            let amps: f64 = amps
                .parse()
                .ok()
                .filter(|a: &f64| *a > 0.0)
                .with_context(|| format!("--current {spec}: AMPS must be a positive number"))?;
            currents.push((net.to_string(), amps));
        } else if arg == "--temp-rise" {
            let value = rest.next().context("--temp-rise needs degrees C")?;
            temp_rise_c = value
                .parse()
                .ok()
                .filter(|t: &f64| *t > 0.0)
                .with_context(|| format!("--temp-rise {value}: expected a positive number"))?;
        } else if arg == "--via-in-pad" {
            via_in_pad = true;
        } else if arg == "--no-zone-planes" {
            zone_planes = false;
        } else if arg == "--keep-vias" {
            keep_vias = true;
        } else if arg == "--no-pours" {
            no_pours = true;
        } else if arg == "--track-net" {
            track_nets.push(rest.next().context("--track-net needs a net name")?);
        } else if arg == "--plane" {
            let spec = rest.next().context("--plane needs LAYER=NET")?;
            let (layer, net) = spec
                .split_once('=')
                .with_context(|| format!("--plane {spec}: expected LAYER=NET"))?;
            plane_args.push((layer.to_string(), net.to_string()));
        } else {
            positional.push(arg);
        }
    }
    let [input, output] = positional[..] else {
        bail!("route requires exactly two file arguments: <input.kicad_pcb> <output.kicad_pcb>");
    };
    Ok(RouteArgs {
        input,
        output,
        planes: plane_args,
        no_pours,
        hard_fills,
        keep_vias,
        track_nets,
        new_items,
        reroutable_from,
        currents,
        temp_rise_c,
        zone_planes,
        via_in_pad,
    })
}

/// The route arguments applied to `board`: planes (given, then from
/// zones), protected fills, via handling, current widths, pour nets and
/// reroutable copper. Returns the `--current` nets.
fn set_up(
    board: &mut tessera_model::Board,
    args: &RouteArgs,
    pro_text: Option<&str>,
) -> Result<Vec<(tessera_model::NetId, f64)>> {
    add_planes(board, &args.planes)?;
    if args.zone_planes {
        for (layer, net, share) in add_zone_planes(board) {
            eprintln!(
                "plane from zone: {layer}={net} (its zone covers {:.0}% of the board; --no-zone-planes to route on it)",
                share * 100.0
            );
        }
    }
    set_hard_fills(board, &args.hard_fills)?;
    board.fixed_vias = args.keep_vias;
    board.via_in_pad = args.via_in_pad;
    let currents = set_current_widths(board, &args.currents, args.temp_rise_c)?;
    if !args.no_pours {
        set_pour_nets(board, &args.track_nets)?;
    }
    if let Some(base) = args.reroutable_from {
        mark_reroutable(board, base, pro_text)?;
    }
    Ok(currents)
}

/// `--temp-rise` unless given: the usual design point for a signal board.
const DEFAULT_TEMP_RISE_C: f64 = 10.0;

/// Widens each `--current` net to what its current needs on the most
/// demanding signal layer (IPC-2221), never below its class width;
/// returns the nets with their currents.
fn set_current_widths(
    board: &mut tessera_model::Board,
    currents: &[(String, f64)],
    temp_rise_c: f64,
) -> Result<Vec<(tessera_model::NetId, f64)>> {
    let mut nets = Vec::new();
    for (name, amps) in currents {
        let net = board
            .nets
            .values()
            .find(|n| &n.name == name)
            .with_context(|| format!("--current: no net named {name}"))?
            .id;
        let needed = tessera_drc::required_widths(board, *amps, temp_rise_c)
            .into_iter()
            .map(|(_, w)| w)
            .max()
            .unwrap_or(0);
        let class = board.track_width_for(net).unwrap_or(0);
        if needed > class {
            board.overrides.track_width_nm.insert(net, needed);
        }
        nets.push((net, *amps));
    }
    Ok(nets)
}

/// One line per `--current` net: the width it needs and got, and the
/// resistance and voltage drop of its worst pad-to-pad path; another for
/// tracks narrower than needed (the user's own, or necks out of
/// fine-pitch pads).
#[allow(clippy::cast_precision_loss)]
fn print_currents(
    board: &tessera_model::Board,
    currents: &[(tessera_model::NetId, f64)],
    temp_rise_c: f64,
) {
    let mm = |nm: i64| format!("{:.2}", nm as f64 / 1e6);
    let layer_name = |id| {
        board
            .layers
            .iter()
            .find(|l| l.id == id)
            .map_or("?", |l| l.name.as_str())
    };
    let pad_name = |id| {
        board.pads.iter().find(|p| p.id == id).map_or_else(
            || "?".to_string(),
            |p| {
                format!(
                    "{}.{}",
                    p.reference.as_deref().unwrap_or("?"),
                    p.number.as_deref().unwrap_or("?")
                )
            },
        )
    };
    for &(net, amps) in currents {
        let name = board.nets.get(&net).map_or("?", |n| n.name.as_str());
        let check = tessera_drc::check_current(board, net, amps, temp_rise_c);
        let needs: Vec<String> = check
            .required
            .iter()
            .map(|(l, w)| format!("{} {} mm", layer_name(*l), mm(*w)))
            .collect();
        let widths = board
            .tracks
            .iter()
            .filter(|t| t.net == net)
            .map(|t| t.width_nm);
        let routed = match (widths.clone().min(), widths.max()) {
            (Some(lo), Some(hi)) if lo != hi => format!("{}-{}", mm(lo), mm(hi)),
            (Some(w), _) => mm(w),
            _ => format!(
                "{} (no tracks)",
                mm(board.track_width_for(net).unwrap_or(0))
            ),
        };
        let path = match check.worst {
            Some((a, b, ohms, length)) => format!(
                "; worst path {} -> {}: {} mm, {:.1} mOhm, {:.0} mV",
                pad_name(a),
                pad_name(b),
                mm(length),
                ohms * 1e3,
                ohms * amps * 1e3
            ),
            None if board.is_plane_net(net)
                || board.is_pour_net(net)
                || board.zone_fills.iter().any(|f| f.net == net) =>
            {
                "; carried by its pour".to_string()
            }
            None => String::new(),
        };
        eprintln!(
            "current: {name} {amps} A ({temp_rise_c} C rise) needs {}; routed at {routed} mm{path}",
            needs.join(", ")
        );
        if let Some((segment, layer, w)) = check.narrow.iter().min_by_key(|(_, _, w)| *w) {
            #[allow(clippy::cast_precision_loss)]
            let at = |p: tessera_geom::Point| {
                format!("({:.3}, {:.3})", p.x as f64 / 1e6, p.y as f64 / 1e6)
            };
            eprintln!(
                "current warning: {name} has {} track(s) narrower than needed, narrowest {} mm on {} at {}",
                check.narrow.len(),
                mm(*w),
                layer_name(*layer),
                at(segment.a)
            );
        }
    }
}

/// Marks every track and via of `board` that isn't in the `base` board
/// file (the user's original, before any routing pass) as reroutable: it's
/// the router's own earlier output, which rip-up may take out again.
fn mark_reroutable(
    board: &mut tessera_model::Board,
    base: &str,
    pro_text: Option<&str>,
) -> Result<()> {
    let text = fs::read_to_string(base).with_context(|| format!("reading {base}"))?;
    let base = tessera_io_kicad::parser::parse_board(&text, pro_text)
        .with_context(|| format!("parsing {base}"))?
        .board;
    let layer =
        |b: &tessera_model::Board, id| b.layers.iter().find(|l| l.id == id).map(|l| l.name.clone());
    let same_track = |t: &tessera_model::Track, o: &tessera_model::Track| {
        let ends = (t.segment.a == o.segment.a && t.segment.b == o.segment.b)
            || (t.segment.a == o.segment.b && t.segment.b == o.segment.a);
        ends && t.width_nm == o.width_nm && layer(board, t.layer) == layer(&base, o.layer)
    };
    board.reroutable_tracks = board
        .tracks
        .iter()
        .filter(|t| !base.tracks.iter().any(|o| same_track(t, o)))
        .map(|t| t.id)
        .collect();
    board.reroutable_vias = board
        .vias
        .iter()
        .filter(|v| {
            !base
                .vias
                .iter()
                .any(|o| o.position == v.position && o.diameter_nm == v.diameter_nm)
        })
        .map(|v| v.id)
        .collect();
    Ok(())
}

/// Every net with a copper zone that isn't filled yet becomes a pour net,
/// except planes (already handled) and the `--track-net` ones. A filled
/// pour is real copper instead: its islands are checked for what they
/// join, and only the gaps are routed (see `find_unrouted_connections`).
fn set_pour_nets(board: &mut tessera_model::Board, track_nets: &[&String]) -> Result<()> {
    for name in track_nets {
        if !board.nets.values().any(|n| &&n.name == name) {
            bail!("--track-net: no net named {name}");
        }
    }
    board.pour_nets = board
        .zone_nets()
        .into_iter()
        .filter(|n| !board.is_plane_net(*n))
        .filter(|n| !board.zone_fills.iter().any(|f| f.net == *n))
        .filter(|n| !track_nets.iter().any(|t| board.nets[n].name == **t))
        .collect();
    Ok(())
}

fn add_planes(board: &mut tessera_model::Board, plane_args: &[PlaneArg]) -> Result<()> {
    for (layer_name, net_name) in plane_args {
        let layer = board
            .layers
            .iter()
            .find(|l| &l.name == layer_name)
            .with_context(|| format!("--plane: no copper layer named {layer_name}"))?
            .id;
        let net = board
            .nets
            .values()
            .find(|n| &n.name == net_name)
            .with_context(|| format!("--plane: no net named {net_name}"))?
            .id;
        board.planes.push(Plane { layer, net });
    }
    Ok(())
}

/// The newly added items as JSON (board coordinates in nanometres, layers
/// and nets by name) — what the KiCad plugin creates in the open board.
/// The `--new-items` file: what this pass added — and, under
/// `--reroutable-from`, what of earlier passes' copper it ripped up.
fn new_items_json(
    board: &tessera_model::Board,
    (tracks, vias): (&[tessera_model::Track], &[tessera_model::Via]),
    (removed_tracks, removed_vias): (&[tessera_model::Track], &[tessera_model::Via]),
    planes: &[Plane],
) -> Result<String> {
    let layer_name = |id| {
        board
            .layers
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.name.clone())
            .context("an item on an unknown layer")
    };
    let net_name = |id| {
        board
            .nets
            .get(&id)
            .map(|n| n.name.clone())
            .context("an item on an unknown net")
    };
    let track_list = |tracks: &[tessera_model::Track]| {
        tracks
            .iter()
            .map(|t| {
                Ok(serde_json::json!({
                    "start": [t.segment.a.x, t.segment.a.y],
                    "end": [t.segment.b.x, t.segment.b.y],
                    "width": t.width_nm,
                    "layer": layer_name(t.layer)?,
                    "net": net_name(t.net)?,
                }))
            })
            .collect::<Result<Vec<_>>>()
    };
    let via_list = |vias: &[tessera_model::Via]| {
        vias.iter()
            .map(|v| {
                Ok(serde_json::json!({
                    "position": [v.position.x, v.position.y],
                    "diameter": v.diameter_nm,
                    "drill": v.drill_nm,
                    "net": net_name(v.net)?,
                }))
            })
            .collect::<Result<Vec<_>>>()
    };
    let outline: Vec<[i64; 2]> = board
        .outline
        .as_ref()
        .map_or_default(|o| o.vertices.iter().map(|p| [p.x, p.y]).collect());
    let zones = planes
        .iter()
        .map(|p| {
            let clearance = board
                .net_class_for(p.net)
                .map(|c| c.clearance_nm)
                .context("a plane on a net without a class")?;
            Ok(serde_json::json!({
                "net": net_name(p.net)?,
                "layer": layer_name(p.layer)?,
                "outline": outline,
                "clearance": clearance,
                "min_thickness": tessera_io_kicad::commit::PLANE_MIN_THICKNESS_NM,
                "thermal_gap": tessera_io_kicad::commit::PLANE_THERMAL_GAP_NM,
                "thermal_bridge_width": tessera_io_kicad::commit::PLANE_THERMAL_BRIDGE_NM,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(serde_json::to_string_pretty(&serde_json::json!({
        "tracks": track_list(tracks)?,
        "vias": via_list(vias)?,
        "removed_tracks": track_list(removed_tracks)?,
        "removed_vias": via_list(removed_vias)?,
        "zones": zones,
    }))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_geom::{Point, Polygon};
    use tessera_model::{Board, CopperZone, Layer, LayerId, Net, NetClass, NetId};

    fn square(half: i64) -> Polygon {
        Polygon::new(vec![
            Point::new(-half, -half),
            Point::new(half, -half),
            Point::new(half, half),
            Point::new(-half, half),
        ])
    }

    /// Four layers, a 20 mm board; GND over all of In1.Cu, +3V3 over a
    /// quarter of In2.Cu.
    fn four_layers() -> Board {
        let mut board = Board::new();
        for (id, name) in [(0, "F.Cu"), (1, "In1.Cu"), (2, "In2.Cu"), (3, "B.Cu")] {
            board.layers.push(Layer::copper(LayerId(id), name));
        }
        board
            .net_classes
            .insert("Default".into(), NetClass::default_placeholder());
        for (id, name) in [(1, "GND"), (2, "+3V3")] {
            board.nets.insert(
                NetId(id),
                Net {
                    id: NetId(id),
                    name: name.into(),
                    net_class: "Default".into(),
                },
            );
        }
        board.outline = Some(square(10_000_000));
        for (net, layer, half) in [(1, 1, 10_000_000), (2, 2, 5_000_000)] {
            board.copper_zones.push(CopperZone {
                net: NetId(net),
                layers: vec![LayerId(layer)],
                outline: Some(square(half)),
                thermal_gap_nm: 0,
                thermal_bridge_nm: 0,
                min_thickness_nm: 0,
            });
        }
        board
    }

    #[test]
    fn an_inner_layer_poured_all_over_with_one_net_is_its_plane() {
        let mut board = four_layers();
        let added = add_zone_planes(&mut board);
        assert_eq!(added.len(), 1, "{added:?}");
        assert_eq!(
            (added[0].0.as_str(), added[0].1.as_str()),
            ("In1.Cu", "GND")
        );
        assert_eq!(
            board.planes,
            vec![Plane {
                layer: LayerId(1),
                net: NetId(1)
            }]
        );
    }

    #[test]
    fn a_layer_given_as_a_plane_or_shared_by_two_nets_is_left_alone() {
        let mut board = four_layers();
        board.planes.push(Plane {
            layer: LayerId(1),
            net: NetId(2),
        });
        board.copper_zones[1].outline = Some(square(10_000_000));
        board.copper_zones.push(CopperZone {
            net: NetId(1),
            layers: vec![LayerId(2)],
            outline: Some(square(1_000_000)),
            thermal_gap_nm: 0,
            thermal_bridge_nm: 0,
            min_thickness_nm: 0,
        });
        assert!(add_zone_planes(&mut board).is_empty());
    }
}
