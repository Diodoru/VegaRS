//! Editing operations. Each function mutates a [`crate::Project`] directly
//! and validates its input; wrap them in [`crate::history`] commands to make
//! them undoable.

pub mod changes;
pub mod clipboard;
pub mod cut;
pub mod edit;
pub mod envelope;
pub mod generated;
pub mod group;
pub mod group_edges;
pub mod marker;
pub mod media;
pub mod precompose;
pub mod ripple;
pub mod settings;
pub mod split;
pub mod subtitles;
pub mod track;
pub mod transition;
pub mod velocity;

pub use changes::{change_event_fx, change_event_transform, change_title_look};
pub use clipboard::{paste_attributes, paste_events, AttributeSet, Clipboard};
pub use cut::{cut_ranges, remove_range};
pub use edit::{
    move_events, reset_rate, reverse_events, set_channels, set_fade_curves, set_fade_in, set_fade_out, set_muted,
    set_preserve_pitch, slip_events, stretch_event_end, stretch_event_start, trim_end_to, trim_event_end,
    trim_event_start, trim_start_to,
};
pub use envelope::{
    add_track_envelope, offset_envelope, offset_track_envelope, remove_envelope_point, remove_track_envelope,
    remove_track_envelope_point, reset_level, set_envelope_point, set_event_gain, set_track_envelope_point,
};
pub use generated::{
    insert_generated, insert_over_picture, remove_fx_key, remove_transform_key, set_event_content, set_event_fx,
    set_event_transform, set_fx_key, set_transform_key,
};
pub use group::{group_events, ungroup_events};
pub use group_edges::{set_group_fade, stretch_group, trim_group_end, trim_group_start, Edge};
pub use marker::{add_marker, add_region, remove_marker, remove_region};
pub use media::{relink_media, remove_media, turn_media, unused_media};
pub use ripple::{delete_events, delete_events_and_close, insert_event, insert_events, merge_spans};
pub use settings::set_project_settings;
pub use split::{covered_part, split_at, split_event, Side};
pub use subtitles::{insert_subtitles, set_title_look, subtitles_of};
pub use track::{duplicate_track, move_track, rename_track, set_track_audio_fx, set_track_color};
pub use velocity::freeze_frame;
