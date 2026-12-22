//! Strongly typed identifiers. All ids come from a single per-project counter
//! (see `Project::alloc_id`), so they are unique across kinds and stable
//! across save/load.

use std::fmt;

use serde::{Deserialize, Serialize};

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(pub u64);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}#{}", stringify!($name), self.0)
            }
        }
    };
}

define_id!(
    /// A track of the timeline.
    TrackId
);
define_id!(
    /// An event (clip) placed on a track.
    EventId
);
define_id!(
    /// A group linking events that move and split together.
    GroupId
);
define_id!(
    /// A media file referenced by the project.
    MediaId
);
define_id!(
    /// A colour table (LUT) used by the project.
    LutId
);
define_id!(
    /// A timeline marker.
    MarkerId
);
define_id!(
    /// A timeline region.
    RegionId
);
