#![forbid(unsafe_code)]

mod areas;
mod clearance;
mod current;
mod custom_rules;
mod holes;
mod violation;
mod zones;

pub use areas::{check_edge_clearance, check_keepouts, EdgeClearanceViolation, KeepoutViolation};
pub use clearance::{check_clearance, resolved_clearance_nm};
pub use current::{check_current, ipc2221_width_nm, required_widths, CurrentCheck};
pub use custom_rules::{
    check_custom_clearance, check_diff_pair_gap, check_diff_pair_uncoupled, check_disallow,
    check_hole_size, check_length, check_track_width, check_via_diameter, Bound,
    CustomClearanceViolation, CustomRuleViolation, DiffPairViolation, DisallowViolation,
    LengthViolation,
};
pub use holes::{
    check_hole_clearance, check_hole_to_hole, check_via_annular_width, AnnularWidthViolation,
    DrillRef, HoleClearanceViolation, HoleToHoleViolation,
};
pub use violation::{ClearanceViolation, ItemRef};
pub use zones::{check_zone_clearance, ZoneClearanceViolation};
