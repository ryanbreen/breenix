//! One deterministic mutation per case. Capture and replay share this code.
use super::{Fields, Json, MAX_OUTPUT};
use std::{fs::File, io::Read, path::Path};

#[derive(Clone, Copy)]
enum Mutation {
    Flip,
    Truncate,
    Length(usize),
}

#[derive(Clone, Copy)]
pub struct Fuzz {
    random: u64,
    mutation: Mutation,
    pub(crate) count: u64,
    pub status: u8,
    pub steps: u64,
    pub memory: u64,
}

impl Fuzz {
    pub(super) fn parse(value: Json) -> Result<Self, String> {
        let mut fields = Fields::new(value)?;
        let mutation = match fields.required_string("mutation")?.as_str() {
            "flip" => Mutation::Flip,
            "truncate" => Mutation::Truncate,
            "length" => Mutation::Length(fields.integer("offset")?.unwrap_or(0) as usize),
            _ => return Err("unknown fuzz mutation".into()),
        };
        let mut number = |key, min, max| {
            fields
                .integer(key)?
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| format!("fuzz {key} must be in {min}..={max}"))
        };
        let spec = Self {
            random: number("seed", 0, u64::MAX)?,
            mutation,
            count: number("count", 1, 4096)?,
            status: number("status", 1, 123)? as u8,
            steps: number("steps", 1, u64::MAX)?,
            memory: number("memory", 1, 64 * 1024 * 1024)?,
        };
        fields.finish()?;
        Ok(spec)
    }

    pub(super) fn at(mut self, index: u64) -> Self {
        // Independent counters, mixed with the SplitMix64 finalizer
        // (Steele, Lea, and Flood, OOPSLA 2014, Stafford variant 13).
        let mut x = self
            .random
            .wrapping_add((index + 1).wrapping_mul(0x9e3779b97f4a7c15));
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        self.random = x ^ (x >> 31);
        self
    }

    pub fn input(&self, path: &Path) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("fuzz input: {e}"))?;
        self.mutate(&bytes)
    }

    pub fn mutate(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        if input.is_empty() || input.len() > MAX_OUTPUT {
            return Err("fuzz needs a nonempty seed file up to 1 MiB".into());
        }
        let mut bytes = input.to_vec();
        let n = self.random as usize;
        match self.mutation {
            Mutation::Truncate => bytes.truncate(n % input.len()),
            Mutation::Flip => bytes[(n / 8) % input.len()] ^= 1 << (n % 8),
            Mutation::Length(offset) => {
                let field = bytes
                    .get_mut(offset..)
                    .and_then(|s| s.get_mut(..4))
                    .ok_or("length field outside seed file")?;
                // Force a different 32-bit length, including large declarations.
                let mask = (n as u32) | 1;
                for (byte, delta) in field.iter_mut().zip(mask.to_le_bytes()) {
                    *byte ^= delta;
                }
            }
        }
        Ok(bytes)
    }

    /// Require the decoder to account for its work even on a format error.
    /// The final meter line is separate from the reference diagnostic.
    pub fn check<'a>(&self, status: &str, stderr: &'a [u8]) -> Result<&'a [u8], String> {
        if status != self.status.to_string() {
            return Err(format!("expected fuzz exit {}, got {status}", self.status));
        }
        let lines = stderr.strip_suffix(b"\n").ok_or("missing fuzz meter")?;
        let end = lines.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        let steps = lines[end..]
            .strip_prefix(b"BTEST_STEPS=")
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n > 0)
            .ok_or("missing or invalid fuzz meter")?;
        if steps > self.steps {
            return Err(format!("decoder used {steps} steps, limit {}", self.steps));
        }
        Ok(&stderr[..end])
    }
}
