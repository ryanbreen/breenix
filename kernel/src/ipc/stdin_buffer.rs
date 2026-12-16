use super::STDIN_BUF_SIZE;

/// Stdin ring buffer
pub(super) struct StdinBuffer {
    /// Circular buffer storage
    buffer: [u8; STDIN_BUF_SIZE],
    // A bit on the last byte, including a nonempty VEOF record (termios(3)).
    ends: [u64; STDIN_BUF_SIZE / 64],
    /// Read position
    read_pos: usize,
    /// Write position
    write_pos: usize,
    /// Number of bytes in buffer
    pub(super) len: usize,
    // EOF is a record at a byte boundary, not an in-band byte. The shared
    // byte/EOF limit reserves the final slot for a canonical delimiter (termios(3)).
    produced: u64,
    consumed: u64,
    eof_positions: [u64; STDIN_BUF_SIZE],
    eof_read: usize,
    eof_write: usize,
    eof_len: usize,
}

impl StdinBuffer {
    /// Create a new empty stdin buffer
    pub(super) const fn new() -> Self {
        StdinBuffer {
            buffer: [0; STDIN_BUF_SIZE],
            ends: [0; STDIN_BUF_SIZE / 64],
            read_pos: 0,
            write_pos: 0,
            len: 0,
            produced: 0,
            consumed: 0,
            eof_positions: [0; STDIN_BUF_SIZE],
            eof_read: 0,
            eof_write: 0,
            eof_len: 0,
        }
    }

    /// Push a single byte to the buffer
    /// Returns true if the byte was added, false if buffer is full
    pub(super) fn push_byte(&mut self, byte: u8) -> bool {
        if self.is_full() { return false; }
        self.push_record_byte(byte)
    }

    /// Only a complete canonical record can use the reserved final slot.
    pub(super) fn push_record_byte(&mut self, byte: u8) -> bool {
        if self.len + self.eof_len >= STDIN_BUF_SIZE { return false; }

        self.ends[self.write_pos / 64] &= !(1 << (self.write_pos % 64));
        self.buffer[self.write_pos] = byte;
        self.write_pos = (self.write_pos + 1) % STDIN_BUF_SIZE;
        self.len += 1;
        self.produced = self.produced.wrapping_add(1);
        // Buffer -> queue order matches checked publication. Deferred delivery
        // avoids acquiring the scheduler in the input producer.
        true
    }

    pub(super) fn is_full(&self) -> bool {
        self.len + self.eof_len >= STDIN_BUF_SIZE - 1
    }

    /// Observe the next raw UART byte without consuming it before admission.
    #[cfg(target_arch = "aarch64")]
    pub(super) fn front_byte(&self) -> Option<u8> {
        (self.len != 0).then(|| self.buffer[self.read_pos])
    }

    /// Include the delimiter slot without offering it twice on a full ring.
    pub(super) fn record_room(&self) -> usize {
        STDIN_BUF_SIZE - self.len - self.eof_len
    }

    /// How many more bytes or EOF records the buffer takes.
    pub(super) fn room(&self) -> usize {
        (STDIN_BUF_SIZE - 1).saturating_sub(self.len + self.eof_len)
    }

    pub(super) fn end_record(&mut self) {
        let last = (self.write_pos + STDIN_BUF_SIZE - 1) % STDIN_BUF_SIZE;
        self.ends[last / 64] |= 1 << (last % 64);
    }

    /// Read bytes from the buffer into the provided slice
    /// Returns the number of bytes actually read
    pub(super) fn read_bytes(&mut self, buf: &mut [u8]) -> usize {
        self.read_mode(buf, true)
    }

    pub(super) fn discard_eof(&mut self) {
        // LineDiscipline::set_termios also drops VEOF on entry to raw mode.
        self.eof_read = self.eof_write;
        self.eof_len = 0;
    }

    pub(super) fn read_mode(&mut self, buf: &mut [u8], canonical: bool) -> usize {
        if buf.is_empty() { return 0; }
        if !canonical { self.discard_eof(); }
        if self.eof_ready() {
            self.eof_read = (self.eof_read + 1) % STDIN_BUF_SIZE;
            self.eof_len -= 1;
            return 0;
        }
        let to_read = buf.len().min(self.len);
        let mut read = 0;

        while read < to_read && !self.eof_ready() {
            let end = self.ends[self.read_pos / 64] & (1 << (self.read_pos % 64)) != 0;
            buf[read] = self.buffer[self.read_pos];
            self.read_pos = (self.read_pos + 1) % STDIN_BUF_SIZE;
            read += 1;
            self.consumed = self.consumed.wrapping_add(1);
            if canonical && end { break; }
        }

        self.len -= read;
        read
    }

    pub(super) fn eof_ready(&self) -> bool {
        self.eof_len != 0 && self.eof_positions[self.eof_read] == self.consumed
    }

    pub(super) fn push_eof(&mut self) -> bool {
        if self.len + self.eof_len >= STDIN_BUF_SIZE - 1 {
            return false;
        }
        self.eof_positions[self.eof_write] = self.produced;
        self.eof_write = (self.eof_write + 1) % STDIN_BUF_SIZE;
        self.eof_len += 1;
        true
    }

    pub(super) fn flush(&mut self) {
        self.len = 0;
        self.read_pos = self.write_pos;
        self.consumed = self.produced;
        self.eof_len = 0;
        self.eof_read = self.eof_write;
    }

    /// Check if neither bytes nor an EOF record can be read.
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0 && !self.eof_ready()
    }

    /// Get number of bytes available to read
    pub(super) fn available(&self) -> usize {
        self.len
    }
}

