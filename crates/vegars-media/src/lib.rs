//! `vegars-media`: everything that touches real media.

pub mod decode;
pub mod error;
pub mod pcm;
pub mod probe;

#[cfg(test)]
pub(crate) mod testutil;
