//! Subtitles: reading and writing SubRip (`.srt`) files.

use crate::time::Time;

/// A text shown between two instants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    pub start: Time,
    pub end: Time,
    /// Lines separated by `\n`.
    pub text: String,
}

/// What Windows-1252 has between `0x80` and `0x9F`, where Latin-1 only has
/// control codes. The five unused codes stay as they are.
const WINDOWS_1252: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{02C6}',
    '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{8D}', '\u{017D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}',
    '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
    '\u{0153}', '\u{9D}', '\u{017E}', '\u{0178}',
];

/// The text of a file: UTF-8 or UTF-16 if that is what it is, and otherwise
/// Windows-1252, which older subtitle editors write.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |units: &dyn Fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes[2..].as_chunks::<2>().0.iter().map(|pair| units(*pair)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, ..] => return utf16(&u16::from_le_bytes),
        [0xFE, 0xFF, ..] => return utf16(&u16::from_be_bytes),
        _ => {}
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.trim_start_matches('\u{FEFF}').to_owned(),
        Err(_) => bytes
            .iter()
            .map(|byte| match byte {
                0x80..=0x9F => WINDOWS_1252[usize::from(byte - 0x80)],
                _ => char::from(*byte),
            })
            .collect(),
    }
}

/// `01:02:03,456`; the hours can be missing, and the comma be a dot.
fn parse_time(text: &str) -> Option<Time> {
    let (clock, fraction) = text.split_once([',', '.']).unwrap_or((text, "0"));
    let mut seconds: i64 = 0;
    let fields: Vec<&str> = clock.split(':').collect();
    if !(2..=3).contains(&fields.len()) {
        return None;
    }
    for field in fields {
        let value: i64 = field.trim().parse().ok().filter(|value| (0..100_000).contains(value))?;
        seconds = seconds * 60 + value;
    }
    let digits: String = fraction.chars().take_while(char::is_ascii_digit).take(3).collect();
    let millis: i64 = format!("{digits:0<3}").parse().ok()?;
    Some(Time::from_millis(seconds * 1000 + millis))
}

/// `start --> end`, maybe followed by a position.
fn parse_times(line: &str) -> Option<(Time, Time)> {
    let (start, end) = line.split_once("-->")?;
    Some((parse_time(start.trim())?, parse_time(end.split_whitespace().next()?)?))
}

/// `text` without its formatting: `<i>`, `</font>`, `{\an8}`...
fn plain(text: &str) -> String {
    const TAGS: [&str; 5] = ["i", "b", "u", "s", "font"];
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['<', '{']) {
        plain.push_str(&rest[..at]);
        rest = &rest[at..];
        let close = if rest.starts_with('<') { '>' } else { '}' };
        let formatting = rest.find(close).filter(|end| {
            let inside = &rest[1..*end];
            let name = inside.trim_start_matches('/').split_whitespace().next().unwrap_or_default();
            if close == '}' {
                inside.starts_with('\\')
            } else {
                TAGS.iter().any(|tag| name.eq_ignore_ascii_case(tag))
            }
        });
        let skipped = formatting.map_or(1, |end| end + 1);
        if formatting.is_none() {
            // Something the author wrote, such as "<3".
            plain.push_str(&rest[..1]);
        }
        rest = &rest[skipped..];
    }
    plain + rest
}

/// Read a SubRip file. What cannot be understood is skipped: files made by
/// hand often lack a number or a blank line. The cues come out in order.
pub fn parse_srt(bytes: &[u8]) -> Vec<Cue> {
    let text = decode(bytes).replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let starts_cue = |index: usize| lines.get(index).is_some_and(|line| parse_times(line).is_some());
    let mut cues = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let times = parse_times(lines[index]);
        index += 1;
        let Some((start, end)) = times else { continue };
        let first = index;
        // Up to a blank line, or to the next cue when there is none.
        while index < lines.len() && !lines[index].trim().is_empty() && !starts_cue(index) {
            let number = lines[index].trim().chars().all(|character| character.is_ascii_digit());
            if number && starts_cue(index + 1) {
                break;
            }
            index += 1;
        }
        let text = plain(&lines[first..index].join("\n")).trim().to_owned();
        if start < end && !text.is_empty() {
            cues.push(Cue { start, end, text });
        }
    }
    cues.sort_by_key(|cue| (cue.start, cue.end));
    cues
}

fn time_text(time: Time) -> String {
    let millis = (time.as_secs_f64() * 1000.0).round().max(0.0) as u64;
    let (seconds, minutes, hours) = (millis / 1000, millis / 60_000, millis / 3_600_000);
    format!("{hours:02}:{:02}:{:02},{:03}", minutes % 60, seconds % 60, millis % 1000)
}

/// Write a SubRip file, to be saved as UTF-8.
pub fn to_srt(cues: &[Cue]) -> String {
    let cue = |(index, cue): (usize, &Cue)| {
        // A blank line would end the cue.
        let lines: Vec<&str> = cue.text.lines().map(str::trim_end).filter(|line| !line.is_empty()).collect();
        format!(
            "{}\r\n{} --> {}\r\n{}\r\n\r\n",
            index + 1,
            time_text(cue.start),
            time_text(cue.end),
            lines.join("\r\n")
        )
    };
    cues.iter().enumerate().map(cue).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start: i64, end: i64, text: &str) -> Cue {
        Cue { start: Time::from_millis(start), end: Time::from_millis(end), text: text.to_owned() }
    }

    #[test]
    fn a_file_is_read_and_written_back() {
        let file = "1\r\n00:00:01,000 --> 00:00:02,500\r\nBonjour à tous\r\n\r\n\
                    2\r\n01:02:03,004 --> 01:02:05,000\r\nDeux\r\nlignes\r\n\r\n";
        let cues = parse_srt(file.as_bytes());
        assert_eq!(cues, [cue(1000, 2500, "Bonjour à tous"), cue(3_723_004, 3_725_000, "Deux\nlignes")]);
        assert_eq!(to_srt(&cues), file);
    }

    #[test]
    fn files_made_by_hand_are_understood() {
        // Out of order, no numbers or blank lines, dots, short times, a
        // position, a cue that ends before it starts, and one without text.
        let file = "00:10.5 --> 00:12.250 X1:40 Y1:20\nB\n3\n00:00:01,2 --> 00:00:02\nA\n1984\n\n\n\
                    00:00:09,000 --> 00:00:08,000\nfaux\n\n4\n00:00:20,000 --> 00:00:21,000\n\nperdu\n";
        assert_eq!(parse_srt(file.as_bytes()), [cue(1200, 2000, "A\n1984"), cue(10_500, 12_250, "B")]);
        assert!(parse_srt(b"").is_empty() && parse_srt(b"rien --> du tout\n").is_empty());
    }

    #[test]
    fn formatting_goes_and_the_rest_stays() {
        let file =
            "1\n00:00:01,000 --> 00:00:02,000\n{\\an8}<i>Je</i> <font color=\"#fff\">t'aime</FONT> <3 {coeur} a<b\n";
        assert_eq!(parse_srt(file.as_bytes())[0].text, "Je t'aime <3 {coeur} a<b");
    }

    #[test]
    fn older_encodings_are_recognised() {
        let text = "1\n00:00:01,000 --> 00:00:02,000\nL\u{2019}été, cœur à 5 €\n";
        let expected = "L\u{2019}été, cœur à 5 €";
        let read = |bytes: &[u8]| parse_srt(bytes)[0].text.clone();
        let mut with_mark = vec![0xEF, 0xBB, 0xBF];
        with_mark.extend(text.as_bytes());
        assert_eq!((read(text.as_bytes()), read(&with_mark)), (expected.into(), expected.into()));
        let utf16: Vec<u8> = "\u{FEFF}".encode_utf16().chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        assert_eq!(read(&utf16), expected);
        let ansi: Vec<u8> = text
            .chars()
            .map(|c| WINDOWS_1252.iter().position(|other| *other == c).map_or(c as u32 as u8, |at| 0x80 + at as u8))
            .collect();
        assert!(std::str::from_utf8(&ansi).is_err());
        assert_eq!(read(&ansi), expected);
    }
}
