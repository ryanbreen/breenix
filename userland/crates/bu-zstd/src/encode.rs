//! Frames, RFC 8878 section 3.1.1, from one matcher or from parallel jobs.
use super::*;
use crate::matcher::Matcher;
use crate::params::{Long, Params};
use std::time::{Duration, Instant};

/// How to write one frame.
pub struct Settings<'a> {
    pub params: Params,
    pub long: Option<Long>,
    pub checksum: bool,
    /// The exact size of the input, when it is known.
    pub size: Option<u64>,
    /// Record that size in the frame header.
    pub store_size: bool,
    pub dictionary: Option<&'a Dictionary>,
    pub store_id: bool,
    pub workers: usize,
    /// Bytes for each parallel job. Zero derives it from the window.
    pub job: usize,
    /// History each job takes from the one before: 9 is a whole window, and
    /// each step down is half as much. 1 is none, and 0 is the default.
    pub overlap: u32,
    /// Restart at points the content chooses, so that a change to the input
    /// changes little of the output.
    pub rsyncable: bool,
    /// Aim for compressed blocks of this size. Zero uses full blocks.
    pub block: usize,
    /// Change the level between these limits as the output keeps up or not.
    pub adapt: Option<(i32, i32, i32)>,
}

impl Settings<'_> {
    pub fn new(level: i32, size: Option<u64>) -> Self {
        Self {
            params: Params::new(level, size),
            long: None,
            checksum: true,
            size,
            store_size: true,
            dictionary: None,
            store_id: true,
            workers: 1,
            job: 0,
            overlap: 0,
            rsyncable: false,
            block: 0,
            adapt: None,
        }
    }

    fn header(&self) -> (Vec<u8>, usize) {
        let size = self.size.filter(|_| self.store_size);
        let window = 1u64 << self.params.window;
        let single = size.is_some_and(|n| n <= window);
        let id = self.dictionary.map_or(0, |d| d.id);
        let id = if self.store_id { id } else { 0 };
        let id_code = match id {
            0 => 0,
            1..=0xff => 1,
            0x100..=0xffff => 2,
            _ => 3,
        };
        let size_code = match size {
            None | Some(..=0xff) => 0,
            Some(..=0x100ff) => 1,
            Some(..=0xffff_ffff) => 2,
            _ => 3,
        };
        let mut h = MAGIC.to_le_bytes().to_vec();
        h.push(
            size_code << 6 | u8::from(single) << 5 | u8::from(self.checksum) << 2 | id_code as u8,
        );
        if !single {
            h.push(((self.params.window - 10) << 3) as u8);
        }
        h.extend_from_slice(&id.to_le_bytes()[..[0, 1, 2, 4][id_code]]);
        if let Some(n) = size {
            let stored = if size_code == 1 { n - 256 } else { n };
            h.extend_from_slice(&stored.to_le_bytes()[..[1, 2, 4, 8][size_code as usize]]);
        }
        let limit = if single { size.unwrap_or(0) } else { window };
        (h, limit as usize)
    }
}

/// Input that is read ahead, so that the last block is known as such.
struct Source<R> {
    reader: R,
    ahead: Vec<u8>,
    ended: bool,
    hash: Option<Hash>,
    total: u64,
}
impl<R: Read> Source<R> {
    /// Have `n` bytes ready, or all that are left.
    fn fill(&mut self, n: usize) -> Result<()> {
        if !self.ended && self.ahead.len() < n {
            let want = (n - self.ahead.len()) as u64;
            let got = self
                .reader
                .by_ref()
                .take(want)
                .read_to_end(&mut self.ahead)?;
            self.ended = (got as u64) < want;
        }
        Ok(())
    }
    /// Take up to `n` bytes. The flag tells whether they are the last.
    fn take(&mut self, n: usize) -> Result<(Vec<u8>, bool)> {
        self.fill(n + 1)?;
        let rest = self.ahead.split_off(n.min(self.ahead.len()));
        let data = std::mem::replace(&mut self.ahead, rest);
        if let Some(hash) = &mut self.hash {
            hash.add(&data);
        }
        self.total += data.len() as u64;
        Ok((data, self.ahead.is_empty() && self.ended))
    }
}

/// Encode `data` as blocks and mark the last when the frame ends with it.
fn blocks(m: &mut Matcher, data: &[u8], limit: usize, target: usize, end: bool, out: &mut Vec<u8>) {
    let limit = limit.clamp(1, BLOCK);
    let mut size = limit;
    if target != 0 {
        size = target.min(limit);
    }
    let mut rest = data;
    loop {
        let (piece, after) = rest.split_at(size.min(rest.len()));
        rest = after;
        let known = m.recent;
        let found = m.block(piece);
        let packed = write::compress(&found, piece.len());
        let (kind, len, payload) = if piece.len() > 3 && piece.iter().all(|b| *b == piece[0]) {
            (1, piece.len(), &piece[..1])
        } else if let Some(data) = &packed {
            (2, data.len(), &data[..])
        } else {
            (0, piece.len(), piece)
        };
        if kind != 2 {
            // The decoder sees no sequences here, and keeps its offsets.
            m.recent = known;
        }
        let last = end && rest.is_empty();
        let head = len << 3 | kind << 1 | usize::from(last);
        out.extend_from_slice(&head.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
        if target != 0 {
            size = (piece.len().max(1) * target / payload.len().max(1))
                .clamp(target.min(limit), limit);
        }
        if rest.is_empty() {
            return;
        }
    }
}

struct Job {
    /// History, then the job's own bytes from `start`.
    data: Vec<u8>,
    start: usize,
    first: bool,
    end: bool,
}

/// The first point after which a rolling hash of 32 bytes has 19 zero bits.
fn sync_point(data: &[u8]) -> Option<usize> {
    const WIDTH: usize = 32;
    const MIX: u64 = 0x9e37_79b9_7f4a_7c15;
    let oldest = (0..WIDTH).fold(1u64, |n, _| n.wrapping_mul(MIX));
    let mut hash = 0u64;
    for (i, &b) in data.iter().enumerate() {
        hash = hash.wrapping_mul(MIX).wrapping_add(u64::from(b) + 1);
        if i >= WIDTH {
            hash = hash.wrapping_sub(oldest.wrapping_mul(u64::from(data[i - WIDTH]) + 1));
            if hash >> 45 == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// A short input doesn't need a chain for the whole window.
fn fitted(mut p: Params, positions: usize) -> Params {
    p.chain = p.chain.min(positions.max(1 << 17).ilog2() + 2);
    p
}

fn first(m: &mut Matcher, dictionary: Option<&Dictionary>) {
    m.recent = dictionary.map_or([1, 4, 8], |d| d.offsets);
}

fn parallel<R: Read>(
    s: &Settings<'_>,
    source: &mut Source<R>,
    out: &mut impl Write,
    limit: usize,
) -> Result<()> {
    let window = 1usize << s.params.window;
    let size = if s.job == 0 { 4 * window } else { s.job };
    let size = size.clamp(512 << 10, 1 << 30);
    let overlap = match s.overlap {
        0 => window / 8,
        n => (window >> (9 - n.min(9))) * usize::from(n > 1),
    };
    let content = s.dictionary.map_or(&[][..], |d| &d.content);
    let mut history = Vec::new();
    let mut is_first = true;
    let mut done = false;
    while !done {
        let mut jobs = Vec::new();
        while jobs.len() < s.workers.max(1) && !done {
            let mut n = size;
            let mut fresh = false;
            if s.rsyncable {
                source.fill(size)?;
                if let Some(at) = sync_point(&source.ahead) {
                    n = at;
                    fresh = true;
                }
            }
            let (data, end) = source.take(n)?;
            done = end;
            let mut all = if is_first {
                content.to_vec()
            } else {
                std::mem::take(&mut history)
            };
            let start = all.len();
            all.extend(&data);
            if !fresh {
                history = data[data.len() - overlap.min(data.len())..].to_vec();
            }
            jobs.push(Job {
                data: all,
                start,
                first: is_first,
                end,
            });
            is_first = false;
        }
        let run = |job: &Job| {
            let params = fitted(s.params, job.data.len());
            let mut m = Matcher::new(params, s.long, limit, &job.data[..job.start], job.first);
            if job.first {
                first(&mut m, s.dictionary);
            }
            let mut packed = Vec::new();
            blocks(
                &mut m,
                &job.data[job.start..],
                limit,
                s.block,
                job.end,
                &mut packed,
            );
            packed
        };
        let packed: Vec<Vec<u8>> = if let [job] = &jobs[..] {
            vec![run(job)]
        } else {
            std::thread::scope(|scope| {
                let threads: Vec<_> = jobs.iter().map(|job| scope.spawn(|| run(job))).collect();
                threads
                    .into_iter()
                    .map(|t| t.join().map_err(|_| io::Error::other("a worker failed")))
                    .collect::<Result<_>>()
            })?
        };
        for data in packed {
            out.write_all(&data)?;
        }
    }
    Ok(())
}

fn serial<R: Read>(
    s: &Settings<'_>,
    source: &mut Source<R>,
    out: &mut impl Write,
    limit: usize,
) -> Result<()> {
    let content = s.dictionary.map_or(&[][..], |d| &d.content);
    let mut params = s.params;
    source.fill(BLOCK + 1)?;
    if source.ended {
        params = fitted(params, content.len() + source.ahead.len());
    }
    let mut m = Matcher::new(params, s.long, limit, content, true);
    first(&mut m, s.dictionary);
    let mut packed = Vec::new();
    let mut spent = [Duration::ZERO; 2];
    let mut level = s.adapt.map_or(0, |a| a.0);
    let mut count = 0;
    loop {
        let (data, end) = source.take(limit.clamp(1, BLOCK))?;
        let start = Instant::now();
        packed.clear();
        blocks(&mut m, &data, limit, s.block, end, &mut packed);
        let middle = Instant::now();
        out.write_all(&packed)?;
        if end {
            return Ok(());
        }
        spent[0] += middle - start;
        spent[1] += middle.elapsed();
        count += 1;
        let Some((_, low, high)) = s.adapt else {
            continue;
        };
        if count % 8 != 0 {
            continue;
        }
        // Compress harder while the output is what holds us up.
        let next = if spent[1] > spent[0] {
            level + 1
        } else {
            level - 1
        };
        let next = next.clamp(low, high);
        if next != level {
            level = next;
            let window = s.params.window;
            m.retune(Params {
                window,
                ..Params::new(level, s.size)
            });
        }
        spent = [Duration::ZERO; 2];
    }
}

/// Write one frame, and return the size of its input.
pub fn encode_with(input: impl Read, mut out: impl Write, s: &Settings<'_>) -> Result<u64> {
    let (head, limit) = s.header();
    let mut source = Source {
        reader: input,
        ahead: Vec::new(),
        ended: false,
        hash: s.checksum.then(Hash::new),
        total: 0,
    };
    out.write_all(&head)?;
    if s.workers > 1 && s.adapt.is_none() || s.rsyncable {
        parallel(s, &mut source, &mut out, limit)?;
    } else {
        serial(s, &mut source, &mut out, limit)?;
    }
    if s.size.is_some_and(|n| n != source.total) {
        return Err(fault(Fault::Size));
    }
    if let Some(hash) = source.hash {
        out.write_all(&hash.finish().to_le_bytes())?;
    }
    out.flush()?;
    Ok(source.total)
}

pub fn encode(input: impl Read, out: impl Write, level: i32, checksum: bool) -> Result<()> {
    let settings = Settings {
        checksum,
        ..Settings::new(level, None)
    };
    encode_with(input, out, &settings).map(|_| ())
}
