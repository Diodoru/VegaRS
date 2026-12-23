//! Playback clocks.
//!
//! The editor drives playback through the [`Clock`] trait. The master clock
//! is the audio engine ([`crate::audio::AudioClock`]): the position follows
//! the samples the audio device has played. [`PlaybackClock`] is the
//! fallback when no audio output is available, and the clock of the tests:
//! it derives the position from a monotonic [`Instant`], so it never
//! accumulates per-frame rounding errors and does not depend on the UI
//! frame rate.

use std::time::Instant;

use vegars_core::{Project, Time};
use vegars_media::{MediaLibrary, OutputDevice};

/// Fastest shuttle speed reachable with repeated `J` / `L` presses.
pub const MAX_SHUTTLE_SPEED: f64 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Reverse,
}

impl Direction {
    fn sign(self) -> f64 {
        match self {
            Direction::Forward => 1.0,
            Direction::Reverse => -1.0,
        }
    }
}

/// Speed reached by a `J` / `L` press: 1x in `direction`, or double the
/// `current` signed speed (up to 4x) when already going that way.
pub fn shuttle_rate(current: f64, direction: Direction) -> f64 {
    let same_direction = current != 0.0 && current.signum() == direction.sign();
    let speed = if same_direction { (current.abs() * 2.0).min(MAX_SHUTTLE_SPEED) } else { 1.0 };
    speed * direction.sign()
}

/// What the editor needs from a playback clock.
pub trait Clock {
    fn is_playing(&self) -> bool;

    /// Signed playback rate (negative in reverse), `0.0` when stopped.
    fn rate(&self) -> f64;

    /// Position playback started from, if playing.
    fn origin(&self) -> Option<Time>;

    /// Current position, if playing.
    fn position(&self, now: Instant) -> Option<Time>;

    /// Start (or restart) playback from `from` at the signed `rate`.
    fn start(&mut self, now: Instant, from: Time, rate: f64);

    /// Stop playback and return the position reached.
    fn stop(&mut self, now: Instant) -> Option<Time>;

    /// `J` / `L` shuttle. `from` is where playback starts if the clock is stopped.
    fn shuttle(&mut self, now: Instant, from: Time, direction: Direction) {
        let rate = shuttle_rate(self.rate(), direction);
        let position = self.position(now).unwrap_or(from);
        self.start(now, position, rate);
    }

    /// Stereo peak levels of what was played since the last call, for
    /// clocks that produce sound.
    fn levels(&self) -> Option<[f32; 2]> {
        None
    }

    /// Called once per frame with the current project, for clocks that play it.
    fn sync(&mut self, _now: Instant, _project: &Project, _library: &MediaLibrary) {}

    /// Whether the device behind the clock has gone: it does not advance any more.
    fn is_lost(&self) -> bool {
        false
    }

    /// Play on `device`, or on the default one of the system.
    fn choose_output(&mut self, _now: Instant, _device: Option<OutputDevice>) {}

    /// What there is to tell the user about the device, once.
    fn take_notice(&mut self) -> Option<String> {
        None
    }
}

impl Clock for PlaybackClock {
    fn is_playing(&self) -> bool {
        PlaybackClock::is_playing(self)
    }

    fn rate(&self) -> f64 {
        PlaybackClock::rate(self)
    }

    fn origin(&self) -> Option<Time> {
        PlaybackClock::origin(self)
    }

    fn position(&self, now: Instant) -> Option<Time> {
        PlaybackClock::position(self, now)
    }

    fn start(&mut self, now: Instant, from: Time, rate: f64) {
        PlaybackClock::start(self, now, from, rate);
    }

    fn stop(&mut self, now: Instant) -> Option<Time> {
        PlaybackClock::stop(self, now)
    }
}

#[derive(Clone, Copy, Debug)]
struct Run {
    since: Instant,
    from: Time,
    rate: f64,
}

/// A clock that is either stopped or running at a signed rate.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlaybackClock {
    run: Option<Run>,
}

impl PlaybackClock {
    pub fn is_playing(&self) -> bool {
        self.run.is_some()
    }

    /// Signed playback rate (negative in reverse), `0.0` when stopped.
    pub fn rate(&self) -> f64 {
        self.run.map_or(0.0, |run| run.rate)
    }

    /// Position playback started from, if playing.
    pub fn origin(&self) -> Option<Time> {
        self.run.map(|run| run.from)
    }

    /// Current position, if playing.
    pub fn position(&self, now: Instant) -> Option<Time> {
        self.run.map(|run| {
            let elapsed = now.saturating_duration_since(run.since).as_secs_f64();
            run.from + Time::from_secs_f64(elapsed * run.rate)
        })
    }

    /// Start (or restart) playback from `from` at the signed `rate`.
    pub fn start(&mut self, now: Instant, from: Time, rate: f64) {
        self.run = Some(Run { since: now, from, rate });
    }

    /// Stop playback and return the position reached.
    pub fn stop(&mut self, now: Instant) -> Option<Time> {
        let position = self.position(now);
        self.run = None;
        position
    }

    /// `J` / `L` shuttle: start at 1x in `direction`, or double the speed
    /// (up to 4x) when already playing in that direction. `from` is where
    /// playback starts if the clock is stopped.
    pub fn shuttle(&mut self, now: Instant, from: Time, direction: Direction) {
        let rate = shuttle_rate(self.rate(), direction);
        let position = self.position(now).unwrap_or(from);
        self.start(now, position, rate);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    fn after(start: Instant, seconds: f64) -> Instant {
        start + Duration::from_secs_f64(seconds)
    }

    #[test]
    fn stopped_clock_has_no_position() {
        let clock = PlaybackClock::default();
        assert!(!clock.is_playing());
        assert_eq!(clock.position(Instant::now()), None);
        assert_eq!(clock.rate(), 0.0);
    }

    #[test]
    fn position_follows_elapsed_time() {
        let t0 = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.start(t0, secs(10.0), 1.0);

        assert_eq!(clock.position(t0), Some(secs(10.0)));
        assert_eq!(clock.position(after(t0, 2.5)), Some(secs(12.5)));
        assert_eq!(clock.stop(after(t0, 4.0)), Some(secs(14.0)));
        assert!(!clock.is_playing());
    }

    #[test]
    fn reverse_and_fast_rates() {
        let t0 = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.start(t0, secs(10.0), -2.0);
        assert_eq!(clock.position(after(t0, 3.0)), Some(secs(4.0)));
    }

    #[test]
    fn shuttle_doubles_speed_up_to_four() {
        let t0 = Instant::now();
        let mut clock = PlaybackClock::default();

        clock.shuttle(t0, secs(5.0), Direction::Forward);
        assert_eq!(clock.rate(), 1.0);
        clock.shuttle(after(t0, 1.0), secs(0.0), Direction::Forward);
        assert_eq!(clock.rate(), 2.0);
        clock.shuttle(after(t0, 2.0), secs(0.0), Direction::Forward);
        assert_eq!(clock.rate(), 4.0);
        clock.shuttle(after(t0, 3.0), secs(0.0), Direction::Forward);
        assert_eq!(clock.rate(), 4.0);

        // 1 s at 1x, 1 s at 2x, 1 s at 4x from 5 s: speed changes keep the position continuous.
        assert_eq!(clock.position(after(t0, 3.0)), Some(secs(12.0)));
    }

    #[test]
    fn shuttle_reversal_restarts_at_normal_speed() {
        let t0 = Instant::now();
        let mut clock = PlaybackClock::default();
        clock.shuttle(t0, secs(10.0), Direction::Forward);
        clock.shuttle(after(t0, 1.0), secs(0.0), Direction::Forward);

        clock.shuttle(after(t0, 2.0), secs(0.0), Direction::Reverse);

        assert_eq!(clock.rate(), -1.0);
        assert_eq!(clock.position(after(t0, 3.0)), Some(secs(12.0)));
    }
}
