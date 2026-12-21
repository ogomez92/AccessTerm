//! A headless VT100/xterm emulator: the character grid the transcript is read from.
//!
//! On the Mac this was SwiftTerm. What TerminalSession needs from it is narrow and specific,
//! so this is written to give exactly that, with SwiftTerm's semantics:
//!
//! - A buffer of scrollback plus screen rows, addressed by *scroll-invariant* row numbers that
//!   keep naming the same text as the screen scrolls (`total_trimmed` + index in the buffer).
//! - Per-row "wrapped" flags (this row continues the one above), set the way xterm.js and
//!   SwiftTerm set them, so wrapped groups can be joined back into logical lines.
//! - The lowest row touched since the last read, so redrawn rows can be re-read.
//! - Hooks for OSC sequences that have to be handled *at the point they arrive*, with the
//!   cursor where it was: parsing stops right after one (see `feed`), so the caller can look
//!   at the screen at that instant before anything after it in the same read is drawn.
//! - Cells that a program never wrote are null (`'\0'`), not spaces, so text extraction can
//!   tell "tabbed past" from "printed a space".

use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u8 = 1;
pub const UNDERLINE: u8 = 2;
pub const INVERSE: u8 = 4;
pub const DIM: u8 = 8;
pub const ITALIC: u8 = 16;
pub const HIDDEN: u8 = 32;
pub const STRIKE: u8 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Attr {
    pub fg: Color,
    pub bg: Color,
    pub flags: u8,
}

/// One character cell. `ch == '\0'` is a cell nothing was written to (or the padding cell
/// that follows a double-width character, which then has `width == 0`).
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub ch: char,
    /// Combining marks and the rest of a grapheme cluster, when there is any.
    pub extra: Option<Box<str>>,
    pub width: u8,
    pub attr: Attr,
}

impl Cell {
    pub const fn null(attr: Attr) -> Cell {
        Cell { ch: '\0', extra: None, width: 1, attr }
    }

    /// The text this cell contributes, or `"\0"` for a null cell.
    #[allow(dead_code)]
    pub fn text(&self) -> String {
        let mut s = String::new();
        s.push(self.ch);
        if let Some(extra) = &self.extra {
            s.push_str(extra);
        }
        s
    }
}

/// One row. Cells past the end of `cells` are null with the default attribute.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// This row is a continuation of the row above it (the line wrapped onto it).
    pub wrapped: bool,
}

impl Row {
    fn cell_mut(&mut self, col: usize) -> &mut Cell {
        if self.cells.len() <= col {
            self.cells.resize(col + 1, Cell::null(Attr::default()));
        }
        &mut self.cells[col]
    }

    pub fn cell(&self, col: usize) -> Option<&Cell> {
        self.cells.get(col)
    }

    /// Whether this row carries on the line of `above`, the row before it: it is marked
    /// wrapped, and the row it wrapped from really ran into the edge.
    ///
    /// The mark alone is not enough. ConPTY marks a row wrapped whenever a program wrote its
    /// last column, and then sends it with no line break -- so every row a full-screen
    /// program pads out to the edge (a menu item with spaces after it, a rule across the
    /// screen, a blank row of a cleared box) arrives looking like the first half of one long
    /// line with the next row. Windows Terminal shows such rows as they are, and so must the
    /// transcript. Text that really wraps runs into the edge: the row it leaves ends in a
    /// character, or in the one space between two words. A row that ends in two blanks, in
    /// a blank before a row that starts with one, or in line drawing, was padded, not wrapped.
    pub fn continues(&self, above: &Row, cols: usize) -> bool {
        if !self.wrapped || cols < 2 {
            return self.wrapped;
        }
        // The pad after a wide character is part of that character, not a blank.
        let blank = |c: Option<&Cell>| c.is_none_or(|c| c.ch == ' ' || (c.ch == '\0' && c.width != 0));
        let last = above.cell(cols - 1);
        if blank(last) {
            return !blank(above.cell(cols - 2)) && !blank(self.cell(0));
        }
        !last.is_some_and(|c| is_drawing(c.ch))
    }

    /// Number of columns up to and including the last cell anything was written to, as
    /// SwiftTerm's getTrimmedLength: a space a program printed is text, a cell it never wrote
    /// (or erased) is not. Prompts end in a real space, and the narrator depends on it.
    fn trimmed_len(&self) -> usize {
        let mut end = self.cells.len();
        while end > 0 && self.cells[end - 1].ch == '\0' {
            end -= 1;
        }
        end
    }

    /// The row's text, as SwiftTerm's translateToString with skipNullCellsFollowingWide: a
    /// null cell is one space (`ls` tabs across columns rather than padding them), the null
    /// pad after a wide character is nothing, and a tab character is a space.
    pub fn text(&self, trim_right: bool, end_col: Option<usize>, cols: usize) -> String {
        let mut end = end_col.unwrap_or(cols);
        if trim_right {
            end = end.min(self.trimmed_len());
        }
        let mut out = String::new();
        let mut col = 0;
        while col < end {
            match self.cells.get(col) {
                Some(cell) => {
                    if col > 0 && cell.ch == '\0' && cell.width == 0 {
                        // The padding cell after a double-width character.
                        col += 1;
                        continue;
                    }
                    if cell.ch == '\0' || cell.ch == '\t' {
                        out.push(' ');
                    } else {
                        out.push(cell.ch);
                        if let Some(extra) = &cell.extra {
                            out.push_str(extra);
                        }
                    }
                }
                None => out.push(' '),
            }
            col += 1;
        }
        out
    }
}

/// Box drawing and block elements: what rules, borders, boxes and bars are drawn with.
pub fn is_drawing(c: char) -> bool {
    ('\u{2500}'..='\u{259f}').contains(&c)
}

/// Something that happened while bytes were being parsed that the session has to hear about.
#[derive(Debug, Clone)]
pub enum VtEvent {
    Bell,
    Title(String),
    /// The folder the shell is in, as it reported it.
    Directory(String),
}

/// The path of an OSC 7 file:// URL, percent-decoded, as Windows writes it: file://host/C:/x
/// is C:\x. Anything that is not a file URL with a Windows path is None.
fn file_url_path(url: &str) -> Option<String> {
    let rest = url.trim().strip_prefix("file://")?;
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let raw = path.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Some(byte) = std::str::from_utf8(&raw[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                bytes.push(byte);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    if cfg!(not(windows)) {
        return Some(decoded);
    }
    // "/C:/Users/x": a drive. A Linux path (WSL's) names nothing Windows can start in.
    let windows = decoded.strip_prefix('/').filter(|p| p.as_bytes().get(1) == Some(&b':'))?;
    Some(windows.replace('/', "\\"))
}

/// An OSC the session handles itself, delivered with parsing stopped right after it.
#[derive(Debug, Clone)]
pub struct HookedOsc {
    pub code: u32,
    pub payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default)]
struct SavedCursor {
    x: usize,
    y: usize,
    attr: Attr,
    origin: bool,
    charsets: [bool; 2],
    active_charset: usize,
    pending_wrap: bool,
}

/// One screen buffer: the normal one with scrollback, or the alternate one without.
struct Buffer {
    lines: std::collections::VecDeque<Row>,
    /// Index in `lines` of the top screen row.
    y_base: usize,
    x: usize,
    y: usize,
    /// The cursor is past the last column and the next printable character wraps first.
    pending_wrap: bool,
    scroll_top: usize,
    scroll_bottom: usize,
    saved: SavedCursor,
    max_scrollback: usize,
}

impl Buffer {
    fn new(rows: usize, max_scrollback: usize) -> Buffer {
        let mut lines = std::collections::VecDeque::with_capacity(rows);
        for _ in 0..rows {
            lines.push_back(Row::default());
        }
        Buffer {
            lines,
            y_base: 0,
            x: 0,
            y: 0,
            pending_wrap: false,
            scroll_top: 0,
            scroll_bottom: rows - 1,
            saved: SavedCursor::default(),
            max_scrollback,
        }
    }

    fn row_mut(&mut self, y: usize) -> &mut Row {
        let index = self.y_base + y;
        &mut self.lines[index]
    }

    fn row(&self, y: usize) -> &Row {
        &self.lines[self.y_base + y]
    }
}

/// The emulator's own state, which the vte parser drives.
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    normal: Buffer,
    alt: Buffer,
    alt_active: bool,
    /// Rows recycled off the front of the normal buffer's scrollback, ever.
    total_trimmed: usize,
    attr: Attr,
    tabs: Vec<bool>,
    pub application_cursor: bool,
    pub bracketed_paste: bool,
    pub cursor_visible: bool,
    autowrap: bool,
    origin: bool,
    insert_mode: bool,
    newline_mode: bool,
    /// G0 and G1: whether each is DEC special graphics (line drawing).
    charsets: [bool; 2],
    active_charset: usize,
    last_printed: Option<char>,
    /// Lowest scroll-invariant row touched since `clear_update_range`.
    dirty_from: Option<usize>,
    /// Replies the application must be sent (cursor reports, device attributes).
    pub replies: Vec<u8>,
    pub events: Vec<VtEvent>,
    /// Set by an OSC the session handles itself; parsing stops until it is taken.
    hooked: Option<HookedOsc>,
    hooked_codes: Vec<u32>,
}

/// The terminal: a parser and the grid it draws on.
pub struct Terminal {
    parser: Parser,
    pub grid: Grid,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize, scrollback: usize, hooked_codes: &[u32]) -> Terminal {
        Terminal {
            parser: Parser::new(),
            grid: Grid {
                cols,
                rows,
                normal: Buffer::new(rows, scrollback),
                alt: Buffer::new(rows, 0),
                alt_active: false,
                total_trimmed: 0,
                attr: Attr::default(),
                tabs: default_tabs(cols),
                application_cursor: false,
                bracketed_paste: false,
                cursor_visible: true,
                autowrap: true,
                origin: false,
                insert_mode: false,
                newline_mode: false,
                charsets: [false, false],
                active_charset: 0,
                last_printed: None,
                dirty_from: None,
                replies: Vec::new(),
                events: Vec::new(),
                hooked: None,
                hooked_codes: hooked_codes.to_vec(),
            },
        }
    }

    /// Parses bytes until they run out or a hooked OSC arrives. Returns how many bytes were
    /// consumed and the OSC, if one stopped it. The caller handles the OSC with the screen
    /// exactly as it stood when the OSC arrived, then feeds the rest.
    pub fn feed(&mut self, bytes: &[u8]) -> (usize, Option<HookedOsc>) {
        let used = self.parser.advance_until_terminated(&mut self.grid, bytes);
        (used, self.grid.hooked.take())
    }

    // -- What the session reads ----------------------------------------------------------

    pub fn is_alternate(&self) -> bool {
        self.grid.alt_active
    }

    fn buffer(&self) -> &Buffer {
        if self.grid.alt_active { &self.grid.alt } else { &self.grid.normal }
    }

    /// Cursor column (may equal `cols` while a wrap is pending, as in SwiftTerm).
    pub fn cursor_x(&self) -> usize {
        let b = self.buffer();
        if b.pending_wrap { self.grid.cols } else { b.x }
    }

    /// Cursor row on the screen.
    pub fn cursor_y(&self) -> usize {
        self.buffer().y
    }

    /// Rows recycled off the front of the scrollback, ever. 0 for the alternate screen.
    pub fn total_lines_trimmed(&self) -> usize {
        if self.grid.alt_active { 0 } else { self.grid.total_trimmed }
    }

    /// Index of the top screen row in the buffer (SwiftTerm's getTopVisibleRow: nothing
    /// scrolls the view, so it is the application's screen top).
    pub fn top_visible_row(&self) -> usize {
        self.buffer().y_base
    }

    /// A screen row, 0 at the top of the screen.
    pub fn screen_line(&self, row: usize) -> Option<&Row> {
        if row >= self.grid.rows {
            return None;
        }
        Some(self.buffer().row(row))
    }

    /// A row by scroll-invariant number.
    pub fn scroll_invariant_line(&self, row: usize) -> Option<&Row> {
        let trimmed = self.total_lines_trimmed();
        if row < trimmed {
            return None;
        }
        self.buffer().lines.get(row - trimmed)
    }

    /// Whether a row (by scroll-invariant number) carries on the line of the row before it
    /// (see `Row::continues`). A row whose predecessor has been trimmed keeps its mark.
    pub fn row_continues(&self, row: usize) -> bool {
        let Some(line) = self.scroll_invariant_line(row) else { return false };
        match row.checked_sub(1).and_then(|above| self.scroll_invariant_line(above)) {
            Some(above) => line.continues(above, self.grid.cols),
            None => line.wrapped,
        }
    }

    /// The same, for a screen row, 0 at the top of the screen.
    pub fn screen_row_continues(&self, row: usize) -> bool {
        match (row.checked_sub(1).and_then(|above| self.screen_line(above)), self.screen_line(row)) {
            (Some(above), Some(line)) => line.continues(above, self.grid.cols),
            _ => false,
        }
    }

    /// Lowest scroll-invariant row touched since the last clear, if any.
    pub fn scroll_invariant_update_start(&self) -> Option<usize> {
        self.grid.dirty_from
    }

    pub fn clear_update_range(&mut self) {
        self.grid.dirty_from = None;
    }

    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.grid.replies)
    }

    pub fn take_events(&mut self) -> Vec<VtEvent> {
        std::mem::take(&mut self.grid.events)
    }
}

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|c| c % 8 == 0 && c != 0).collect()
}

/// DEC special graphics, for `ESC ( 0`: what line-drawing programs mean by those letters.
fn dec_graphics(c: char) -> char {
    match c {
        '`' => '◆', 'a' => '▒', 'b' => '␉', 'c' => '␌', 'd' => '␍', 'e' => '␊', 'f' => '°',
        'g' => '±', 'h' => '␤', 'i' => '␋', 'j' => '┘', 'k' => '┐', 'l' => '┌', 'm' => '└',
        'n' => '┼', 'o' => '⎺', 'p' => '⎻', 'q' => '─', 'r' => '⎼', 's' => '⎽', 't' => '├',
        'u' => '┤', 'v' => '┴', 'w' => '┬', 'x' => '│', 'y' => '≤', 'z' => '≥', '{' => 'π',
        '|' => '≠', '}' => '£', '~' => '·',
        other => other,
    }
}

impl Grid {
    fn buf(&mut self) -> &mut Buffer {
        if self.alt_active { &mut self.alt } else { &mut self.normal }
    }

    fn buf_ref(&self) -> &Buffer {
        if self.alt_active { &self.alt } else { &self.normal }
    }

    fn trimmed(&self) -> usize {
        if self.alt_active { 0 } else { self.total_trimmed }
    }

    /// Marks a screen row as touched.
    fn touch(&mut self, y: usize) {
        let abs = self.trimmed() + self.buf_ref().y_base + y;
        self.dirty_from = Some(self.dirty_from.map_or(abs, |d| d.min(abs)));
    }

    fn touch_range(&mut self, top: usize, bottom: usize) {
        if top <= bottom {
            self.touch(top);
        }
    }

    fn erase_attr(&self) -> Attr {
        // Background colour erase: erased cells keep the current background only.
        Attr { fg: Color::Default, bg: self.attr.bg, flags: 0 }
    }

    // -- Cursor ---------------------------------------------------------------------------

    fn set_cursor(&mut self, x: usize, y: usize) {
        let cols = self.cols;
        let rows = self.rows;
        let b = self.buf();
        b.x = x.min(cols - 1);
        b.y = y.min(rows - 1);
        b.pending_wrap = false;
    }

    fn cursor_up(&mut self, n: usize) {
        let b = self.buf();
        let floor = if b.y >= b.scroll_top { b.scroll_top } else { 0 };
        b.y = b.y.saturating_sub(n).max(floor);
        b.pending_wrap = false;
    }

    fn cursor_down(&mut self, n: usize) {
        let rows = self.rows;
        let b = self.buf();
        let ceiling = if b.y <= b.scroll_bottom { b.scroll_bottom } else { rows - 1 };
        b.y = (b.y + n).min(ceiling);
        b.pending_wrap = false;
    }

    fn cursor_forward(&mut self, n: usize) {
        let cols = self.cols;
        let b = self.buf();
        b.x = (b.x + n).min(cols - 1);
        b.pending_wrap = false;
    }

    fn cursor_backward(&mut self, n: usize) {
        let b = self.buf();
        b.x = b.x.saturating_sub(n);
        b.pending_wrap = false;
    }

    // -- Scrolling ------------------------------------------------------------------------

    /// Scrolls the scroll region up one row. A full-screen region on the normal screen sends
    /// the top row into the scrollback, the way xterm does for a line feed at the bottom.
    fn scroll_up_one(&mut self, wrapped_new_row: bool) {
        let rows = self.rows;
        let alt = self.alt_active;
        let (top, bottom) = {
            let b = self.buf_ref();
            (b.scroll_top, b.scroll_bottom)
        };
        if !alt && top == 0 && bottom == rows - 1 {
            let max = self.normal.max_scrollback;
            let b = &mut self.normal;
            b.lines.push_back(Row { cells: Vec::new(), wrapped: wrapped_new_row });
            if b.y_base + rows >= rows + max {
                b.lines.pop_front();
                self.total_trimmed += 1;
            } else {
                b.y_base += 1;
            }
            self.touch(rows - 1);
        } else {
            let b = self.buf();
            let base = b.y_base;
            b.lines.remove(base + top);
            b.lines.insert(base + bottom, Row { cells: Vec::new(), wrapped: wrapped_new_row });
            self.touch_range(top, bottom);
        }
    }

    fn scroll_down_one(&mut self) {
        let b = self.buf();
        let base = b.y_base;
        let (top, bottom) = (b.scroll_top, b.scroll_bottom);
        b.lines.remove(base + bottom);
        b.lines.insert(base + top, Row::default());
        self.touch_range(top, bottom);
    }

    /// Line feed / IND: down one row, scrolling at the bottom of the region.
    fn index(&mut self) {
        let rows = self.rows;
        let (y, bottom) = {
            let b = self.buf_ref();
            (b.y, b.scroll_bottom)
        };
        if y == bottom {
            self.scroll_up_one(false);
        } else if y < rows - 1 {
            self.buf().y += 1;
        }
        self.buf().pending_wrap = false;
    }

    fn reverse_index(&mut self) {
        let (y, top) = {
            let b = self.buf_ref();
            (b.y, b.scroll_top)
        };
        if y == top {
            self.scroll_down_one();
        } else if y > 0 {
            self.buf().y -= 1;
        }
        self.buf().pending_wrap = false;
    }

    // -- Printing -------------------------------------------------------------------------

    fn print_char(&mut self, c: char) {
        let c = if self.charsets[self.active_charset] { dec_graphics(c) } else { c };
        let width = c.width().unwrap_or(0);
        if width == 0 {
            // A combining mark or another zero-width character joins the cell before it.
            if c == '\u{0}' {
                return;
            }
            let (x, y, pending) = {
                let b = self.buf_ref();
                (b.x, b.y, b.pending_wrap)
            };
            let col = if pending { x } else if x > 0 { x - 1 } else { return };
            let row = self.buf().row_mut(y);
            if let Some(cell) = row.cells.get_mut(col) {
                let col = if cell.ch == '\0' && cell.width == 0 && col > 0 { col - 1 } else { col };
                let cell = &mut row.cells[col];
                let mut extra = cell.extra.as_deref().unwrap_or("").to_string();
                extra.push(c);
                cell.extra = Some(extra.into_boxed_str());
            }
            self.touch(y);
            return;
        }
        let cols = self.cols;
        if self.buf_ref().pending_wrap && self.autowrap {
            self.wrap_to_next_row();
        }
        if width == 2 && self.buf_ref().x + 1 >= cols {
            if self.autowrap {
                // A wide character that does not fit wraps whole; the last column stays null.
                self.wrap_to_next_row();
            } else {
                self.buf().x = cols.saturating_sub(2);
            }
        }
        let attr = self.attr;
        let insert = self.insert_mode;
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        let row = self.buf().row_mut(y);
        if insert {
            let at = x.min(row.cells.len());
            for _ in 0..width {
                row.cells.insert(at, Cell::null(Attr::default()));
            }
            row.cells.truncate(cols);
        }
        // Overwriting half of a wide character leaves the other half meaningless.
        if let Some(cell) = row.cells.get(x) {
            if cell.ch == '\0' && cell.width == 0 && x > 0 {
                row.cells[x - 1] = Cell::null(row.cells[x - 1].attr);
            }
        }
        if let Some(cell) = row.cells.get(x) {
            if cell.width == 2 && x + 1 < row.cells.len() {
                row.cells[x + 1] = Cell::null(row.cells[x + 1].attr);
            }
        }
        *row.cell_mut(x) = Cell { ch: c, extra: None, width: width as u8, attr };
        if width == 2 && x + 1 < cols {
            *row.cell_mut(x + 1) = Cell { ch: '\0', extra: None, width: 0, attr };
        }
        self.touch(y);
        self.last_printed = Some(c);
        let b = self.buf();
        if b.x + width >= cols {
            b.x = cols - 1;
            if self.autowrap {
                self.buf().pending_wrap = true;
            }
        } else {
            b.x += width;
        }
    }

    /// The wrap a printable character makes when the cursor is past the last column: the row
    /// below is marked as continuing this one.
    fn wrap_to_next_row(&mut self) {
        let rows = self.rows;
        let (y, bottom) = {
            let b = self.buf_ref();
            (b.y, b.scroll_bottom)
        };
        if y == bottom {
            self.scroll_up_one(true);
        } else if y < rows - 1 {
            self.buf().y += 1;
            let y = self.buf_ref().y;
            self.buf().row_mut(y).wrapped = true;
            self.touch(y);
        }
        let b = self.buf();
        b.x = 0;
        b.pending_wrap = false;
    }

    // -- Erasing --------------------------------------------------------------------------

    fn erase_cells(&mut self, y: usize, from: usize, to: usize) {
        let attr = self.erase_attr();
        let cols = self.cols;
        let row = self.buf().row_mut(y);
        let to = to.min(cols);
        if from >= to {
            return;
        }
        if attr == Attr::default() && to >= row.cells.len() {
            row.cells.truncate(from);
        } else {
            for col in from..to {
                *row.cell_mut(col) = Cell::null(attr);
            }
        }
        if from == 0 {
            row.wrapped = false;
        }
        self.touch(y);
    }

    fn erase_in_display(&mut self, mode: u16) {
        let rows = self.rows;
        let cols = self.cols;
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        match mode {
            0 => {
                self.erase_cells(y, x, cols);
                for row in (y + 1)..rows {
                    self.erase_cells(row, 0, cols);
                }
            }
            1 => {
                for row in 0..y {
                    self.erase_cells(row, 0, cols);
                }
                self.erase_cells(y, 0, x + 1);
            }
            2 => {
                for row in 0..rows {
                    self.erase_cells(row, 0, cols);
                }
            }
            3 => {
                // Erase the scrollback. Its rows count as recycled, so those on the screen keep
                // their numbers, and the session its place.
                if !self.alt_active {
                    let b = &mut self.normal;
                    let drop = b.y_base;
                    for _ in 0..drop {
                        b.lines.pop_front();
                    }
                    b.y_base = 0;
                    self.total_trimmed += drop;
                }
            }
            _ => {}
        }
    }

    fn erase_in_line(&mut self, mode: u16) {
        let cols = self.cols;
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        match mode {
            0 => self.erase_cells(y, x, cols),
            1 => self.erase_cells(y, 0, x + 1),
            2 => self.erase_cells(y, 0, cols),
            _ => {}
        }
    }

    fn insert_lines(&mut self, n: usize) {
        let (y, top, bottom) = {
            let b = self.buf_ref();
            (b.y, b.scroll_top, b.scroll_bottom)
        };
        if y < top || y > bottom {
            return;
        }
        let b = self.buf();
        let base = b.y_base;
        for _ in 0..n.min(bottom - y + 1) {
            b.lines.remove(base + bottom);
            b.lines.insert(base + y, Row::default());
        }
        b.x = 0;
        b.pending_wrap = false;
        self.touch_range(y, bottom);
    }

    fn delete_lines(&mut self, n: usize) {
        let (y, top, bottom) = {
            let b = self.buf_ref();
            (b.y, b.scroll_top, b.scroll_bottom)
        };
        if y < top || y > bottom {
            return;
        }
        let b = self.buf();
        let base = b.y_base;
        for _ in 0..n.min(bottom - y + 1) {
            b.lines.remove(base + y);
            b.lines.insert(base + bottom, Row::default());
        }
        b.x = 0;
        b.pending_wrap = false;
        self.touch_range(y, bottom);
    }

    fn insert_chars(&mut self, n: usize) {
        let cols = self.cols;
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        let attr = self.erase_attr();
        let row = self.buf().row_mut(y);
        if x < row.cells.len() {
            for _ in 0..n {
                row.cells.insert(x, Cell::null(attr));
            }
            row.cells.truncate(cols);
        }
        self.buf().pending_wrap = false;
        self.touch(y);
    }

    fn delete_chars(&mut self, n: usize) {
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        let row = self.buf().row_mut(y);
        if x < row.cells.len() {
            let end = (x + n).min(row.cells.len());
            row.cells.drain(x..end);
        }
        self.buf().pending_wrap = false;
        self.touch(y);
    }

    fn erase_chars(&mut self, n: usize) {
        let (x, y) = {
            let b = self.buf_ref();
            (b.x, b.y)
        };
        self.erase_cells_keep_wrap(y, x, x + n.max(1));
    }

    fn erase_cells_keep_wrap(&mut self, y: usize, from: usize, to: usize) {
        let attr = self.erase_attr();
        let cols = self.cols;
        let row = self.buf().row_mut(y);
        for col in from..to.min(cols) {
            if col < row.cells.len() {
                row.cells[col] = Cell::null(attr);
            }
        }
        self.touch(y);
    }

    // -- Modes ----------------------------------------------------------------------------

    fn save_cursor(&mut self) {
        let attr = self.attr;
        let origin = self.origin;
        let charsets = self.charsets;
        let active = self.active_charset;
        let b = self.buf();
        b.saved = SavedCursor {
            x: b.x,
            y: b.y,
            attr,
            origin,
            charsets,
            active_charset: active,
            pending_wrap: b.pending_wrap,
        };
    }

    fn restore_cursor(&mut self) {
        let saved = self.buf_ref().saved;
        self.attr = saved.attr;
        self.origin = saved.origin;
        self.charsets = saved.charsets;
        self.active_charset = saved.active_charset;
        let (cols, rows) = (self.cols, self.rows);
        let b = self.buf();
        b.x = saved.x.min(cols - 1);
        b.y = saved.y.min(rows - 1);
        b.pending_wrap = saved.pending_wrap;
    }

    fn switch_to_alt(&mut self, clear: bool) {
        if self.alt_active {
            return;
        }
        let (x, y) = (self.normal.x, self.normal.y);
        self.alt_active = true;
        if clear {
            self.alt = Buffer::new(self.rows, 0);
        }
        self.alt.x = x;
        self.alt.y = y;
        self.alt.pending_wrap = false;
        self.dirty_from = None;
        self.touch(0);
    }

    fn switch_to_normal(&mut self) {
        if !self.alt_active {
            return;
        }
        self.alt_active = false;
        self.dirty_from = None;
    }

    fn set_private_mode(&mut self, mode: u16, on: bool) {
        match mode {
            1 => self.application_cursor = on,
            6 => {
                self.origin = on;
                let top = self.buf_ref().scroll_top;
                self.set_cursor(0, if on { top } else { 0 });
            }
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            47 | 1047 => {
                if on {
                    self.switch_to_alt(mode == 1047);
                } else {
                    if mode == 1047 {
                        self.alt = Buffer::new(self.rows, 0);
                    }
                    self.switch_to_normal();
                }
            }
            1048 => {
                if on { self.save_cursor() } else { self.restore_cursor() }
            }
            1049 => {
                if on {
                    self.save_cursor();
                    // The saved cursor lives in the normal buffer; carry it across.
                    self.switch_to_alt(true);
                } else {
                    self.switch_to_normal();
                    self.restore_cursor();
                }
            }
            2004 => self.bracketed_paste = on,
            _ => {}
        }
    }

    fn reset(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        let max = self.normal.max_scrollback;
        self.normal = Buffer::new(rows, max);
        self.alt = Buffer::new(rows, 0);
        self.alt_active = false;
        self.total_trimmed = 0;
        self.attr = Attr::default();
        self.tabs = default_tabs(cols);
        self.application_cursor = false;
        self.bracketed_paste = false;
        self.cursor_visible = true;
        self.autowrap = true;
        self.origin = false;
        self.insert_mode = false;
        self.newline_mode = false;
        self.charsets = [false, false];
        self.active_charset = 0;
        self.dirty_from = None;
    }

    fn sgr(&mut self, params: &Params) {
        let mut iter = params.iter().peekable();
        if params.is_empty() {
            self.attr = Attr::default();
            return;
        }
        while let Some(param) = iter.next() {
            let code = param.first().copied().unwrap_or(0);
            match code {
                0 => self.attr = Attr::default(),
                1 => self.attr.flags |= BOLD,
                2 => self.attr.flags |= DIM,
                3 => self.attr.flags |= ITALIC,
                4 => {
                    // 4:0 is "no underline"; every other sub-parameter is some underline.
                    if param.get(1) == Some(&0) {
                        self.attr.flags &= !UNDERLINE;
                    } else {
                        self.attr.flags |= UNDERLINE;
                    }
                }
                7 => self.attr.flags |= INVERSE,
                8 => self.attr.flags |= HIDDEN,
                9 => self.attr.flags |= STRIKE,
                21 => self.attr.flags |= UNDERLINE,
                22 => self.attr.flags &= !(BOLD | DIM),
                23 => self.attr.flags &= !ITALIC,
                24 => self.attr.flags &= !UNDERLINE,
                27 => self.attr.flags &= !INVERSE,
                28 => self.attr.flags &= !HIDDEN,
                29 => self.attr.flags &= !STRIKE,
                30..=37 => self.attr.fg = Color::Indexed((code - 30) as u8),
                38 | 48 | 58 => {
                    let color = if param.len() > 1 {
                        // Colon form: 38:5:n or 38:2:[colourspace:]r:g:b
                        extended_color(&param[1..])
                    } else {
                        // Semicolon form: the rest arrive as separate parameters.
                        let mut rest: Vec<u16> = Vec::new();
                        if let Some(kind) = iter.next() {
                            let kind = kind.first().copied().unwrap_or(0);
                            rest.push(kind);
                            let needed = if kind == 5 { 1 } else if kind == 2 { 3 } else { 0 };
                            for _ in 0..needed {
                                if let Some(p) = iter.next() {
                                    rest.push(p.first().copied().unwrap_or(0));
                                }
                            }
                        }
                        extended_color(&rest)
                    };
                    if let Some(color) = color {
                        if code == 38 {
                            self.attr.fg = color;
                        } else if code == 48 {
                            self.attr.bg = color;
                        }
                    }
                }
                39 => self.attr.fg = Color::Default,
                40..=47 => self.attr.bg = Color::Indexed((code - 40) as u8),
                49 => self.attr.bg = Color::Default,
                90..=97 => self.attr.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.attr.bg = Color::Indexed((code - 100 + 8) as u8),
                _ => {}
            }
        }
    }
}

fn extended_color(rest: &[u16]) -> Option<Color> {
    match rest.first() {
        Some(5) => rest.get(1).map(|&n| Color::Indexed(n.min(255) as u8)),
        Some(2) => {
            // Some programs put a colourspace id before the components.
            let comps: &[u16] = if rest.len() >= 5 { &rest[2..5] } else if rest.len() >= 4 { &rest[1..4] } else { return None };
            let start = if rest.len() >= 5 { 0 } else { 0 };
            let _ = start;
            Some(Color::Rgb(comps[0].min(255) as u8, comps[1].min(255) as u8, comps[2].min(255) as u8))
        }
        _ => None,
    }
}

fn param(params: &Params, index: usize, default: u16) -> u16 {
    params
        .iter()
        .nth(index)
        .and_then(|p| p.first().copied())
        .filter(|&v| v != 0)
        .unwrap_or(default)
}

impl Perform for Grid {
    fn print(&mut self, c: char) {
        self.print_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.events.push(VtEvent::Bell),
            0x08 => {
                let b = self.buf();
                b.pending_wrap = false;
                b.x = b.x.saturating_sub(1);
            }
            0x09 => {
                let cols = self.cols;
                let x = self.buf_ref().x;
                let mut next = x + 1;
                while next < cols - 1 && !self.tabs[next] {
                    next += 1;
                }
                let b = self.buf();
                b.x = next.min(cols - 1);
                b.pending_wrap = false;
            }
            0x0a..=0x0c => {
                self.index();
                if self.newline_mode {
                    self.buf().x = 0;
                }
            }
            0x0d => {
                let b = self.buf();
                b.x = 0;
                b.pending_wrap = false;
            }
            0x0e => self.active_charset = 1,
            0x0f => self.active_charset = 0,
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let private = intermediates.first() == Some(&b'?');
        let greater = intermediates.first() == Some(&b'>');
        let p0 = param(params, 0, 1) as usize;
        match (action, intermediates) {
            ('@', []) => self.insert_chars(p0),
            ('A', []) => self.cursor_up(p0),
            ('B', []) | ('e', []) => self.cursor_down(p0),
            ('C', []) | ('a', []) => self.cursor_forward(p0),
            ('D', []) => self.cursor_backward(p0),
            ('E', []) => {
                self.cursor_down(p0);
                self.buf().x = 0;
            }
            ('F', []) => {
                self.cursor_up(p0);
                self.buf().x = 0;
            }
            ('G', []) | ('`', []) => {
                let y = self.buf_ref().y;
                self.set_cursor(p0 - 1, y);
            }
            ('H', []) | ('f', []) => {
                let row = param(params, 0, 1) as usize - 1;
                let col = param(params, 1, 1) as usize - 1;
                let top = if self.origin { self.buf_ref().scroll_top } else { 0 };
                self.set_cursor(col, row + top);
            }
            ('I', []) => {
                for _ in 0..p0 {
                    self.execute(0x09);
                }
            }
            ('J', []) | ('J', [b'?']) => self.erase_in_display(param(params, 0, 0)),
            ('K', []) | ('K', [b'?']) => self.erase_in_line(param(params, 0, 0)),
            ('L', []) => self.insert_lines(p0),
            ('M', []) => self.delete_lines(p0),
            ('P', []) => self.delete_chars(p0),
            ('S', []) => {
                for _ in 0..p0.min(self.rows) {
                    self.scroll_up_one(false);
                }
            }
            ('T', []) => {
                for _ in 0..p0.min(self.rows) {
                    self.scroll_down_one();
                }
            }
            ('X', []) => self.erase_chars(p0),
            ('Z', []) => {
                for _ in 0..p0 {
                    let x = self.buf_ref().x;
                    let mut prev = x.saturating_sub(1);
                    while prev > 0 && !self.tabs[prev] {
                        prev -= 1;
                    }
                    self.buf().x = prev;
                }
            }
            ('b', []) => {
                if let Some(c) = self.last_printed {
                    for _ in 0..p0.min(65535) {
                        self.print_char(c);
                    }
                }
            }
            ('c', _) => {
                if greater {
                    self.replies.extend_from_slice(b"\x1b[>0;10;1c");
                } else if intermediates.is_empty() && param(params, 0, 0) == 0 {
                    self.replies.extend_from_slice(b"\x1b[?1;2c");
                }
            }
            ('d', []) => {
                let x = self.buf_ref().x;
                let top = if self.origin { self.buf_ref().scroll_top } else { 0 };
                self.set_cursor(x, p0 - 1 + top);
            }
            ('g', []) => match param(params, 0, 0) {
                0 => {
                    let x = self.buf_ref().x;
                    if x < self.tabs.len() {
                        self.tabs[x] = false;
                    }
                }
                3 => self.tabs.iter_mut().for_each(|t| *t = false),
                _ => {}
            },
            ('h', _) | ('l', _) => {
                let on = action == 'h';
                for p in params.iter() {
                    let mode = p.first().copied().unwrap_or(0);
                    if private {
                        self.set_private_mode(mode, on);
                    } else if intermediates.is_empty() {
                        match mode {
                            4 => self.insert_mode = on,
                            20 => self.newline_mode = on,
                            _ => {}
                        }
                    }
                }
            }
            ('m', []) => self.sgr(params),
            ('n', _) => {
                let (x, y) = {
                    let b = self.buf_ref();
                    (b.x, b.y)
                };
                let top = if self.origin { self.buf_ref().scroll_top } else { 0 };
                match param(params, 0, 0) {
                    5 => self.replies.extend_from_slice(b"\x1b[0n"),
                    6 => {
                        let reply = if private {
                            format!("\x1b[?{};{}R", y - top + 1, x + 1)
                        } else {
                            format!("\x1b[{};{}R", y - top + 1, x + 1)
                        };
                        self.replies.extend_from_slice(reply.as_bytes());
                    }
                    _ => {}
                }
            }
            ('p', [b'!']) => {
                // Soft reset.
                self.attr = Attr::default();
                self.insert_mode = false;
                self.origin = false;
                self.autowrap = true;
                self.cursor_visible = true;
                self.application_cursor = false;
                let rows = self.rows;
                let b = self.buf();
                b.scroll_top = 0;
                b.scroll_bottom = rows - 1;
            }
            ('r', []) => {
                let rows = self.rows;
                let top = param(params, 0, 1) as usize - 1;
                let bottom = param(params, 1, rows as u16) as usize - 1;
                if top < bottom && bottom < rows {
                    let b = self.buf();
                    b.scroll_top = top;
                    b.scroll_bottom = bottom;
                    let origin = self.origin;
                    self.set_cursor(0, if origin { top } else { 0 });
                }
            }
            ('s', []) => self.save_cursor(),
            ('u', []) => self.restore_cursor(),
            ('t', []) => {
                if param(params, 0, 0) == 18 {
                    let reply = format!("\x1b[8;{};{}t", self.rows, self.cols);
                    self.replies.extend_from_slice(reply.as_bytes());
                }
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if ignore {
            return;
        }
        match (intermediates, byte) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => self.index(),
            ([], b'E') => {
                self.index();
                self.buf().x = 0;
            }
            ([], b'M') => self.reverse_index(),
            ([], b'H') => {
                let x = self.buf_ref().x;
                if x < self.tabs.len() {
                    self.tabs[x] = true;
                }
            }
            ([], b'c') => self.reset(),
            ([b'('], b'0') => self.charsets[0] = true,
            ([b'('], _) => self.charsets[0] = false,
            ([b')'], b'0') => self.charsets[1] = true,
            ([b')'], _) => self.charsets[1] = false,
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some(first) = params.first() else { return };
        let Ok(code) = std::str::from_utf8(first).unwrap_or("").parse::<u32>() else { return };
        if self.hooked_codes.contains(&code) {
            // Everything after the code, semicolons put back.
            let payload = params[1..].join(&b';');
            self.hooked = Some(HookedOsc { code, payload });
            return;
        }
        match code {
            0 | 2 => {
                let title = params[1..].join(&b';');
                self.events.push(VtEvent::Title(String::from_utf8_lossy(&title).into_owned()));
            }
            // The shell's folder: ConEmu's and Windows Terminal's OSC 9;9;<path>, and OSC 7's
            // file://host/path. Other OSC 9s are notifications, not folders.
            9 if params.get(1) == Some(&&b"9"[..]) => {
                let path = String::from_utf8_lossy(&params[2..].join(&b';')).into_owned();
                let path = path.trim().trim_matches('"').to_string();
                if !path.is_empty() {
                    self.events.push(VtEvent::Directory(path));
                }
            }
            7 => {
                if let Some(path) = file_url_path(&String::from_utf8_lossy(&params[1..].join(&b';'))) {
                    self.events.push(VtEvent::Directory(path));
                }
            }
            _ => {}
        }
    }

    fn terminated(&self) -> bool {
        self.hooked.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(t: &mut Terminal, bytes: &[u8]) -> Vec<HookedOsc> {
        let mut hooked = Vec::new();
        let mut rest = bytes;
        loop {
            let (used, osc) = t.feed(rest);
            if let Some(osc) = osc {
                hooked.push(osc);
            }
            rest = &rest[used..];
            if rest.is_empty() {
                break;
            }
        }
        hooked
    }

    #[test]
    fn prints_and_wraps() {
        let mut t = Terminal::new(10, 3, 100, &[]);
        feed_all(&mut t, b"0123456789abc");
        assert_eq!(t.screen_line(0).unwrap().text(true, None, 10), "0123456789");
        assert_eq!(t.screen_line(1).unwrap().text(true, None, 10), "abc");
        assert!(t.screen_line(1).unwrap().wrapped);
        assert_eq!(t.cursor_x(), 3);
    }

    #[test]
    fn scrollback_keeps_scroll_invariant_rows() {
        let mut t = Terminal::new(10, 3, 100, &[]);
        feed_all(&mut t, b"a\r\nb\r\nc\r\nd\r\ne");
        assert_eq!(t.top_visible_row(), 2);
        assert_eq!(t.scroll_invariant_line(0).unwrap().text(true, None, 10), "a");
        assert_eq!(t.scroll_invariant_line(4).unwrap().text(true, None, 10), "e");
    }

    #[test]
    fn hooked_osc_stops_parsing() {
        let mut t = Terminal::new(20, 3, 100, &[133]);
        let hooked = feed_all(&mut t, b"ab\x1b]133;D;1\x07cd");
        assert_eq!(hooked.len(), 1);
        assert_eq!(hooked[0].payload, b"D;1");
        assert_eq!(t.screen_line(0).unwrap().text(true, None, 20), "abcd");
    }

    #[test]
    fn shells_report_their_folder() {
        let folders = |bytes: &[u8]| {
            let mut t = Terminal::new(20, 3, 100, &[]);
            feed_all(&mut t, bytes);
            t.take_events()
                .into_iter()
                .filter_map(|e| if let VtEvent::Directory(d) = e { Some(d) } else { None })
                .collect::<Vec<_>>()
        };
        #[cfg(target_os = "macos")]
        {
            // The zsh integration's report; other shells' own, percent-encoded.
            assert_eq!(folders(b"\x1b]9;9;/Users/me/a;b\x07% "), ["/Users/me/a;b"]);
            assert_eq!(folders(b"\x1b]7;file://mini.local/Users/me/My%20Files\x07"), ["/Users/me/My Files"]);
        }
        // PowerShell's prompt, with BEL; cmd's PROMPT, with ST; a semicolon in the path.
        assert_eq!(folders(b"\x1b]9;9;C:\\Users\\me\x07PS> "), [r"C:\Users\me"]);
        assert_eq!(folders(b"\x1b]9;9;C:\\a;b\x1b\\C:\\a;b>"), [r"C:\a;b"]);
        assert_eq!(folders(b"\x1b]9;9;\"C:\\quoted\"\x07"), [r"C:\quoted"]);
        // OSC 7, percent-encoded; a Linux path names nothing to start in.
        #[cfg(windows)]
        {
            assert_eq!(folders(b"\x1b]7;file://host/C:/My%20Files/x\x07"), [r"C:\My Files\x"]);
            assert!(folders(b"\x1b]7;file://host/home/me\x07").is_empty());
        }
        // Other OSC 9s are notifications.
        assert!(folders(b"\x1b]9;Build done\x07").is_empty());
        assert!(folders(b"\x1b]9;4;1;50\x07").is_empty());
    }

    #[test]
    fn tabs_leave_null_cells_read_as_spaces() {
        let mut t = Terminal::new(20, 3, 100, &[]);
        feed_all(&mut t, b"a\tb");
        assert_eq!(t.screen_line(0).unwrap().text(true, None, 20), "a       b");
    }

    #[test]
    fn wide_characters_take_two_cells_and_read_as_one() {
        let mut t = Terminal::new(20, 3, 100, &[]);
        feed_all(&mut t, "\u{1F600}x".as_bytes());
        assert_eq!(t.screen_line(0).unwrap().text(true, None, 20), "\u{1F600}x");
        assert_eq!(t.cursor_x(), 3);
    }

    #[test]
    fn cursor_position_report() {
        let mut t = Terminal::new(20, 5, 100, &[]);
        feed_all(&mut t, b"\x1b[3;4H\x1b[6n");
        assert_eq!(t.take_replies(), b"\x1b[3;4R");
    }

    #[test]
    fn alternate_screen_round_trip() {
        let mut t = Terminal::new(20, 5, 100, &[]);
        feed_all(&mut t, b"shell\x1b[?1049hvim\x1b[?1049l");
        assert!(!t.is_alternate());
        assert_eq!(t.screen_line(0).unwrap().text(true, None, 20), "shell");
        assert_eq!(t.cursor_x(), 5);
    }
}
