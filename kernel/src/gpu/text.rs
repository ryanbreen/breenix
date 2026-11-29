//! Fallible formatting for GPU diagnostics. Failed writes discard the record.
use alloc::string::String;
use core::fmt::{self, Write};

#[derive(Default)]
pub(crate) struct Text(String);

impl Text {
    pub(crate) fn finish(self) -> String {
        self.0
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        self.0.try_reserve(part.len()).map_err(|_| fmt::Error)?;
        self.0.push_str(part);
        Ok(())
    }
}

pub(crate) fn render(args: fmt::Arguments<'_>) -> Result<String, &'static str> {
    let mut text = Text::default();
    text.write_fmt(args).map_err(|_| "GPU diagnostic text allocation")?;
    Ok(text.finish())
}

pub(crate) struct Hex<'a>(pub(crate) &'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}
