//! Keeping the playhead in sight, unless the user looks somewhere else.

use vegars_core::Time;

use super::view::TimelineView;

#[derive(Default)]
pub struct Follow {
    /// Where the view was left, and the cursor it was left with.
    seen: Option<(TimelineView, Time)>,
    /// The user scrolled away from the playhead: the view is theirs.
    away: bool,
    playing: bool,
}

impl Follow {
    /// Once per frame, before drawing. `playhead` is given while playing.
    pub fn update(&mut self, view: &mut TimelineView, width: f32, cursor: Time, playhead: Option<Time>, held: bool) {
        let (seen_view, seen_cursor) = self.seen.unwrap_or((*view, cursor));
        let moved = (view.scroll, view.pixels_per_second) != (seen_view.scroll, seen_view.pixels_per_second);
        // Playback that stops leaves the cursor there: the user went nowhere.
        let stopped = std::mem::replace(&mut self.playing, playhead.is_some()) && playhead.is_none();
        let jumped = cursor != seen_cursor && !(stopped && self.away);
        let position = playhead.unwrap_or(cursor);
        let in_sight = (0.0..=width).contains(&view.time_to_x(position));
        // Going somewhere is asking to see it.
        self.away = !in_sight && !jumped && (self.away || moved) && playhead.is_some();
        // While the mouse holds something, the view stays under it.
        if !held && !self.away && (playhead.is_some() || jumped) {
            view.follow(position, width);
        }
        self.seen = Some((*view, cursor));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1000.0;

    fn secs(seconds: f64) -> Time {
        Time::from_secs_f64(seconds)
    }

    #[test]
    fn playback_is_followed_until_the_user_looks_elsewhere() {
        let mut view = TimelineView { pixels_per_second: 100.0, scroll: 0.0, scroll_y: 0.0 };
        let mut follow = Follow::default();
        let mut play = |view: &mut TimelineView, at: f64| {
            follow.update(view, WIDTH, Time::ZERO, Some(secs(at)), false);
            view.scroll
        };
        assert_eq!(play(&mut view, 1.0), 0.0);
        assert!((play(&mut view, 10.5) - 9.5).abs() < 1e-6, "the next page");
        // Scrolled away: nothing brings the view back...
        view.scroll = 40.0;
        assert_eq!((play(&mut view, 11.0), play(&mut view, 12.0)), (40.0, 40.0));
        // ...until the playhead is in sight again.
        assert_eq!(play(&mut view, 41.0), 40.0);
        assert!(play(&mut view, 50.1) > 48.0);
    }

    #[test]
    fn the_end_of_playback_does_not_bring_the_view_back() {
        let mut view = TimelineView { pixels_per_second: 100.0, scroll: 0.0, scroll_y: 0.0 };
        let mut follow = Follow::default();
        follow.update(&mut view, WIDTH, Time::ZERO, Some(secs(1.0)), false);
        view.scroll = 40.0;
        follow.update(&mut view, WIDTH, Time::ZERO, Some(secs(2.0)), false);
        for _ in 0..2 {
            follow.update(&mut view, WIDTH, secs(3.0), None, false);
            assert_eq!(view.scroll, 40.0);
        }
        // But going somewhere does.
        follow.update(&mut view, WIDTH, secs(5.0), None, false);
        assert!(view.scroll < 5.0);
    }

    #[test]
    fn a_jump_of_the_cursor_is_shown_but_not_where_the_mouse_is_busy() {
        let mut view = TimelineView { pixels_per_second: 100.0, scroll: 0.0, scroll_y: 0.0 };
        let mut follow = Follow::default();
        follow.update(&mut view, WIDTH, Time::ZERO, None, false);
        // Looking elsewhere while stopped is up to the user.
        view.scroll = 30.0;
        follow.update(&mut view, WIDTH, Time::ZERO, None, false);
        assert_eq!(view.scroll, 30.0);
        follow.update(&mut view, WIDTH, secs(80.0), None, true);
        follow.update(&mut view, WIDTH, secs(80.0), None, false);
        assert_eq!(view.scroll, 30.0, "dragged there");
        follow.update(&mut view, WIDTH, secs(60.0), None, false);
        assert!((view.scroll - 59.0).abs() < 1e-6);
    }
}
