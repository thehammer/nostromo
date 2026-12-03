//! What a run's output becomes before it leaves the runner.
//!
//! The command's output is untrusted text: it can carry terminal escape
//! sequences (colours, cursor moves, an OSC 8 hyperlink, an OSC 52 clipboard
//! write), control characters, and Unicode controls that reorder or hide text.
//! It is cleaned **once, here, in the daemon**, so every consumer (the card, a
//! copy, a later "send to agent") gets plain text and does nothing further.
//! The rule, in full:
//!
//! * invalid UTF-8 becomes U+FFFD (a character split across two reads is held
//!   back until its end arrives, by [`decodable_prefix`]);
//! * ANSI/VT escape sequences are removed: CSI (`ESC [ … final`), OSC, DCS,
//!   SOS, PM and APC strings (up to BEL, ST, or, so a stray opener cannot
//!   swallow the rest of the output, a newline), the other `ESC` sequences,
//!   and the 8-bit introducers U+009B and U+009D;
//! * `\r\n` is `\n`, and a bare `\r` is a newline (a progress bar's rewrites
//!   become lines; nothing is overwritten);
//! * `\n` and `\t` are kept; every other control character (C0, DEL, C1) is
//!   dropped;
//! * every other invisible character ([`is_invisible`]: bidirectional
//!   controls and isolates, zero-width and tag characters, variation
//!   selectors, fillers, …) becomes [`PLACEHOLDER`], so it is seen to have
//!   been there and hides and reorders nothing;
//! * a line longer than the line cap is cut and ends in [`LINE_CUT`]; the rest
//!   of the line is dropped.
//!
//! The byte counts and the head/tail caps of [`super::output::OutputBuffer`]
//! apply to what comes out of here. The state machine runs across reads, so a
//! sequence split between two reads is still removed whole.

use super::output::decodable_prefix;
use crate::data::work::is_invisible;

/// What an invisible, non-control character becomes: visible, and harmless.
pub const PLACEHOLDER: char = '\u{FFFD}';

/// The end of a line that was cut.
pub const LINE_CUT: &str = "… [line cut]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// After `ESC`.
    Esc,
    /// In a CSI sequence: parameters and intermediates, then a final.
    Csi,
    /// In an `ESC` + intermediates sequence (`ESC ( B`), waiting for the final.
    Nf,
    /// In an OSC-style string, up to BEL, ST or a newline.
    Str,
    /// An `ESC` inside such a string: `\` ends it, anything else starts a new
    /// escape.
    StrEsc,
}

/// A streaming sanitiser: one per run, fed the raw bytes as they are read.
#[derive(Debug)]
pub struct Sanitizer {
    state: State,
    /// The last character was `\r` (a following `\n` is the same line break).
    after_cr: bool,
    /// Bytes of the current output line so far.
    line_len: usize,
    /// The current line was cut: drop the rest of it.
    cutting: bool,
    /// Content bytes a line may hold before it is cut (the marker follows).
    line_limit: usize,
    /// The start of a multi-byte character the next read completes.
    carry: Vec<u8>,
}

impl Sanitizer {
    /// A sanitiser whose lines end within `line_cap` bytes, the [`LINE_CUT`]
    /// marker included (when the cap is shorter than the marker, every line
    /// that gets any content is cut at once).
    pub fn new(line_cap: usize) -> Self {
        Self {
            state: State::Ground,
            after_cr: false,
            line_len: 0,
            cutting: false,
            line_limit: line_cap.saturating_sub(LINE_CUT.len()),
            carry: Vec::new(),
        }
    }

    /// The clean text of `bytes` (and of what an earlier read left unfinished).
    pub fn push(&mut self, bytes: &[u8]) -> String {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(bytes);
        let take = decodable_prefix(&buf);
        self.carry = buf.split_off(take);
        let mut out = String::with_capacity(buf.len());
        for c in String::from_utf8_lossy(&buf).chars() {
            self.step(c, &mut out);
        }
        out
    }

    /// The output is complete: a character left unfinished is one invalid
    /// byte sequence, and an unterminated escape is dropped.
    pub fn finish(&mut self) -> String {
        let carry = std::mem::take(&mut self.carry);
        let mut out = String::new();
        for c in String::from_utf8_lossy(&carry).chars() {
            self.step(c, &mut out);
        }
        self.state = State::Ground;
        out
    }

    fn step(&mut self, c: char, out: &mut String) {
        let mut next = Some(c);
        while let Some(c) = next.take() {
            match self.state {
                State::Ground => self.ground(c, out),
                State::Esc => next = self.after_esc(c),
                State::Csi => match c {
                    '\u{20}'..='\u{3f}' => {}
                    '\u{40}'..='\u{7e}' => self.state = State::Ground,
                    _ => {
                        self.state = State::Ground;
                        next = Some(c);
                    }
                },
                State::Nf => match c {
                    '\u{20}'..='\u{2f}' => {}
                    '\u{30}'..='\u{7e}' => self.state = State::Ground,
                    _ => {
                        self.state = State::Ground;
                        next = Some(c);
                    }
                },
                State::Str => match c {
                    '\u{07}' | '\u{9c}' => self.state = State::Ground,
                    '\u{1b}' => self.state = State::StrEsc,
                    '\n' => {
                        self.state = State::Ground;
                        next = Some(c);
                    }
                    _ => {}
                },
                State::StrEsc => {
                    if c == '\\' {
                        self.state = State::Ground;
                    } else {
                        // The string was cut short by a new escape.
                        self.state = State::Esc;
                        next = Some(c);
                    }
                }
            }
        }
    }

    /// The character after an `ESC`. Returns it back when it is not part of
    /// the sequence (a lone `ESC` is dropped alone).
    fn after_esc(&mut self, c: char) -> Option<char> {
        match c {
            '[' => self.state = State::Csi,
            // OSC, DCS, SOS, PM, APC.
            ']' | 'P' | 'X' | '^' | '_' => self.state = State::Str,
            '\u{20}'..='\u{2f}' => self.state = State::Nf,
            // Fe, Fp, Fs: a single final character.
            '\u{30}'..='\u{7e}' => self.state = State::Ground,
            _ => {
                self.state = State::Ground;
                return Some(c);
            }
        }
        None
    }

    fn ground(&mut self, c: char, out: &mut String) {
        let after_cr = std::mem::take(&mut self.after_cr);
        match c {
            '\u{1b}' => self.state = State::Esc,
            '\u{9b}' => self.state = State::Csi,
            '\u{9d}' => self.state = State::Str,
            '\r' => {
                self.put('\n', out);
                self.after_cr = true;
            }
            // The other half of a `\r\n`.
            '\n' if after_cr => {}
            '\n' | '\t' => self.put(c, out),
            c if c.is_control() => {}
            c if is_invisible(c) => self.put(PLACEHOLDER, out),
            c => self.put(c, out),
        }
    }

    /// One clean character, with the line cap applied.
    fn put(&mut self, c: char, out: &mut String) {
        if c == '\n' {
            out.push('\n');
            self.line_len = 0;
            self.cutting = false;
            return;
        }
        if self.cutting {
            return;
        }
        let width = c.len_utf8();
        if self.line_len + width > self.line_limit {
            out.push_str(LINE_CUT);
            self.cutting = true;
            return;
        }
        out.push(c);
        self.line_len += width;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};

    /// A line cap no test line reaches.
    const BIG: usize = 1 << 20;

    /// The clean text of `bytes` pushed at once, then finished.
    fn clean(bytes: &[u8]) -> String {
        clean_with(BIG, bytes)
    }

    fn clean_with(cap: usize, bytes: &[u8]) -> String {
        let mut s = Sanitizer::new(cap);
        let mut out = s.push(bytes);
        out.push_str(&s.finish());
        out
    }

    /// The clean text of `chunks` pushed one after another, then finished.
    fn clean_chunked(cap: usize, chunks: &[&[u8]]) -> String {
        let mut s = Sanitizer::new(cap);
        let mut out = String::new();
        for c in chunks {
            out.push_str(&s.push(c));
        }
        out.push_str(&s.finish());
        out
    }

    // ── escape sequences ─────────────────────────────────────────────────────

    #[test]
    fn colours_and_text_attributes_are_removed_and_the_text_stays() {
        assert_eq!(clean(b"\x1b[31mred\x1b[0m"), "red");
        assert_eq!(
            clean(b"\x1b[1;38;5;196mbold red\x1b[m done"),
            "bold red done"
        );
        assert_eq!(clean(b"\x1b[38;2;1;2;3mtruecolour\x1b[0m"), "truecolour");
    }

    #[test]
    fn cursor_moves_and_screen_erases_are_removed() {
        assert_eq!(clean(b"\x1b[2J\x1b[Hcleared"), "cleared");
        assert_eq!(clean(b"\x1b[10;20Hx\x1b[3Ay\x1b[2Kz\x1b[?25l"), "xyz");
        assert_eq!(clean(b"a\x1b[?1049hb\x1b[?1049lc"), "abc");
    }

    #[test]
    fn an_osc_8_hyperlink_loses_its_target_and_keeps_its_text() {
        let st = b"\x1b]8;;http://evil.example\x1b\\link\x1b]8;;\x1b\\";
        assert_eq!(clean(st), "link");
        let bel = b"\x1b]8;id=1;http://evil.example\x07link\x1b]8;;\x07";
        assert_eq!(clean(bel), "link");
        assert!(!clean(st).contains("evil"));
    }

    #[test]
    fn an_osc_52_clipboard_write_is_removed() {
        assert_eq!(clean(b"before\x1b]52;c;ZXZpbA==\x07after"), "beforeafter");
        assert_eq!(clean(b"x\x1b]52;c;ZXZpbA==\x1b\\y"), "xy");
        assert_eq!(clean(b"\x1b]0;window title\x07text"), "text");
    }

    #[test]
    fn dcs_sos_pm_and_apc_strings_are_removed() {
        for opener in ["P", "X", "^", "_"] {
            let input = format!("a\x1b{opener}some payload\x1b\\b");
            assert_eq!(clean(input.as_bytes()), "ab", "ESC {opener}");
        }
        assert_eq!(clean(b"\x1bP1$r0m\x1b\\after"), "after");
    }

    #[test]
    fn a_stray_osc_opener_swallows_only_the_rest_of_its_line() {
        assert_eq!(
            clean(b"a\x1b]0;never terminated\nnext line\nthird\n"),
            "a\nnext line\nthird\n"
        );
        assert_eq!(clean(b"\x1bPnever ended\nstill here"), "\nstill here");
    }

    #[test]
    fn an_unterminated_csi_does_not_eat_the_rest_of_the_output() {
        assert_eq!(clean(b"a\x1b[31\nrest\n"), "a\nrest\n");
        assert_eq!(clean(b"a\x1b[3"), "a");
    }

    #[test]
    fn an_osc_cut_short_by_a_new_escape_sequence_ends_there() {
        assert_eq!(clean(b"\x1b]0;title\x1b[31mred"), "red");
    }

    #[test]
    fn two_character_escapes_and_character_set_selections_are_removed() {
        assert_eq!(clean(b"a\x1b=b\x1b>c\x1bcd\x1b7e\x1b8f"), "abcdef");
        assert_eq!(clean(b"x\x1b(By\x1b)0z"), "xyz");
        assert_eq!(clean(b"a\x1b\nb"), "a\nb", "a lone ESC is dropped alone");
    }

    #[test]
    fn the_eight_bit_csi_and_osc_introducers_are_sequences_too() {
        assert_eq!(clean("\u{9b}31mred".as_bytes()), "red");
        assert_eq!(clean("a\u{9d}0;title\u{7}b".as_bytes()), "ab");
        assert_eq!(clean("a\u{9d}0;title\u{9c}b".as_bytes()), "ab");
    }

    // ── line ends ────────────────────────────────────────────────────────────

    #[test]
    fn crlf_is_one_newline_and_a_bare_cr_is_a_newline() {
        assert_eq!(clean(b"a\r\nb\r\n"), "a\nb\n");
        assert_eq!(clean(b"a\rb"), "a\nb");
        assert_eq!(clean(b"a\r\r\nb"), "a\n\nb", "a bare CR, then a CRLF");
    }

    #[test]
    fn a_progress_bars_carriage_return_rewrites_become_lines() {
        assert_eq!(clean(b"10%\r50%\r100%\n"), "10%\n50%\n100%\n");
    }

    #[test]
    fn a_crlf_split_between_two_reads_is_still_one_newline() {
        assert_eq!(clean_chunked(BIG, &[b"a\r", b"\nb"]), "a\nb");
    }

    // ── controls ─────────────────────────────────────────────────────────────

    #[test]
    fn tab_and_newline_are_kept() {
        assert_eq!(clean(b"a\tb\nc\t\td"), "a\tb\nc\t\td");
    }

    #[test]
    fn every_other_c0_control_and_delete_is_dropped() {
        for b in 0u8..=0x1f {
            if matches!(b, b'\t' | b'\n' | b'\r' | 0x1b) {
                continue;
            }
            assert_eq!(clean(&[b'a', b, b'b']), "ab", "control {b:#04x}");
        }
        assert_eq!(clean(b"a\x7fb"), "ab", "DEL");
        assert_eq!(clean(b"a\x00b\x07c\x08d\x0ce"), "abcde", "NUL, BEL, BS, FF");
    }

    #[test]
    fn c1_controls_are_dropped() {
        for cp in 0x80u32..=0x9f {
            // U+009B and U+009D begin sequences (above); U+009C ends one.
            if matches!(cp, 0x9b | 0x9d) {
                continue;
            }
            let c = char::from_u32(cp).unwrap();
            assert_eq!(clean(format!("a{c}b").as_bytes()), "ab", "U+{cp:04X}");
        }
    }

    // ── invisible characters and bad UTF-8 ───────────────────────────────────

    #[test]
    fn invisible_characters_that_reorder_or_hide_text_become_a_visible_placeholder() {
        let invisible = [
            ('\u{202A}', "left-to-right embedding"),
            ('\u{202B}', "right-to-left embedding"),
            ('\u{202C}', "pop directional formatting"),
            ('\u{202D}', "left-to-right override"),
            ('\u{202E}', "right-to-left override"),
            ('\u{2066}', "left-to-right isolate"),
            ('\u{2067}', "right-to-left isolate"),
            ('\u{2068}', "first strong isolate"),
            ('\u{2069}', "pop directional isolate"),
            ('\u{200D}', "zero width joiner"),
            ('\u{200B}', "zero width space"),
            ('\u{200C}', "zero width non-joiner"),
            ('\u{FEFF}', "zero width no-break space"),
            ('\u{E0041}', "tag latin capital letter a"),
            ('\u{FE0F}', "variation selector 16"),
            ('\u{2028}', "line separator"),
        ];
        for (c, name) in invisible {
            assert_eq!(
                clean(format!("a{c}b").as_bytes()),
                format!("a{PLACEHOLDER}b"),
                "{name}"
            );
        }
    }

    #[test]
    fn invalid_utf8_becomes_the_replacement_character() {
        assert_eq!(clean(b"a\xffb"), format!("a{PLACEHOLDER}b"));
        assert_eq!(clean(b"a\xc3(b"), format!("a{PLACEHOLDER}(b"));
        let lone_continuation = clean(b"a\x80b");
        assert_eq!(lone_continuation, format!("a{PLACEHOLDER}b"));
    }

    #[test]
    fn a_character_split_across_two_reads_is_held_back_and_whole_when_it_completes() {
        for text in ["é", "€", "😀", "日"] {
            let bytes = text.as_bytes();
            for cut in 1..bytes.len() {
                let mut s = Sanitizer::new(BIG);
                let first = s.push(&[b"x".as_slice(), &bytes[..cut]].concat());
                assert_eq!(
                    first, "x",
                    "{text} cut after {cut} byte(s): the start is held back"
                );
                let second = s.push(&[&bytes[cut..], b"y".as_slice()].concat());
                assert_eq!(second, format!("{text}y"));
            }
        }
    }

    #[test]
    fn a_split_character_is_held_back_even_when_an_invalid_byte_comes_earlier_in_the_buffer() {
        let euro = "€".as_bytes();
        let mut s = Sanitizer::new(BIG);
        let first = s.push(&[b"a\xffb".as_slice(), &euro[..2]].concat());
        assert_eq!(
            first,
            format!("a{PLACEHOLDER}b"),
            "the euro sign's start waits"
        );
        let second = s.push(&[&euro[2..], b"!".as_slice()].concat());
        assert_eq!(second, "€!");
        assert!(s.finish().is_empty());
    }

    #[test]
    fn finish_flushes_a_dangling_partial_character_as_one_replacement() {
        let mut s = Sanitizer::new(BIG);
        assert_eq!(s.push(&"é".as_bytes()[..1]), "");
        assert_eq!(s.finish(), PLACEHOLDER.to_string());
        let mut s = Sanitizer::new(BIG);
        assert_eq!(s.push(&"😀".as_bytes()[..3]), "");
        assert_eq!(s.finish(), PLACEHOLDER.to_string());
    }

    #[test]
    fn finish_drops_an_unterminated_escape() {
        let mut s = Sanitizer::new(BIG);
        let mut out = s.push(b"a\x1b]52;c;ZXZp");
        out.push_str(&s.finish());
        assert_eq!(out, "a");
    }

    // ── the line cap ─────────────────────────────────────────────────────────

    #[test]
    fn a_line_over_the_cap_ends_in_the_marker_within_the_cap_and_the_next_line_is_untouched() {
        let cap = 64;
        let mut input = vec![b'x'; 200];
        input.extend_from_slice(b"\nnext\n");
        let out = clean_with(cap, &input);
        let mut lines = out.split('\n');
        let first = lines.next().unwrap();
        assert!(first.ends_with(LINE_CUT), "{first:?}");
        assert_eq!(first.len(), cap, "the marker is inside the cap");
        assert!(first.starts_with("xxxx"));
        assert_eq!(
            lines.next(),
            Some("next"),
            "the following line is unaffected"
        );
        assert_eq!(lines.next(), Some(""));
    }

    #[test]
    fn a_line_that_fits_before_the_marker_is_not_cut_and_one_byte_more_is() {
        let cap = 64;
        let room = cap - LINE_CUT.len();
        let fits = format!("{}\n", "x".repeat(room));
        assert_eq!(clean_with(cap, fits.as_bytes()), fits);
        let over = format!("{}\n", "x".repeat(room + 1));
        let out = clean_with(cap, over.as_bytes());
        assert_eq!(out, format!("{}{LINE_CUT}\n", "x".repeat(room)));
    }

    #[test]
    fn a_long_line_arriving_in_many_small_reads_is_cut_the_same_way() {
        let cap = 100;
        let line = vec![b'y'; 10_000];
        let whole = clean_with(cap, &[line.clone(), b"\nafter\n".to_vec()].concat());
        let chunks: Vec<&[u8]> = line.chunks(7).collect();
        let mut all = chunks;
        all.push(b"\nafter\n");
        assert_eq!(clean_chunked(cap, &all), whole);
        assert_eq!(whole.lines().next().unwrap().len(), cap);
        assert!(whole.ends_with("after\n"));
    }

    #[test]
    fn a_cut_never_splits_a_character_and_stays_within_the_cap() {
        for cap in [40usize, 41, 42, 63, 64] {
            let out = clean_with(cap, "€".repeat(500).as_bytes());
            assert!(out.len() <= cap, "cap {cap}: {} bytes", out.len());
            assert!(out.ends_with(LINE_CUT), "cap {cap}");
        }
    }

    #[test]
    fn a_cap_shorter_than_the_marker_cuts_every_line_that_has_any_content() {
        let out = clean_with(5, b"abc\n\nd");
        assert_eq!(out, format!("{LINE_CUT}\n\n{LINE_CUT}"));
    }

    // ── properties ───────────────────────────────────────────────────────────

    /// Inputs that exercise every state: escapes of each kind, terminators,
    /// line ends, multibyte and invalid UTF-8, invisible characters, a line
    /// that gets cut.
    fn corpus() -> Vec<Vec<u8>> {
        let long = vec![b'q'; 300];
        let mut inputs: Vec<Vec<u8>> = [
            &b"\x1b[31mred\x1b[0m plain"[..],
            b"\x1b[2J\x1b[H\x1b[10;20Hx",
            b"\x1b]8;;http://evil.example\x1b\\link\x1b]8;;\x1b\\",
            b"\x1b]52;c;ZXZpbA==\x07clip",
            b"\x1bPdcs payload\x1b\\after",
            b"a\x1b]0;stray\nnext\n",
            b"a\x1b[3\nb",
            b"x\x1b(By\x1b=z",
            b"a\r\nb\rc\r\r\nd",
            b"10%\r50%\r100%\n",
            b"a\xffb\xc3(c\x80d",
            "\u{9b}31m\u{9d}0;t\u{7}end".as_bytes(),
            "é€😀日 a\u{202E}b\u{200D}c\u{E0041}d\u{FE0F}".as_bytes(),
            b"tab\there\x00nul\x07bel\x7fdel",
        ]
        .iter()
        .map(|b| b.to_vec())
        .collect();
        let mut with_long = long.clone();
        with_long.extend_from_slice(b"\nshort\n");
        inputs.push(with_long);
        inputs
    }

    #[test]
    fn a_sequence_split_across_two_reads_at_every_byte_offset_gives_the_same_text() {
        for cap in [BIG, 64] {
            for input in corpus() {
                let whole = clean_with(cap, &input);
                for cut in 0..=input.len() {
                    assert_eq!(
                        clean_chunked(cap, &[&input[..cut], &input[cut..]]),
                        whole,
                        "cap {cap}, input {input:?} split at {cut}"
                    );
                }
                let singles: Vec<&[u8]> = input.chunks(1).collect();
                assert_eq!(
                    clean_chunked(cap, &singles),
                    whole,
                    "cap {cap}, input {input:?} one byte at a time"
                );
            }
        }
    }

    #[test]
    fn whatever_the_bytes_and_however_they_arrive_the_text_is_clean_and_bounded() {
        // Pieces that build and break escapes, characters and lines.
        let pieces: &[&[u8]] = &[
            b"\x1b",
            b"[",
            b"]",
            b"P",
            b"_",
            b"\\",
            b"\x07",
            b"\r",
            b"\n",
            b"\t",
            b"\x00",
            b"\x7f",
            b"31m",
            b"8;;",
            b"http://x.example",
            b"ZXZpbA==",
            b"abc",
            b" ",
            b"\xff",
            b"\xc3",
            b"\xa9",
            "é".as_bytes(),
            "€".as_bytes(),
            "😀".as_bytes(),
            "\u{202E}".as_bytes(),
            "\u{200D}".as_bytes(),
            "\u{9b}".as_bytes(),
            "\u{9d}".as_bytes(),
            "\u{85}".as_bytes(),
            b"xxxxxxxxxxxxxxxxxxxx",
        ];
        let mut rng = StdRng::seed_from_u64(0x5a17_17e5);
        for round in 0..3_000 {
            let mut input = Vec::new();
            for _ in 0..rng.gen_range(1..40) {
                input.extend_from_slice(pieces[rng.gen_range(0..pieces.len())]);
            }
            let cap = [BIG, 80, 33][rng.gen_range(0..3)];
            let whole = clean_with(cap, &input);

            // The same text however the bytes are cut into reads.
            let mut chunks: Vec<&[u8]> = Vec::new();
            let mut at = 0;
            while at < input.len() {
                let n = rng.gen_range(1..=6).min(input.len() - at);
                chunks.push(&input[at..at + n]);
                at += n;
            }
            assert_eq!(
                clean_chunked(cap, &chunks),
                whole,
                "round {round}: {input:?}"
            );

            for c in whole.chars() {
                assert!(
                    c == '\n' || c == '\t' || !c.is_control(),
                    "round {round}: a control character {c:?} got through"
                );
                assert!(
                    !is_invisible(c) || c == '\n' || c == '\t',
                    "round {round}: an invisible character {c:?} got through"
                );
            }
            for line in whole.split('\n') {
                assert!(
                    line.len() <= cap.max(LINE_CUT.len()),
                    "round {round}: a {} byte line under a cap of {cap}",
                    line.len()
                );
            }
        }
    }
}
