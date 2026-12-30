use serde::{Deserialize, Serialize};

/// Identifies a board layer. Stable across a single board's lifetime; not
/// meaningful across boards (KiCad reassigns layer ordinals per-board).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LayerId(pub u32);

/// Whether a layer carries copper (and is therefore routable/an obstacle
/// source) or is non-copper (silkscreen, mask, courtyard, ...).
///
/// Only `Copper` layers matter for routing itself; non-copper layers are
/// tracked because plan §3.1 requires silk/mask clearances to be modelled
/// even though tessera never *generates* silk/mask geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayerKind {
    Copper,
    NonCopper,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    pub kind: LayerKind,
    /// Copper thickness from the board's stackup, if it gives one (KiCad's
    /// default is 35 µm, "1 oz").
    #[serde(default)]
    pub copper_thickness_nm: Option<i64>,
}

/// KiCad's default copper thickness, for a layer the stackup says nothing
/// about.
pub const DEFAULT_COPPER_THICKNESS_NM: i64 = 35_000;

impl Layer {
    #[must_use]
    pub fn copper(id: LayerId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            kind: LayerKind::Copper,
            copper_thickness_nm: None,
        }
    }

    /// The copper thickness, or [`DEFAULT_COPPER_THICKNESS_NM`].
    #[must_use]
    pub fn thickness_nm(&self) -> i64 {
        self.copper_thickness_nm
            .unwrap_or(DEFAULT_COPPER_THICKNESS_NM)
    }
}
