//! The sound device behind playback, which comes and goes: headphones are
//! unplugged, Windows takes another default device, the user chooses one.
//!
//! [`OutputClock`] is the clock of the editor. It plays through an
//! [`AudioClock`] and opens another one where playback was when the device is
//! lost. Without any device, playback goes on in silence until there is one.

use std::time::{Duration, Instant};

use vegars_core::{Project, Time};
use vegars_media::{engine, MediaError, MediaLibrary, OutputDevice};

use crate::audio::AudioClock;
use crate::transport::{Clock, PlaybackClock};

/// Least time between two attempts: a device that keeps failing must not hold
/// the interface.
const RETRY: Duration = Duration::from_secs(1);

type Opener = Box<dyn Fn(Option<&OutputDevice>) -> Result<Box<dyn Clock>, MediaError>>;

/// The same when there is no device at all: one that is there and refuses to
/// open takes its time.
const SILENT_RETRY: Duration = Duration::from_secs(3);

/// Whether a device is plugged in.
type Finder = Box<dyn Fn(&OutputDevice) -> bool>;

/// Where the sound goes.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// Where it should.
    Wanted,
    /// To the default device: the one the user chose is not there.
    Elsewhere,
    Nowhere,
}

pub struct OutputClock {
    open: Opener,
    is_plugged_in: Finder,
    clock: Box<dyn Clock>,
    /// The device the user chose; `None` for the default one of the system.
    chosen: Option<OutputDevice>,
    place: Place,
    opened: Instant,
    notice: Option<String>,
}

impl OutputClock {
    pub fn new(now: Instant, chosen: Option<OutputDevice>) -> Self {
        let open =
            |device: Option<&OutputDevice>| AudioClock::open(device).map(|clock| Box::new(clock) as Box<dyn Clock>);
        Self::with_opener(now, chosen, Box::new(open), Box::new(engine::is_plugged_in))
    }

    fn with_opener(now: Instant, chosen: Option<OutputDevice>, open: Opener, is_plugged_in: Finder) -> Self {
        let clock = Box::new(PlaybackClock::default());
        let mut output = Self { open, is_plugged_in, clock, chosen, place: Place::Wanted, opened: now, notice: None };
        output.reopen(now);
        output
    }

    /// Open the device again, or another one, and go on from where playback was.
    fn reopen(&mut self, now: Instant) {
        let (position, rate) = (self.clock.position(now), self.clock.rate());
        // Closed first: a device may refuse to be opened twice.
        self.clock = Box::new(PlaybackClock::default());
        self.opened = now;
        let before = self.place;
        let mut opened = (self.open)(self.chosen.as_ref());
        self.place = Place::Wanted;
        if let (Err(error), Some(chosen)) = (&opened, &self.chosen) {
            if before != Place::Nowhere {
                tracing::warn!(%error, device = chosen.name, "chosen audio output not opened");
            }
            opened = (self.open)(None);
            self.place = Place::Elsewhere;
            if opened.is_ok() {
                self.notice = Some(format!("{} est introuvable : son sur la sortie par défaut", chosen.name));
            }
        }
        match opened {
            Ok(clock) => {
                self.clock = clock;
                if before == Place::Nowhere && self.place == Place::Wanted {
                    self.notice = Some("Le son est de retour".to_owned());
                }
            }
            Err(error) => {
                self.place = Place::Nowhere;
                // Told once, however many times it is tried again.
                if before != Place::Nowhere {
                    tracing::warn!(%error, "no sound");
                    self.notice = Some(format!("Lecture sans son : {error}"));
                }
            }
        }
        if let Some(position) = position {
            self.clock.start(now, position, rate);
        }
    }
}

impl Clock for OutputClock {
    fn is_playing(&self) -> bool {
        self.clock.is_playing()
    }

    fn rate(&self) -> f64 {
        self.clock.rate()
    }

    fn origin(&self) -> Option<Time> {
        self.clock.origin()
    }

    fn position(&self, now: Instant) -> Option<Time> {
        self.clock.position(now)
    }

    fn start(&mut self, now: Instant, from: Time, rate: f64) {
        // The device may have been plugged in since. The one in use is not left
        // for nothing: opening another one takes a while, and is heard.
        let better = match self.place {
            Place::Wanted => false,
            Place::Elsewhere => self.chosen.as_ref().is_some_and(&self.is_plugged_in),
            Place::Nowhere => true,
        };
        if better && !self.clock.is_playing() {
            self.reopen(now);
        }
        self.clock.start(now, from, rate);
    }

    fn stop(&mut self, now: Instant) -> Option<Time> {
        self.clock.stop(now)
    }

    fn levels(&self) -> Option<[f32; 2]> {
        self.clock.levels()
    }

    fn sync(&mut self, now: Instant, project: &Project, library: &MediaLibrary) {
        let since = now.saturating_duration_since(self.opened);
        if self.clock.is_lost() && since >= RETRY {
            self.notice = Some("La sortie audio a changé".to_owned());
            self.reopen(now);
        } else if self.place == Place::Nowhere && self.clock.is_playing() && since >= SILENT_RETRY {
            self.reopen(now);
        }
        self.clock.sync(now, project, library);
    }

    fn choose_output(&mut self, now: Instant, device: Option<OutputDevice>) {
        self.notice = Some(match &device {
            Some(device) => format!("Sortie audio : {}", device.name),
            None => "Sortie audio : celle de Windows par défaut".to_owned(),
        });
        self.chosen = device;
        // Whatever comes of it is to be told, even if there was no sound before.
        self.place = Place::Wanted;
        self.reopen(now);
    }

    fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    /// Devices that can be plugged and unplugged.
    #[derive(Default)]
    struct Desk {
        /// Those plugged in, the default one first.
        plugged: RefCell<Vec<&'static str>>,
        /// Those opened so far.
        opened: RefCell<Vec<&'static str>>,
        /// How many times one was to be opened.
        tried: Cell<usize>,
        /// Everything opened before this is lost.
        lost: Cell<usize>,
    }

    struct Device {
        clock: PlaybackClock,
        desk: Rc<Desk>,
        number: usize,
    }

    impl Clock for Device {
        fn is_playing(&self) -> bool {
            self.clock.is_playing()
        }
        fn rate(&self) -> f64 {
            self.clock.rate()
        }
        fn origin(&self) -> Option<Time> {
            self.clock.origin()
        }
        fn position(&self, now: Instant) -> Option<Time> {
            self.clock.position(now)
        }
        fn start(&mut self, now: Instant, from: Time, rate: f64) {
            self.clock.start(now, from, rate);
        }
        fn stop(&mut self, now: Instant) -> Option<Time> {
            self.clock.stop(now)
        }
        fn is_lost(&self) -> bool {
            self.number < self.desk.lost.get()
        }
    }

    impl Desk {
        fn with(plugged: &[&'static str]) -> Rc<Self> {
            Rc::new(Self { plugged: RefCell::new(plugged.to_vec()), ..Default::default() })
        }

        fn clock(self: &Rc<Self>, now: Instant, chosen: Option<OutputDevice>) -> OutputClock {
            let desk = Rc::clone(self);
            let open = move |device: Option<&OutputDevice>| {
                desk.tried.set(desk.tried.get() + 1);
                let plugged = desk.plugged.borrow();
                let found = match device {
                    Some(device) => plugged.iter().find(|name| **name == device.id),
                    None => plugged.first(),
                };
                let name = found.ok_or_else(|| MediaError::AudioOutput("rien".to_owned()))?;
                desk.opened.borrow_mut().push(name);
                let number = desk.opened.borrow().len() - 1;
                let clock = PlaybackClock::default();
                Ok(Box::new(Device { clock, desk: Rc::clone(&desk), number }) as Box<dyn Clock>)
            };
            let desk = Rc::clone(self);
            let is_plugged_in =
                move |device: &OutputDevice| desk.plugged.borrow().iter().any(|name| *name == device.id);
            OutputClock::with_opener(now, chosen, Box::new(open), Box::new(is_plugged_in))
        }

        /// Plug these only; what was playing is lost.
        fn change(&self, plugged: &[&'static str]) {
            *self.plugged.borrow_mut() = plugged.to_vec();
            self.lost.set(self.opened.borrow().len());
        }
    }

    fn device(name: &str) -> OutputDevice {
        OutputDevice { id: name.to_owned(), name: name.to_owned() }
    }

    fn sync(clock: &mut OutputClock, now: Instant) {
        clock.sync(now, &Project::new("test"), &MediaLibrary::new());
    }

    #[test]
    fn playback_goes_on_from_the_same_place_on_another_device() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let desk = Desk::with(&["casque", "enceintes"]);
        let mut clock = desk.clock(start, None);
        assert_eq!(clock.take_notice(), None);
        clock.start(start, Time::from_secs(10), -2.0);

        desk.change(&["enceintes"]);
        sync(&mut clock, at(3));
        assert_eq!(*desk.opened.borrow(), ["casque", "enceintes"]);
        assert_eq!((clock.position(at(3)), clock.rate()), (Some(Time::from_secs(4)), -2.0));
        assert!(clock.take_notice().unwrap().contains("a changé") && clock.take_notice().is_none());

        // Nothing left: playback goes on without sound.
        desk.change(&[]);
        sync(&mut clock, at(4));
        assert!(clock.take_notice().unwrap().contains("sans son"));
        assert_eq!(clock.position(at(5)), Some(Time::ZERO));
        // Plugged in again: heard from the next time playback starts.
        desk.change(&["casque"]);
        clock.stop(at(6));
        clock.start(at(6), Time::ZERO, 1.0);
        assert_eq!(desk.opened.borrow().last(), Some(&"casque"));
    }

    #[test]
    fn a_device_that_keeps_failing_is_not_tried_at_each_frame() {
        let start = Instant::now();
        let desk = Desk::with(&["casque"]);
        let mut clock = desk.clock(start, None);
        for frame in 0..180 {
            desk.change(&["casque"]);
            sync(&mut clock, start + Duration::from_millis(frame * 16));
        }
        assert_eq!(desk.opened.borrow().len(), 3);
    }

    #[test]
    fn the_default_device_is_not_opened_again_for_nothing() {
        let start = Instant::now();
        let desk = Desk::with(&["enceintes"]);
        let mut clock = desk.clock(start, Some(device("casque")));
        for second in 1..5 {
            clock.start(start + Duration::from_secs(second), Time::ZERO, 1.0);
            clock.stop(start + Duration::from_secs(second));
        }
        assert_eq!(*desk.opened.borrow(), ["enceintes"]);
    }

    #[test]
    fn sound_comes_back_while_playing_in_silence() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let desk = Desk::with(&[]);
        let mut clock = desk.clock(start, None);
        assert!(clock.take_notice().unwrap().contains("sans son"));
        // Nobody waits for it: starting to play tries again.
        let tried = desk.tried.get();
        sync(&mut clock, at(60));
        assert_eq!(desk.tried.get(), tried);
        let at = |seconds: u64| at(60 + seconds);
        clock.start(at(1), Time::ZERO, 1.0);
        clock.take_notice();
        // Tried again, without saying so each time.
        sync(&mut clock, at(4));
        assert_eq!(clock.take_notice(), None);
        *desk.plugged.borrow_mut() = vec!["casque"];
        sync(&mut clock, at(7));
        assert_eq!(*desk.opened.borrow(), ["casque"]);
        assert_eq!(clock.position(at(8)), Some(Time::from_secs(7)));
        assert!(clock.take_notice().unwrap().contains("de retour"));
        sync(&mut clock, at(12));
        assert_eq!(desk.opened.borrow().len(), 1);
    }

    #[test]
    fn choosing_a_device_that_fails_is_told_even_without_sound() {
        let start = Instant::now();
        let mut clock = Desk::with(&[]).clock(start, None);
        clock.take_notice();
        clock.choose_output(start, Some(device("casque")));
        assert!(clock.take_notice().unwrap().contains("sans son"));
    }

    #[test]
    fn the_chosen_device_is_used_whenever_it_is_there() {
        let start = Instant::now();
        let desk = Desk::with(&["enceintes"]);
        let mut clock = desk.clock(start, Some(device("casque")));
        assert_eq!(*desk.opened.borrow(), ["enceintes"]);
        assert!(clock.take_notice().unwrap().contains("casque est introuvable"));

        *desk.plugged.borrow_mut() = vec!["enceintes", "casque"];
        clock.start(start, Time::ZERO, 1.0);
        assert_eq!(*desk.opened.borrow(), ["enceintes", "casque"]);
        // Chosen while playing: it does not stop.
        clock.choose_output(start + Duration::from_secs(2), None);
        assert_eq!(*desk.opened.borrow(), ["enceintes", "casque", "enceintes"]);
        assert_eq!(clock.position(start + Duration::from_secs(2)), Some(Time::from_secs(2)));
    }
}
