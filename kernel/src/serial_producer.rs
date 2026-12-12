use crate::serial_writer::Writer;

pub(super) fn wrote(writer: Writer, byte: u8) {
    if writer != Writer::Evidence { crate::graphics::boot_ribbon::byte(byte); }
    crate::serial_writer::wrote(writer, byte);
}
