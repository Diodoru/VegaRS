//! Timeline markers and regions.

use serde::{Deserialize, Serialize};

use crate::ids::{MarkerId, RegionId};
use crate::time::Time;

/// A numbered point on the timeline (`M` key, recalled with `1`..`0`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: MarkerId,
    /// Display number, starting at 1 and unique among markers.
    pub number: u32,
    pub time: Time,
    pub label: String,
}

/// A numbered time range on the timeline (`R` key).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub id: RegionId,
    /// Display number, starting at 1 and unique among regions.
    pub number: u32,
    pub start: Time,
    pub end: Time,
    pub label: String,
}

/// Smallest number >= 1 not present in `used`.
pub(crate) fn next_free_number(used: impl Iterator<Item = u32>) -> u32 {
    let used: Vec<u32> = used.collect();
    (1..).find(|n| !used.contains(n)).expect("u32 range exhausted")
}
