//! Reading a video a little ahead of what is asked, on a thread of its own.
//!
//! An export asks for each frame and waits for it. Decoding it while the
//! previous ones are being drawn and encoded saves that wait.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TryRecvError};
use vegars_core::Time;

use crate::error::MediaError;
use crate::video::{index_at, VideoFrame, VideoReader};

/// Frames kept ready past the last one asked for.
const AHEAD: usize = 4;

type Shown = Result<Option<Arc<VideoFrame>>, MediaError>;

enum Message {
    /// A frame decoded on the way to the one asked for.
    Decoded(Arc<VideoFrame>),
    /// The answer.
    Shown(Shown),
}

/// A [`VideoReader`] that goes on reading between two requests.
pub(crate) struct AheadReader {
    path: PathBuf,
    frame_rate: f64,
    still: bool,
    /// `None` only while it is being dropped.
    requests: Option<Sender<i64>>,
    messages: Receiver<Message>,
    thread: Option<JoinHandle<()>>,
}

impl AheadReader {
    /// Open `path` (see [`VideoReader::open_fast`]).
    pub fn open(path: &Path) -> Result<Self, MediaError> {
        let reader = VideoReader::open_fast(path)?;
        let (frame_rate, still) = (reader.frame_rate(), reader.is_still());
        let (requests, asked) = unbounded();
        // Room for a few: whoever asks takes them as they come.
        let (answers, messages) = bounded(AHEAD);
        let thread = thread::Builder::new()
            .name("vegars-read-ahead".to_owned())
            .spawn(move || run(reader, &asked, &answers))
            .map_err(|_| MediaError::Stopped(path.to_owned()))?;
        Ok(Self { path: path.to_owned(), frame_rate, still, requests: Some(requests), messages, thread: Some(thread) })
    }

    /// See [`VideoReader::frame_index_at`].
    pub fn frame_index_at(&self, time: Time) -> i64 {
        index_at(time, self.frame_rate, self.still)
    }

    /// See [`VideoReader::read_to`]. Frames read ahead are only passed to
    /// `decoded` once they are asked for, or gone past.
    pub fn read_to(&mut self, target: i64, decoded: &mut dyn FnMut(&Arc<VideoFrame>)) -> Shown {
        let stopped = || MediaError::Stopped(self.path.clone());
        self.requests.as_ref().ok_or_else(stopped)?.send(target).map_err(|_| stopped())?;
        loop {
            match self.messages.recv().map_err(|_| stopped())? {
                Message::Decoded(frame) => decoded(&frame),
                Message::Shown(shown) => return shown,
            }
        }
    }
}

impl Drop for AheadReader {
    fn drop(&mut self) {
        // It ends after the frame it is reading, and closes the file.
        self.requests = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Body of the thread.
fn run(mut reader: VideoReader, requests: &Receiver<i64>, messages: &Sender<Message>) {
    // Read ahead of the last answer, one after the other.
    let mut ready: VecDeque<Arc<VideoFrame>> = VecDeque::new();
    let mut last: Option<Arc<VideoFrame>> = None;
    let mut goes_on = false;
    // Why the frame that follows them could not be read. What the reader would
    // give after that could be another one.
    let mut failure: Option<MediaError> = None;
    loop {
        let request = if goes_on && ready.len() < AHEAD {
            match requests.try_recv() {
                Ok(target) => target,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    match reader.next_frame() {
                        Ok(Some(frame)) => ready.push_back(frame),
                        Ok(None) => goes_on = false,
                        // Told when that frame is asked for.
                        Err(error) => (goes_on, failure) = (false, Some(error)),
                    }
                    continue;
                }
            }
        } else {
            match requests.recv() {
                Ok(target) => target,
                Err(_) => return,
            }
        };
        // Going backwards, what follows has been read already.
        let backwards = last.as_ref().is_some_and(|last| request < last.index);
        if !last.as_ref().is_some_and(|last| last.covers(request)) {
            while let Some(frame) = ready.pop_front_if(|frame| !backwards && frame.index <= request) {
                last = Some(Arc::clone(&frame));
                if messages.send(Message::Decoded(frame)).is_err() {
                    return;
                }
            }
        }
        let shown = match &last {
            Some(last) if last.covers(request) => Ok(Some(Arc::clone(last))),
            _ => {
                ready.clear();
                // Somewhere else in the file, it does not matter.
                let failure = failure.take().filter(|_| reader.goes_on_to(request));
                failure.map_or(Ok(()), Err).and_then(|()| {
                    reader.read_to(request, &mut |frame| {
                        let _ = messages.send(Message::Decoded(Arc::clone(frame)));
                    })
                })
            }
        };
        goes_on = !backwards && failure.is_none() && matches!(shown, Ok(Some(_)));
        last = shown.as_ref().ok().cloned().flatten();
        if messages.send(Message::Shown(shown)).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn it_gives_the_same_frames_as_a_reader_in_any_order() {
        let Some(path) = testutil::make_test_video("ahead.mp4", 4.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let (mut plain, mut ahead) = (VideoReader::open_fast(&path).unwrap(), AheadReader::open(&path).unwrap());
        // Each frame, one out of three, the same again, back, far, past the end.
        let targets = (0..12).chain((12..40).step_by(3)).chain([40, 40, 41, 39, 38, 10, 11, 12, 90, 91, 500, 2]);
        for (round, target) in targets.enumerate() {
            if round % 5 == 0 {
                // Time to read ahead.
                thread::sleep(std::time::Duration::from_millis(5));
            }
            let expected = plain.frame_at(target).unwrap().unwrap();
            let frame = ahead.read_to(target, &mut |_| {}).unwrap().unwrap();
            assert!(frame == expected, "frame {target}: {} for {}", frame.index, expected.index);
        }
        drop((plain, ahead));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn every_frame_gone_past_is_given_once() {
        let Some(path) = testutil::make_test_video("ahead-all.mp4", 2.0) else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = AheadReader::open(&path).unwrap();
        let mut decoded = Vec::new();
        for target in [0, 1, 2, 9, 10, 30, 49] {
            reader.read_to(target, &mut |frame| decoded.push(frame.index)).unwrap();
            thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(decoded, (0..50).collect::<Vec<i64>>());
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_photo_and_a_missing_file() {
        let Some(path) = testutil::make_test_image("ahead.png", "blue") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = AheadReader::open(&path).unwrap();
        assert_eq!(reader.frame_index_at(Time::from_secs(40)), 0);
        for _ in 0..3 {
            assert!(reader.read_to(0, &mut |_| {}).unwrap().is_some());
        }
        drop(reader);
        std::fs::remove_file(&path).unwrap();
        assert!(AheadReader::open(&path).is_err());
    }

    /// Windows refuses to read a locked file, as it does one on a lost drive.
    #[cfg(windows)]
    #[test]
    fn a_failure_while_reading_ahead_is_told_even_if_the_drive_is_back() {
        let Some(path) = testutil::make_heavy_video("ahead-cut.mp4") else {
            eprintln!("ffmpeg executable not found: skipped");
            return;
        };
        let mut reader = AheadReader::open(&path).unwrap();
        let wait = || thread::sleep(std::time::Duration::from_millis(100));
        for target in 0..5 {
            assert_eq!(reader.read_to(target, &mut |_| {}).unwrap().unwrap().index, target);
        }
        wait();
        let mut told = false;
        for target in 5..95 {
            // The drive goes for a moment, while the next ones are read ahead.
            let lock = (target % 6 == 0).then(|| {
                let lock = std::fs::File::open(&path).unwrap();
                lock.lock().unwrap();
                lock
            });
            let read = reader.read_to(target, &mut |_| {});
            if lock.is_some() {
                wait();
            }
            drop(lock);
            match read {
                Ok(frame) => assert_eq!(frame.unwrap().index, target),
                Err(error) => {
                    assert!(matches!(error, MediaError::Cut { .. }), "{error}");
                    told = true;
                    break;
                }
            }
        }
        assert!(told, "the failure was never told");
        drop(reader);
        std::fs::remove_file(&path).unwrap();
    }
}
