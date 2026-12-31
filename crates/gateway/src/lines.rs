//! One pass over a text file. Even a short range needs a count of all
//! lines, and a byte outside the range can make the file invalid UTF-8.

use std::io::{ErrorKind, Read};

use crate::{FILE_LIMIT, GatewayError, Result, failed, version};

const CHUNK: usize = 32 << 10;
const LIMIT: usize = 16 << 10;

#[derive(Debug, PartialEq, Eq)]
pub enum LineRead {
    Text(FileLines),
    /// The first line with invalid UTF-8, counting from one.
    NotUtf8(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileLines {
    pub text: String,
    /// The whole file's line count.
    pub total: u64,
    /// There is at least one line ending, and all are CRLF.
    pub crlf: bool,
    /// The full length of a first line too long to return whole.
    pub cut: Option<u64>,
    /// Only when `text` is the entire file.
    pub version: Option<u64>,
}

pub(super) fn read(
    mut file: impl Read,
    first: u64,
    count: Option<u64>,
    bounded: bool,
    live: impl Fn() -> Result<()>,
) -> Result<LineRead> {
    let mut buf = [0; CHUNK];
    let mut tail = 0;
    let mut bytes = 0;
    let mut breaks = 0;
    let mut crlf = true;
    let mut last = None;
    let mut text = String::with_capacity(LIMIT);
    let mut selected = 0;
    let mut first_size = 0;

    loop {
        live()?;
        let n = match file.read(&mut buf[tail..]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            other => other.map_err(failed)?,
        };
        if n == 0 {
            if tail != 0 {
                return Ok(LineRead::NotUtf8(breaks + 1));
            }
            break;
        }
        bytes += n as u64;
        if bounded && bytes > FILE_LIMIT {
            return Err(GatewayError::NotGranted(
                "file grew beyond the size limit".into(),
            ));
        }

        // Carry at most three bytes of an unfinished character to the next read.
        let part = &buf[..tail + n];
        let valid = match std::str::from_utf8(part) {
            Ok(s) => s,
            Err(e) if e.error_len().is_some() => {
                let more = part[..e.valid_up_to()]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count();
                return Ok(LineRead::NotUtf8(breaks + more as u64 + 1));
            }
            Err(e) => std::str::from_utf8(&part[..e.valid_up_to()]).expect("valid UTF-8 prefix"),
        };
        for piece in valid.split_inclusive('\n') {
            let line = breaks + 1;
            if line >= first && line - first < count.unwrap_or(u64::MAX) {
                if selected < LIMIT as u64 {
                    let end = piece.floor_char_boundary(LIMIT - selected as usize);
                    text.push_str(&piece[..end]);
                }
                selected += piece.len() as u64;
                if line == first {
                    first_size += piece.len() as u64;
                }
            }
            if let Some(before) = piece.strip_suffix('\n') {
                breaks += 1;
                crlf &= before.bytes().next_back().or(last) == Some(b'\r');
            }
            last = piece.bytes().next_back();
        }
        let done = valid.len();
        tail = part.len() - done;
        buf.copy_within(done..done + tail, 0);
    }

    // If more than one line was requested, discard a trailing partial line.
    // Only the first line may be cut, and then only on a character boundary.
    let cut = (first_size > LIMIT as u64).then_some(first_size);
    if selected > LIMIT as u64 && cut.is_none() {
        text.truncate(text.rfind('\n').expect("at least one complete line") + 1);
    }
    let total = breaks + u64::from(last.is_some() && last != Some(b'\n'));
    let whole = first == 1 && text.len() as u64 == bytes;
    Ok(LineRead::Text(FileLines {
        total,
        crlf: breaks > 0 && crlf,
        cut,
        version: whole.then(|| version(text.as_bytes())),
        text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(file: impl Read, first: u64, count: Option<u64>) -> FileLines {
        let LineRead::Text(lines) = read(file, first, count, false, || Ok(())).unwrap() else {
            panic!("expected text")
        };
        lines
    }

    #[test]
    fn only_a_complete_copy_gets_a_version() {
        for text in [
            "",
            "line",
            "x\n",
            "a\r\n\r\nend",
            "\0\n",
            &"a".repeat(LIMIT),
        ] {
            let data = text.as_bytes();
            for count in [None, Some(u64::MAX)] {
                let lines = scan(data, 1, count);
                assert_eq!(lines.text, text);
                assert_eq!(lines.total, text.lines().count() as u64);
                assert_eq!(lines.version, Some(version(data)));
                assert_eq!(lines.cut, None);
            }
            let beyond = scan(data, u64::MAX, None);
            assert_eq!(beyond.version, None);
            assert!(beyond.text.is_empty());
        }
        let data = "one\r\ntwo\n".as_bytes();
        let lines = scan(data, 1, Some(1));
        assert_eq!(lines.text, "one\r\n");
        assert_eq!(lines.total, 2);
        assert!(!lines.crlf);
        assert_eq!(lines.version, None);
    }

    #[test]
    fn line_ends_and_characters_may_cross_any_read_boundary() {
        let data = "é\r\n\r\n終🌱".as_bytes();
        for split in 0..=data.len() {
            let lines = scan(data[..split].chain(&data[split..]), 2, Some(u64::MAX));
            assert_eq!(lines.text, "\r\n終🌱");
            assert_eq!(lines.total, 3);
            assert!(lines.crlf);
            assert_eq!(lines.version, None);
        }
    }

    #[test]
    fn a_bad_byte_after_the_selection_still_refuses_the_read() {
        for text in [
            b"ok\nx\n\xe2\x82".as_slice(),
            b"ok\nx\n\xe2\x82x",
            b"ok\nx\n\xff",
        ] {
            for split in 0..=text.len() {
                let file = text[..split].chain(&text[split..]);
                assert_eq!(
                    read(file, 1, Some(1), false, || Ok(())).unwrap(),
                    LineRead::NotUtf8(3)
                );
            }
        }
    }

    #[test]
    fn only_the_first_requested_line_can_be_cut() {
        let prefix = "x".repeat(LIMIT - 1);
        let long = format!("{prefix}é{}\n", "a".repeat(3 * CHUNK));
        let data = format!("small\n{long}tail");
        let small = scan(data.as_bytes(), 1, None);
        assert_eq!(small.text, "small\n");
        assert_eq!(small.cut, None);
        assert_eq!(small.version, None);
        let big = scan(data.as_bytes(), 2, None);
        assert_eq!(big.text, prefix);
        assert_eq!(big.cut, Some(long.len() as u64));
        assert_eq!(big.total, 3);
        assert_eq!(big.version, None);
        let tail = scan(data.as_bytes(), 3, None);
        assert_eq!(tail.text, "tail");
        assert_eq!(tail.version, None);

        let line = format!("{}\n", "x".repeat(99));
        let data = line.repeat(200);
        let lines = scan(data.as_bytes(), 1, None);
        assert_eq!(lines.text, line.repeat(LIMIT / 100));
        assert_eq!(lines.total, 200);
        assert_eq!(lines.version, None);
    }
}
