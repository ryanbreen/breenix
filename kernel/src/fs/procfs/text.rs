//! A proc read owns its output until rendering succeeds.
use alloc::string::String;
use core::fmt::{self, Write};

pub(super) const OUT_OF_MEMORY: i32 = -12;

#[derive(Default)]
pub(super) struct Text(String);

impl Text {
    pub(super) fn with_capacity(bytes: usize) -> Result<Self, i32> {
        let mut text = String::new();
        text.try_reserve_exact(bytes).map_err(oom)?;
        Ok(Self(text))
    }

    pub(super) fn from_string(string: String) -> Self {
        Self(string)
    }

    pub(super) fn finish(self) -> String {
        self.0
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn append(&mut self, part: &str) -> Result<(), i32> {
        self.write_str(part).map_err(oom)
    }

    pub(super) fn append_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<(), i32> {
        self.write_fmt(args).map_err(oom)
    }
}

impl Write for Text {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        self.0.try_reserve(part.len()).map_err(|_| fmt::Error)?;
        self.0.push_str(part);
        Ok(())
    }
}

pub(super) fn oom<T>(_: T) -> i32 {
    OUT_OF_MEMORY
}

pub(super) fn render(args: fmt::Arguments<'_>) -> Result<String, i32> {
    let mut out = Text::default();
    out.append_fmt(args)?;
    Ok(out.finish())
}
