use vte::{Params, Perform};

use super::{Cell, Span, Style, Terminal};

#[derive(Default)]
pub(super) struct Parser {
    inner: vte::Parser<{ super::OSC_LIMIT }>,
    utf8_remaining: usize,
    in_sequence: bool,
}

impl Parser {
    pub(super) fn feed(&mut self, out: &mut Buffered<'_>, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        // The graphics stream splits text immediately after every ESC.
        // Resume batching once a vte callback confirms ground state.
        if self.utf8_remaining != 0
            && !self.in_sequence
            && let Some((tail, rest)) =
                bytes.split_at_checked(self.utf8_remaining)
            && tail.iter().all(|b| b & 0xc0 == 0x80)
        {
            self.advance(out, tail);
            bytes = rest;
        }
        if self.utf8_remaining != 0 {
            out.dispatched = false;
            self.advance(out, bytes);
            self.in_sequence = bytes.last() == Some(&0x1b)
                || (self.in_sequence && !out.dispatched);
            return;
        }
        if self.in_sequence {
            out.dispatched = false;
            let used = self.inner.advance_until_terminated(out, bytes);
            if !out.dispatched {
                self.utf8_remaining = trailing_utf8(bytes);
                return;
            }
            self.in_sequence = false;
            bytes = &bytes[used..];
        }
        // Bytes after a synchronized frame can start a partial repaint.
        if !bytes.is_empty() && out.terminal.synchronized_update_complete() {
            out.terminal.finish_synchronized_update();
        }
        while !bytes.is_empty() {
            let ascii = printable_prefix(bytes);
            let len = ascii.len();
            // At the line limit the first character determines which
            // capture limit was reached first.
            if matches!(bytes.get(len), Some(0x80..))
                && !out
                    .terminal
                    .command_output
                    .at_line_limit(out.terminal.output_limits)
            {
                let end = memchr::memchr3(b'\r', b'\n', 0x1b, &bytes[len..])
                    .map_or(bytes.len(), |n| len + n);
                let Ok(text) = std::str::from_utf8(&bytes[..end]) else {
                    break;
                };
                out.flush();
                let used = out.terminal.print_unicode(text);
                if used < end {
                    self.advance(out, &bytes[used..end]);
                }
                bytes = &bytes[end..];
            } else if len > 0 {
                out.flush();
                Buffered::write_ascii(out.terminal, ascii);
                bytes = &bytes[len..];
            }
            match bytes {
                [b'\r', b'\n', rest @ ..] => {
                    out.flush();
                    let term = &mut *out.terminal;
                    term.command_output.carriage_return = true;
                    term.command_output.append("\n", term.output_limits);
                    if matches!(rest, [b' '..=b'~', _, _, ..])
                        && term.can_batch_lines()
                    {
                        bytes = term.scroll_lines(rest);
                    } else {
                        term.next_line();
                        bytes = rest;
                    }
                }
                [byte @ (b'\r' | b'\n'), rest @ ..] => {
                    out.execute(*byte);
                    bytes = rest;
                }
                _ => break,
            }
        }
        self.in_sequence = bytes.last() == Some(&0x1b);
        self.advance(out, bytes);
    }

    pub(super) fn advance<P: Perform>(
        &mut self,
        performer: &mut P,
        mut bytes: &[u8],
    ) {
        // Finish split UTF-8 separately: vte 0.15 can skip a following
        // control byte when its partial-character buffer also contains it.
        while self.utf8_remaining > 0 && !bytes.is_empty() {
            self.inner.advance(performer, &bytes[..1]);
            self.utf8_remaining = if bytes[0] & 0xc0 == 0x80 {
                self.utf8_remaining - 1
            } else {
                utf8_continuations(bytes[0])
            };
            bytes = &bytes[1..];
        }
        if bytes.is_empty() {
            return;
        }
        self.inner.advance(performer, bytes);
        self.utf8_remaining = trailing_utf8(bytes);
    }
}

fn trailing_utf8(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rev()
        .take(4)
        .enumerate()
        .find(|(_, byte)| **byte & 0xc0 != 0x80)
        .map_or(0, |(trailing, byte)| {
            utf8_continuations(*byte).saturating_sub(trailing)
        })
}

pub(super) fn printable_prefix(bytes: &[u8]) -> &str {
    let mut start = 0;
    for chunk in bytes.as_chunks::<16>().0 {
        // Evaluate a whole vector before branching.
        if !chunk
            .iter()
            .fold(true, |ok, b| ok & (b' '..=b'~').contains(b))
        {
            break;
        }
        start += 16;
    }
    let end = start
        + bytes[start..]
            .iter()
            .take_while(|b| matches!(b, b' '..=b'~'))
            .count();
    // SAFETY: Both loops include only bytes in 0x20..=0x7e.
    let prefix = &bytes[..end];
    debug_assert!(prefix.is_ascii());
    unsafe { std::str::from_utf8_unchecked(prefix) }
}

fn utf8_continuations(byte: u8) -> usize {
    match byte {
        0xc2..=0xdf => 1,
        0xe0..=0xef => 2,
        0xf0..=0xf4 => 3,
        _ => 0,
    }
}

impl Perform for Terminal {
    #[inline]
    fn print(&mut self, ch: char) {
        if ('\u{80}'..='\u{9f}').contains(&ch) {
            return self.execute(ch as u8);
        }
        let ch = if self.charsets[self.active_charset] {
            graphics(ch)
        } else {
            ch
        };
        self.preceding = Some(ch);
        self.put(ch);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            7 => self.bell(),
            b'\r' => {
                self.cursor.0 = 0;
                self.pending_wrap = false;
            }
            b'\n' | 0x0b | 0x0c | 0x84 => {
                self.rows[self.cursor.1].wrapped = None;
                self.linefeed();
                if self.newline_mode {
                    self.cursor.0 = 0;
                }
            }
            8 => {
                self.cursor.0 = self.cursor.0.saturating_sub(1);
                self.pending_wrap = false;
            }
            b'\t' => self.tab(1, false),
            0x0e => self.active_charset = 1,
            0x0f => self.active_charset = 0,
            0x85 => self.next_line(),
            0x88 => self.tabs[self.cursor.0] = true,
            0x8d => self.reverse_index(),
            _ => (),
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore {
            return;
        }
        match (intermediates, byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => {
                self.rows[self.cursor.1].wrapped = None;
                self.linefeed();
            }
            ([], b'E') => self.next_line(),
            ([], b'H') => self.tabs[self.cursor.0] = true,
            ([], b'M') => self.reverse_index(),
            ([], b'=') => self.application_keypad = true,
            ([], b'>') => self.application_keypad = false,
            ([], b'c') => self.reset(),
            ([], b'Z') => self.replies.extend_from_slice(b"\x1b[?1;0c"),
            ([b'('], b'0' | b'B') => self.charsets[0] = byte == b'0',
            ([b')'], b'0' | b'B') => self.charsets[1] = byte == b'0',
            ([b'#'], b'8') => {
                let mut cell = Cell::blank(Style::default());
                cell.content = super::Content::Text {
                    text: super::CellText::new('E', false),
                };
                for row in &mut self.rows {
                    row.fill(cell.clone());
                }
                self.cursor = (0, 0);
                self.pending_wrap = false;
            }
            _ => (),
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        if !ignore {
            self.csi(params, intermediates, action);
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        if self.cancelling
            || params.iter().map(|p| p.len()).sum::<usize>() >= super::OSC_LIMIT
            || params.len() >= 16
        {
            return;
        }
        self.osc(params, bell_terminated);
    }

    fn hook(
        &mut self,
        _: &Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        self.dcs = match (ignore, intermediates, action) {
            (false, [b'$'], 'q') => Some(vec![b'$']),
            (false, [b'+'], 'q') => Some(vec![b'+']),
            _ => None,
        };
    }

    fn put(&mut self, byte: u8) {
        if let Some(data) = &mut self.dcs {
            if data.len() < 256 {
                data.push(byte);
            } else {
                self.dcs = None;
            }
        }
    }

    fn unhook(&mut self) {
        if let Some(data) = self.dcs.take()
            && !self.cancelling
        {
            self.dcs_query(&data);
        }
    }
}

impl Terminal {
    fn can_batch_lines(&self) -> bool {
        self.cursor.1 == self.scroll_bottom
            && self.scroll_top == 0
            && self.scroll_bottom + 1 == self.rows.len()
            && self.auto_wrap
            && !self.insert_mode
            && !self.charsets[self.active_charset]
            && !self.command_output.recording()
            && self.selection.is_none()
            && self.graphics.positioned.is_empty()
    }

    // A CRLF at the bottom leaves a blank row. Scroll it together with
    // complete ASCII lines that will stay on screen, then fill those rows.
    fn scroll_lines<'a>(&mut self, mut bytes: &'a [u8]) -> &'a [u8] {
        let cols = self.cols();
        let bottom = self.scroll_bottom;
        let mut lines = [("", false); 32];
        let limit = bottom.min(lines.len());
        let mut count = 0;
        while count < limit {
            let mut text = printable_prefix(bytes);
            let Some(tail) = bytes[text.len()..].strip_prefix(b"\r\n") else {
                break;
            };
            if text.is_empty() || text.len() > (limit - count) * cols {
                break;
            }
            while !text.is_empty() {
                let (part, rest) = text.split_at(text.len().min(cols));
                lines[count] = (part, !rest.is_empty());
                count += 1;
                text = rest;
            }
            bytes = tail;
        }
        self.rows[bottom].wrapped = None;
        self.cursor.0 = 0;
        self.pending_wrap = false;
        self.scroll_up(0, count + 1);
        let rows = self.rows.range_mut(bottom - count..bottom);
        for (row, &(text, wrapped)) in rows.zip(&lines[..count]) {
            row.cells
                .write_run(0, Span::ascii(text), self.style, &self.hyperlink)
                .expect("a blank row accepts a run at column zero");
            row.occupied = text.len();
            row.wrapped = wrapped.then_some(cols);
        }
        if let Some((last, _)) = lines[..count].last() {
            self.preceding = last.chars().next_back();
        }
        bytes
    }

    fn next_line(&mut self) {
        self.rows[self.cursor.1].wrapped = None;
        self.cursor.0 = 0;
        self.linefeed();
    }

    pub(super) fn tab(&mut self, count: usize, backwards: bool) {
        for _ in 0..count.min(self.cols()) {
            self.cursor.0 = if backwards {
                (0..self.cursor.0)
                    .rev()
                    .find(|&x| self.tabs[x])
                    .unwrap_or(0)
            } else {
                (self.cursor.0 + 1..self.cols())
                    .find(|&x| self.tabs[x])
                    .unwrap_or(self.cols() - 1)
            };
        }
        self.pending_wrap = false;
    }
}

fn graphics(ch: char) -> char {
    match ch {
        '`' => '◆',
        'a' => '▒',
        'b' => '␉',
        'c' => '␌',
        'd' => '␍',
        'e' => '␊',
        'f' => '°',
        'g' => '±',
        'h' => '␤',
        'i' => '␋',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        _ => ch,
    }
}

pub(super) struct Buffered<'a> {
    pub(super) terminal: &'a mut Terminal,
    ascii: [u8; 256],
    len: usize,
    dispatched: bool,
}

impl<'a> Buffered<'a> {
    pub(super) fn new(terminal: &'a mut Terminal) -> Self {
        Self {
            terminal,
            ascii: [0; 256],
            len: 0,
            dispatched: false,
        }
    }

    #[inline]
    pub(super) fn flush(&mut self) {
        if self.len == 0 {
            return;
        }
        let text = std::str::from_utf8(&self.ascii[..self.len]).expect("ASCII");
        Self::write_ascii(self.terminal, text);
        self.len = 0;
    }

    fn write_ascii(terminal: &mut Terminal, text: &str) {
        terminal.command_output.append(text, terminal.output_limits);
        terminal.print_ascii(text);
    }
}

impl Perform for Buffered<'_> {
    fn terminated(&self) -> bool {
        self.dispatched
    }

    #[inline(always)]
    fn print(&mut self, ch: char) {
        if (' '..='~').contains(&ch) {
            self.ascii[self.len] = ch as u8;
            self.len += 1;
            if self.len == self.ascii.len() {
                self.flush();
            }
        } else if ('\u{80}'..='\u{9f}').contains(&ch) {
            // vte prints a split C1 scalar but executes a complete one.
            self.execute(ch as u8);
        } else {
            self.flush();
            self.terminal
                .command_output
                .append_char(ch, self.terminal.output_limits);
            self.terminal.print(ch);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.flush();
        self.dispatched |= matches!(byte, 0x18 | 0x1a);
        let capture = &mut self.terminal.command_output;
        match byte {
            b'\r' => capture.carriage_return = true,
            b'\n' => capture.append("\n", self.terminal.output_limits),
            b'\t' => capture.append("\t", self.terminal.output_limits),
            7 => (),
            _ => capture.unsupported(),
        }
        self.terminal.execute(byte);
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        self.flush();
        self.dispatched = true;
        if byte != b'\\' {
            self.terminal.command_output.unsupported();
        }
        self.terminal.esc_dispatch(intermediates, ignore, byte);
    }

    fn csi_dispatch(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        self.flush();
        self.dispatched = true;
        if !matches!(action, 'm' | 'n' | 'c' | 'h' | 'l')
            && (intermediates, action) != (b" ", 'q')
        {
            self.terminal.command_output.unsupported();
        }
        self.terminal
            .csi_dispatch(params, intermediates, ignore, action);
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        self.flush();
        self.dispatched = bell_terminated;
        self.terminal.osc_dispatch(params, bell_terminated);
    }

    fn hook(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        self.flush();
        self.terminal.hook(params, intermediates, ignore, action);
    }

    fn put(&mut self, byte: u8) {
        self.flush();
        vte::Perform::put(self.terminal, byte);
    }

    fn unhook(&mut self) {
        self.flush();
        self.terminal.unhook();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_batching_resumes_after_string_and_cancellation() {
        for prefix in [b"\x1b]0;title".as_slice(), b"\x1b]0;\xe4"] {
            for end in [b'\x07', 0x18, 0x1a] {
                let mut terminal = Terminal::new(80, 2);
                terminal.feed(prefix);
                terminal.feed(&[end, b'x', b'\r', b'\n']);
                assert!(!terminal.parser.as_ref().unwrap().in_sequence);
                assert_eq!(terminal.cursor, (0, 1));
            }
        }
    }

    #[test]
    fn ascii_batches_stop_at_the_first_control_or_non_ascii_byte() {
        for index in 0..=48 {
            for byte in 0..=255 {
                let mut bytes = [b'a'; 49];
                bytes[index] = byte;
                let expected = if matches!(byte, b' '..=b'~') {
                    49
                } else {
                    index
                };
                assert_eq!(
                    printable_prefix(&bytes).as_bytes(),
                    &bytes[..expected]
                );
            }
        }
    }
}
