//! GNU M4 manual section 15.2. Sizes denote bytes, so embedded newlines
//! and non-UTF-8 names need no escaping.
use super::*;

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid frozen state")
}

fn pair(out: &mut impl Write, kind: char, x: &[u8], y: &[u8]) -> Result<()> {
    writeln!(out, "{kind}{},{}", x.len(), y.len())?;
    out.write_all(x)?;
    out.write_all(y)?;
    out.write_all(b"\n")
}

impl<W: Write> Processor<W> {
    pub(super) fn freeze(&self, out: &mut impl Write) -> Result<()> {
        out.write_all(b"V1\n")?;
        pair(out, 'Q', &self.left, &self.right)?;
        pair(out, 'C', &self.comment, &self.stop)?;
        let mut names = self.defs.keys().collect::<Vec<_>>();
        names.sort_unstable();
        for name in names {
            for def in &self.defs[name] {
                match def {
                    Definition::Text(body) => pair(out, 'T', name, body)?,
                    Definition::Builtin(op) => pair(out, 'F', name, op.as_bytes())?,
                }
            }
        }
        for (number, data) in &self.diversions {
            writeln!(out, "D{number},{}", data.len())?;
            out.write_all(data)?;
            out.write_all(b"\n")?;
        }
        writeln!(out, "D{},0\n", self.dest)
    }

    pub(super) fn load(&mut self, mut data: &[u8]) -> Result<()> {
        let mut version = false;
        self.defs.clear();
        while !data.is_empty() {
            let newline = data.iter().position(|&c| c == 10).ok_or_else(bad)?;
            let header = &data[..newline];
            data = &data[newline + 1..];
            if header.is_empty() || header.starts_with(b"#") {
                continue;
            }
            if !version {
                if header != b"V1" {
                    return Err(if header.starts_with(b"V") {
                        io::Error::new(
                            io::ErrorKind::Unsupported,
                            "unsupported frozen state version",
                        )
                    } else {
                        bad()
                    });
                }
                version = true;
                continue;
            }
            let (first, last) = std::str::from_utf8(&header[1..])
                .ok()
                .and_then(|s| s.split_once(','))
                .ok_or_else(bad)?;
            let length = last.parse::<usize>().map_err(|_| bad())?;
            let prefix = if header[0] == b'D' {
                0
            } else {
                first.parse::<usize>().map_err(|_| bad())?
            };
            let size = prefix.checked_add(length).ok_or_else(bad)?;
            if data.get(size) != Some(&10) {
                return Err(bad());
            }
            let (x, y) = data[..size].split_at(prefix);
            data = &data[size + 1..];
            match header[0] {
                b'T' => self.define(x, Definition::Text(y.to_vec()), true),
                b'F' => {
                    let op = BUILTINS
                        .split_whitespace()
                        .chain(EXTENSIONS.split_whitespace())
                        .find(|op| op.as_bytes() == y)
                        .ok_or_else(bad)?;
                    self.define(x, Definition::Builtin(op), true)
                }
                b'Q' => {
                    self.left = x.to_vec();
                    self.right = y.to_vec();
                }
                b'C' => {
                    self.comment = x.to_vec();
                    self.stop = y.to_vec();
                }
                b'D' => {
                    self.dest = first.parse().map_err(|_| bad())?;
                    self.emit(y)?;
                }
                _ => return Err(bad()),
            }
        }
        if !version {
            return Err(bad());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_state_retains_stack_and_diversion() {
        let mut m = Processor::new(Vec::new(), false, false);
        m.process(
            b"base",
            b"define(`a',`\xff')pushdef(`a',`outer')divert(4)\n",
        )
        .unwrap();
        let mut state = Vec::new();
        m.freeze(&mut state).unwrap();
        let mut next = Processor::new(Vec::new(), false, false);
        next.load(&state).unwrap();
        next.process(b"input", b"a popdef(`a')a divert(0)undivert")
            .unwrap();
        assert_eq!(next.out, b"\nouter \xff ");
        assert!(next.load(b"V1\nT3,2\nabc\n").is_err());
    }
}
