//! Reading a file packet after packet, without taking a failure for its end.

use ffmpeg_next as ffmpeg;
use ffmpeg_next::format::context::Input;
use ffmpeg_next::Packet;

/// The next packet of a file, `None` at its end. A damaged packet is skipped;
/// a drive that no longer answers is an error, now and for later calls.
///
/// A file cut short, such as the recording of an application that crashed,
/// just ends earlier.
pub fn next_packet(input: &mut Input) -> Result<Option<Packet>, ffmpeg::Error> {
    let mut packet = Packet::empty();
    loop {
        let error = match packet.read(input) {
            Ok(()) => return Ok(Some(packet)),
            Err(error) => error,
        };
        // The formats report an unexpected end in many ways, some of them as an
        // input error: only the state of the file itself can be relied on.
        match read_failure(input) {
            Some(failure) => return Err(failure),
            None if error == ffmpeg::Error::InvalidData => {}
            None => return Ok(None),
        }
    }
}

/// Why the system could not read the file, if it could not.
fn read_failure(input: &Input) -> Option<ffmpeg::Error> {
    // SAFETY: the context is valid as long as `input` is; its reader is null
    // for the few formats that do without one.
    let failure = unsafe { (*input.as_ptr()).pb.as_ref().map_or(0, |reader| reader.error) };
    (failure < 0 && failure != ffmpeg::ffi::AVERROR_EOF).then(|| failure.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    /// Everything `next_packet` gives, then how it ended.
    fn read_all(input: &mut Input) -> (usize, Result<(), ffmpeg::Error>) {
        let mut bytes = 0;
        loop {
            match next_packet(input) {
                Ok(Some(packet)) => bytes += packet.size(),
                Ok(None) => return (bytes, Ok(())),
                Err(error) => return (bytes, Err(error)),
            }
        }
    }

    #[test]
    fn a_file_cut_short_only_ends_earlier() {
        crate::probe::init();
        for name in ["short.mkv", "short.ts", "short.wav"] {
            let Some(path) = testutil::make_gapped_audio(name, "between(t,9,9)") else {
                eprintln!("ffmpeg executable not found: skipped");
                return;
            };
            let bytes = std::fs::read(&path).unwrap();
            std::fs::write(&path, &bytes[..bytes.len() * 2 / 3]).unwrap();
            let mut input = ffmpeg::format::input(&path).unwrap();
            let (read, end) = read_all(&mut input);
            drop(input);
            std::fs::remove_file(&path).unwrap();
            assert!(end.is_ok() && read > bytes.len() / 2, "{name}: {read} of {}, {end:?}", bytes.len());
        }
    }

    /// Windows refuses to read a locked file, as it does one on a lost drive.
    #[cfg(windows)]
    #[test]
    fn a_read_that_fails_is_not_the_end_of_the_file() {
        crate::probe::init();
        let path = testutil::temp_path("cut.wav");
        testutil::write_wav(&path, 48_000, 2, &testutil::sine(48_000, 2, 5.0, 440.0));
        let mut input = ffmpeg::format::input(&path).unwrap();
        assert!(matches!(next_packet(&mut input), Ok(Some(_))));
        let lock = std::fs::File::open(&path).unwrap();
        lock.lock().unwrap();
        let (read, end) = read_all(&mut input);
        assert!(read < 900_000 && end.is_err(), "{read} bytes, {end:?}");
        assert!(next_packet(&mut input).is_err());
        drop((lock, input));
        std::fs::remove_file(&path).unwrap();
    }
}
