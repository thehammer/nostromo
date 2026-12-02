//! A run's output: the head and the tail within a line and byte budget, with
//! the number of lines between them. Memory is bounded by the budget whatever
//! the command prints, and each byte is touched once (O(bytes)).
//!
//! The buffer holds what [`super::sanitize::Sanitizer`] let through (plain UTF-8
//! text, lines ending at `\n`), so every count here is of the clean text. The
//! sanitiser cuts a long line with a visible marker; the per-line cap here is
//! the memory bound that holds whatever is pushed (a line over it keeps its
//! first bytes; the rest is dropped and still counted in `raw_bytes`).

use std::collections::VecDeque;

use crate::ipc::protocol::RunOutputWire;

#[derive(Debug)]
pub struct OutputBuffer {
    head_max_lines: u64,
    head_budget: usize,
    tail_max_lines: usize,
    tail_max_bytes: usize,
    max_line: usize,
    head: Vec<u8>,
    head_lines: u64,
    head_full: bool,
    tail: VecDeque<Vec<u8>>,
    tail_bytes: usize,
    /// The line being read (no `\n` yet), capped at `max_line`.
    open: Vec<u8>,
    /// Lines ended by a newline (or by `finish`), kept or not.
    lines: u64,
    omitted: u64,
    raw_bytes: u64,
}

impl OutputBuffer {
    /// A buffer keeping at most `max_lines` lines and `max_bytes` bytes in
    /// all, half for the head and half for the tail.
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        let half_bytes = (max_bytes / 2).max(1);
        let max_line = line_cap(max_bytes);
        Self {
            head_max_lines: (max_lines / 2).max(1) as u64,
            // A line is accepted while the head is under this, so the head
            // ends within `half_bytes` even after its last line.
            head_budget: half_bytes.saturating_sub(max_line + 1).max(1),
            tail_max_lines: (max_lines / 2).max(1),
            tail_max_bytes: half_bytes,
            max_line,
            head: Vec::new(),
            head_lines: 0,
            head_full: false,
            tail: VecDeque::new(),
            tail_bytes: 0,
            open: Vec::new(),
            lines: 0,
            omitted: 0,
            raw_bytes: 0,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.raw_bytes += bytes.len() as u64;
        for segment in bytes.split_inclusive(|b| *b == b'\n') {
            let ends_line = segment.ends_with(b"\n");
            let body = if ends_line {
                &segment[..segment.len() - 1]
            } else {
                segment
            };
            let room = self.max_line.saturating_sub(self.open.len());
            self.open.extend_from_slice(&body[..body.len().min(room)]);
            if ends_line {
                self.end_line(true);
            }
        }
    }

    /// The output is complete: a last line with no newline counts as a line.
    pub fn finish(&mut self) {
        if !self.open.is_empty() {
            self.end_line(false);
        }
    }

    /// Has the head taken all it keeps? From then on new lines go to the tail.
    pub fn head_full(&self) -> bool {
        self.head_full
    }

    /// Lines ended so far (kept or omitted).
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// Lines ended that the head does not hold.
    pub fn lines_after_head(&self) -> u64 {
        self.lines - self.head_lines
    }

    /// Bytes pushed (every byte, kept or not).
    pub fn raw_bytes(&self) -> u64 {
        self.raw_bytes
    }

    /// Bytes held now (the bound the memory cap counts).
    pub fn held_bytes(&self) -> usize {
        self.head.len() + self.tail_bytes + self.open.len()
    }

    /// The output as it stands, the open line included.
    pub fn wire(&self) -> RunOutputWire {
        let mut head = self.head.clone();
        let mut tail: Vec<u8> = Vec::with_capacity(self.tail_bytes + self.open.len());
        for line in &self.tail {
            tail.extend_from_slice(line);
        }
        if self.head_full {
            tail.extend_from_slice(&self.open);
        } else {
            head.extend_from_slice(&self.open);
        }
        RunOutputWire {
            head: String::from_utf8_lossy(&head).into_owned(),
            tail: String::from_utf8_lossy(&tail).into_owned(),
            omitted_lines: self.omitted,
        }
    }

    fn end_line(&mut self, newline: bool) {
        let mut line = std::mem::take(&mut self.open);
        if newline {
            line.push(b'\n');
        }
        self.lines += 1;
        if !self.head_full {
            self.head.extend_from_slice(&line);
            self.head_lines += 1;
            if self.head_lines >= self.head_max_lines || self.head.len() >= self.head_budget {
                self.head_full = true;
            }
            return;
        }
        self.tail_bytes += line.len();
        self.tail.push_back(line);
        while self.tail.len() > self.tail_max_lines || self.tail_bytes > self.tail_max_bytes {
            match self.tail.pop_front() {
                Some(old) => {
                    self.tail_bytes -= old.len();
                    self.omitted += 1;
                }
                None => break,
            }
        }
    }
}

/// The longest line the output keeps, for a total of `max_bytes`.
pub fn line_cap(max_bytes: usize) -> usize {
    (max_bytes / 8).max(1)
}

/// How many leading bytes of `buf` can be decoded now: all of them, unless
/// the end is the start of a multi-byte character the next read completes
/// (an invalid byte earlier in `buf` does not hide that: it is skipped).
pub fn decodable_prefix(buf: &[u8]) -> usize {
    let mut at = 0;
    loop {
        match std::str::from_utf8(&buf[at..]) {
            Ok(_) => return buf.len(),
            Err(e) => match e.error_len() {
                None => return at + e.valid_up_to(),
                Some(bad) => at += e.valid_up_to() + bad,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_output_is_all_head() {
        let mut b = OutputBuffer::new(2000, 256 * 1024);
        b.push(b"a\nb\nc");
        b.finish();
        let w = b.wire();
        assert_eq!(w.head, "a\nb\nc");
        assert_eq!(w.tail, "");
        assert_eq!(w.omitted_lines, 0);
        assert_eq!(b.lines(), 3);
    }

    #[test]
    fn a_flood_keeps_head_and_tail_and_counts_the_rest_exactly() {
        let mut b = OutputBuffer::new(2000, 256 * 1024);
        let mut total = 0u64;
        for chunk in 0..1000 {
            let mut data = Vec::new();
            for i in 0..100 {
                data.extend_from_slice(format!("line {}\n", chunk * 100 + i).as_bytes());
            }
            total += data.len() as u64;
            b.push(&data);
            assert!(b.held_bytes() <= 256 * 1024);
        }
        b.finish();
        let w = b.wire();
        let head_lines = w.head.lines().count() as u64;
        let tail_lines = w.tail.lines().count() as u64;
        assert!(head_lines + tail_lines <= 2000);
        assert_eq!(head_lines + tail_lines + w.omitted_lines, 100_000);
        assert!(w.head.starts_with("line 0\n"));
        assert!(w.tail.ends_with("line 99999\n"));
        assert_eq!(b.raw_bytes(), total);
        assert!(w.head.len() + w.tail.len() <= 256 * 1024);
    }

    #[test]
    fn one_endless_line_stays_bounded() {
        let mut b = OutputBuffer::new(2000, 256 * 1024);
        for _ in 0..1000 {
            b.push(&[b'x'; 10_000]);
        }
        assert!(b.held_bytes() <= 256 * 1024);
        b.finish();
        assert_eq!(b.lines(), 1);
        assert_eq!(b.raw_bytes(), 10_000_000);
    }

    #[test]
    fn a_split_character_is_held_back_until_complete() {
        let bytes = "é".as_bytes();
        assert_eq!(decodable_prefix(&bytes[..1]), 0);
        assert_eq!(decodable_prefix(bytes), 2);
        assert_eq!(decodable_prefix(b"a\xffb"), 3);
    }

    #[test]
    fn a_split_character_is_held_back_even_after_an_invalid_byte() {
        let mut buf = b"a\xffb".to_vec();
        buf.extend_from_slice(&"é".as_bytes()[..1]);
        assert_eq!(decodable_prefix(&buf), 3);
        let mut buf = b"\xff\xfe".to_vec();
        buf.extend_from_slice(&"€".as_bytes()[..2]);
        assert_eq!(decodable_prefix(&buf), 2);
    }
}
