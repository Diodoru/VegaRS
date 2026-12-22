//! Colour tables (LUTs): files that say what each colour becomes. The project
//! lists them, and events refer to them; the render layer reads them.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ids::LutId;
use crate::project::Project;

/// A table of the project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lut {
    pub id: LutId,
    /// A `.cube` file.
    pub path: PathBuf,
}

/// The table an event goes through, after its other colour effects.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LutUse {
    pub id: LutId,
    /// From 0, no effect, to 1.
    pub amount: f32,
}

impl Project {
    pub fn lut(&self, id: LutId) -> Option<&Lut> {
        self.luts.iter().find(|lut| lut.id == id)
    }

    /// The table in the file at `path`, listed now if it was not.
    pub fn add_lut(&mut self, path: PathBuf) -> LutId {
        if let Some(known) = self.luts.iter().find(|lut| lut.path == path) {
            return known.id;
        }
        let id = LutId(self.alloc_id());
        self.luts.push(Lut { id, path });
        id
    }
}
