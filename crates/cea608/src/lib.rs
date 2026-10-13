//! DVD caption packets and fixed CEA-608 memories. Sources: `docs/DVD_NAVIGATION.md`.
#![no_std]

/// Invalid or unsupported DVD wrapper.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Bounds,
    Packet,
}
/// One caption cell. A NUL glyph is transparent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Cell {
    pub glyph: char,
    pub colour: u8,
    pub underline: bool,
    pub italics: bool,
    pub flash: bool,
}
impl Cell {
    pub const EMPTY: Self = Self {
        glyph: '\0',
        colour: 0,
        underline: false,
        italics: false,
        flash: false,
    };
}
/// A complete displayed caption memory, in row-major order.
pub type Screen = [Cell; 480];
/// One DVD GOP caption packet, without the MPEG start code.
#[derive(Clone, Debug)]
pub struct Packet {
    count: u8,
    fields: [Field; 63],
}
/// One line-21 field entry in transmission order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Field {
    /// Field 1 is index 0; field 2 is index 1.
    pub index: u8,
    pub pair: [u8; 2],
}
impl Packet {
    /// # Errors
    /// Rejects malformed recognized packets. Unrelated user data returns None.
    pub fn parse(bytes: &[u8]) -> Result<Option<Self>, Error> {
        if !bytes.starts_with(b"CC") {
            return Ok(None);
        }
        if bytes.len() < 5 {
            return Err(Error::Bounds);
        }
        if bytes[..4] != [0x43, 0x43, 1, 0xf8] || bytes[4] & 0x40 != 0 {
            return Err(Error::Packet);
        }
        // McPoodle's theneitherworld copy: five-bit pair count plus extra field.
        let count = ((bytes[4] >> 1) & 31) * 2 + (bytes[4] & 1);
        let end = 5 + usize::from(count) * 3;
        if bytes.len() < end {
            return Err(Error::Bounds);
        }
        if bytes[end..].iter().any(|b| *b != 0) {
            return Err(Error::Packet);
        }
        let first = u8::from(bytes[4] & 128 == 0);
        let entries = bytes[5..end].as_chunks::<3>().0;
        let identical_tags = entries.iter().all(|entry| entry[0] == 0xff);
        let mut result = Self {
            count,
            fields: [Field {
                index: 0,
                pair: [0x80; 2],
            }; 63],
        };
        for (n, (p, dst)) in entries.iter().zip(&mut result.fields).enumerate() {
            let field = first ^ u8::from(n % 2 != 0);
            if !identical_tags && p[0] != if field == 0 { 0xff } else { 0xfe } {
                return Err(Error::Packet);
            }
            *dst = Field {
                index: field,
                pair: [p[1], p[2]],
            };
        }
        Ok(Some(result))
    }
    #[must_use]
    pub fn fields(&self) -> &[Field] {
        &self.fields[..usize::from(self.count)]
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Pop,
    Paint,
    Roll(u8),
    Text,
}
#[derive(Clone, Debug)]
struct Channel {
    shown: Screen,
    hidden: Screen,
    row: usize,
    col: usize,
    pen: Cell,
    mode: Mode,
}
impl Default for Channel {
    fn default() -> Self {
        Self {
            shown: [Cell::EMPTY; 480],
            hidden: [Cell::EMPTY; 480],
            row: 14,
            col: 0,
            pen: Cell::EMPTY,
            mode: Mode::Pop,
        }
    }
}
impl Channel {
    fn memory(&mut self) -> &mut Screen {
        if self.mode == Mode::Pop {
            &mut self.hidden
        } else {
            &mut self.shown
        }
    }
    fn put(&mut self, glyph: char) {
        if self.mode == Mode::Text {
            return;
        }
        let at = self.row * 32 + self.col;
        let cell = Cell { glyph, ..self.pen };
        self.memory()[at] = cell;
        self.col = (self.col + 1).min(31);
    }
    fn backspace(&mut self) {
        if self.col != 0 {
            self.col -= 1;
            let at = self.row * 32 + self.col;
            self.memory()[at] = Cell::EMPTY;
        }
    }
    fn attributes(&mut self, b: u8) {
        let colour = (b >> 1) & 7;
        self.pen.underline = b & 1 != 0;
        self.pen.flash = false;
        self.pen.italics = colour == 7;
        if colour != 7 {
            self.pen.colour = colour;
        }
    }
    fn pac(&mut self, a: u8, b: u8) {
        let base = match a & 7 {
            0 => 10,
            1 => 0,
            2 => 2,
            3 => 11,
            4 => 13,
            5 => 4,
            6 => 6,
            _ => 8,
        };
        let row = base + usize::from(b & 32 != 0);
        if row >= 15 || a == 0x10 && b & 32 != 0 {
            return;
        }
        if let Mode::Roll(rows) = self.mode {
            let old = self.shown;
            self.shown = [Cell::EMPTY; 480];
            for offset in 0..usize::from(rows) {
                if let (Some(src), Some(dst)) =
                    (self.row.checked_sub(offset), row.checked_sub(offset))
                {
                    self.shown[dst * 32..dst * 32 + 32]
                        .copy_from_slice(&old[src * 32..src * 32 + 32]);
                }
            }
        }
        self.row = row;
        self.col = if b & 16 != 0 {
            usize::from((b >> 1) & 7) * 4
        } else {
            0
        };
        self.pen = Cell::EMPTY;
        if b & 16 != 0 {
            self.pen.underline = b & 1 != 0;
        } else {
            self.attributes(b);
        }
    }
    fn control(&mut self, b: u8) {
        match b {
            0x20 => self.mode = Mode::Pop,
            0x21 if self.mode != Mode::Text => self.backspace(),
            0x24 if self.mode != Mode::Text => {
                let start = self.row * 32 + self.col;
                let end = self.row * 32 + 32;
                self.memory()[start..end].fill(Cell::EMPTY);
            }
            0x25..=0x27 => {
                let rows = b - 0x23;
                if !matches!(self.mode, Mode::Roll(_)) {
                    self.shown = [Cell::EMPTY; 480];
                    self.hidden = [Cell::EMPTY; 480];
                    self.row = 14;
                    self.col = 0;
                }
                self.mode = Mode::Roll(rows);
                let top = self.row.saturating_sub(usize::from(rows) - 1);
                self.shown[..top * 32].fill(Cell::EMPTY);
            }
            0x28 if self.mode != Mode::Text => {
                self.pen.flash = true;
                self.put(' ');
            }
            0x29 => self.mode = Mode::Paint,
            0x2a | 0x2b => self.mode = Mode::Text,
            0x2c => self.shown = [Cell::EMPTY; 480],
            0x2d => {
                if let Mode::Roll(rows) = self.mode {
                    let top = self.row.saturating_sub(usize::from(rows) - 1);
                    self.shown
                        .copy_within((top + 1) * 32..(self.row + 1) * 32, top * 32);
                    self.shown[self.row * 32..(self.row + 1) * 32].fill(Cell::EMPTY);
                    self.col = 0;
                    self.pen = Cell::EMPTY;
                }
            }
            0x2e => self.hidden = [Cell::EMPTY; 480],
            0x2f => {
                core::mem::swap(&mut self.shown, &mut self.hidden);
                self.mode = Mode::Pop;
            }
            _ => {}
        }
    }
}
/// Four independently decoded caption channels. Field indices are zero-based.
#[derive(Clone, Debug, Default)]
pub struct Decoder {
    channels: [Channel; 4],
    active: [usize; 2],
    previous: [Option<[u8; 2]>; 2],
    xds: bool,
}
impl Decoder {
    /// Initializes caller-owned storage without a complete decoder temporary.
    #[inline(never)]
    #[allow(unsafe_code)]
    pub fn initialize(storage: &mut core::mem::MaybeUninit<Self>) -> &mut Self {
        let decoder = storage.as_mut_ptr();
        // SAFETY: storage is aligned, uniquely borrowed, and large enough for
        // Self. Initialize each field before exposing the complete value.
        unsafe {
            let channels = core::ptr::addr_of_mut!((*decoder).channels).cast::<Channel>();
            for index in 0..4 {
                channels.add(index).write(Channel::default());
            }
            core::ptr::addr_of_mut!((*decoder).active).write([0; 2]);
            core::ptr::addr_of_mut!((*decoder).previous).write([None; 2]);
            core::ptr::addr_of_mut!((*decoder).xds).write(false);
            storage.assume_init_mut()
        }
    }
    #[must_use]
    pub fn screens(&self) -> [Screen; 4] {
        core::array::from_fn(|n| self.channels[n].shown)
    }
    /// Borrows one displayed caption memory without copying all four screens.
    #[must_use]
    pub fn screen(&self, channel: usize) -> Option<&Screen> {
        self.channels.get(channel).map(|channel| &channel.shown)
    }

    /// Consumes one field pair. Bad parity is discarded; text and XDS are suppressed.
    pub fn push(&mut self, field: usize, bytes: [u8; 2]) {
        if field > 1 {
            return;
        }
        if bytes.iter().any(|b| b.count_ones() % 2 == 0) {
            self.previous[field] = None;
            return;
        }
        let [a, b] = bytes.map(|b| b & 127);
        if field == 1 && (1..=15).contains(&a) {
            self.xds = a != 15;
            self.previous[field] = None;
            return;
        }
        let control = (0x10..=0x1f).contains(&a) && b >= 0x20;
        if control {
            if self.previous[field] == Some([a, b]) {
                self.previous[field] = None;
                return;
            }
            self.previous[field] = Some([a, b]);
            self.active[field] = usize::from(a & 8 != 0);
            if field == 1 {
                self.xds = false;
            }
        } else {
            self.previous[field] = None;
        }
        if field == 1 && self.xds {
            return;
        }
        let channel = &mut self.channels[field * 2 + self.active[field]];
        if control {
            let a = a & 0x17;
            if b >= 0x40 {
                if channel.mode != Mode::Text {
                    channel.pac(a, b);
                }
            } else if a == 0x14 || a == 0x15 {
                channel.control(b);
            } else if channel.mode == Mode::Text {
                // Text service attributes do not change caption memory.
            } else if a == 0x17 && (0x21..=0x23).contains(&b) {
                channel.col = (channel.col + usize::from(b - 0x20)).min(31);
            } else if a == 0x11 && b <= 0x2f {
                channel.attributes(b);
                channel.put(' ');
            } else if a == 0x11 && b >= 0x30 {
                channel.put(special(b));
            }
            // Extended alphabet controls are outside the FCC 2011 base table.
        } else {
            for b in [a, b] {
                if b >= 0x20 {
                    channel.put(basic(b));
                }
            }
        }
    }
}
fn basic(b: u8) -> char {
    match b {
        0x2a => 'á',
        0x5c => 'é',
        0x5e => 'í',
        0x5f => 'ó',
        0x60 => 'ú',
        0x7b => 'ç',
        0x7c => '÷',
        0x7d => 'Ñ',
        0x7e => 'ñ',
        0x7f => '■',
        _ => char::from(b),
    }
}
fn special(b: u8) -> char {
    match b {
        0x30 => '®',
        0x31 => '°',
        0x32 => '½',
        0x33 => '¿',
        0x34 => '™',
        0x35 => '¢',
        0x36 => '£',
        0x37 => '♪',
        0x38 => 'à',
        0x39 => '\0',
        0x3a => 'è',
        0x3b => 'â',
        0x3c => 'ê',
        0x3d => 'î',
        0x3e => 'ô',
        _ => 'û',
    }
}
