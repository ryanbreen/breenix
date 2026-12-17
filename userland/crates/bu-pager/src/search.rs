//! less(1) /pattern, ?pattern and --search-options. Keep match offsets
//! relative to the original byte stream, including invalid UTF-8.
use super::{
    layout::{Layout, Page},
    Display, InputFile, Options, Source,
};
use bu_bytes::ByteSlice;
use bu_regex::Regex;
use std::{io, ops::Range};

/// The input interval for / and ? differs from that for n and N.
pub struct View<'a> {
    pub index: usize,
    pub top: usize,
    pub page: &'a Page,
    pub layout: &'a Layout<'a, 'a>,
    pub display: &'a mut Display,
}

pub struct Search {
    re: Regex,
    pub backwards: bool,
    pub hit: Option<usize>,
    pub begin: bool,
    pub across: bool,
    pub keep: bool,
    pub wrap: bool,
    pub invert: bool,
    groups: Vec<usize>,
}
pub fn edit_label(mark: u8, flags: &[u8], line: &[u8]) -> Vec<u8> {
    let mut label = Vec::new();
    if matches!(mark, b'/' | b'?') {
        for &flag in flags {
            let name: &[u8] = match flag {
                b'E' => b"EOF-ignore ",
                b'F' => b"First-file ",
                b'K' => b"Keep-pos ",
                b'N' => b"Non-match ",
                b'R' => b"Regex-off ",
                b'W' => b"Wrap ",
                _ => continue,
            };
            label.extend_from_slice(name);
        }
    }
    label.push(mark);
    label.extend_from_slice(line);
    label
}

impl Search {
    pub fn new(
        mut pattern: &[u8],
        backwards: bool,
        opt: &Options,
        modifiers: &[u8],
    ) -> io::Result<Self> {
        let mut flags = modifiers.to_vec();
        while let Some((&c, rest)) = pattern.split_first().filter(|_| !opt.more) {
            let modifier = match c {
                b'!' => b'N',
                b'*' => b'E',
                b'@' => b'F',
                5 | 6 | 11 | 14 | 18 | 23 => c + 64,
                12 => {
                    pattern = rest;
                    break;
                }
                _ => break,
            };
            flags.push(modifier);
            pattern = rest;
        }
        let icase = opt.ignore
            || opt.smart
                && !pattern
                    .units()
                    .any(|u| u.scalar().is_some_and(char::is_uppercase));
        let mut quoted = Vec::new();
        if flags.contains(&b'R') {
            for &b in pattern {
                if b"\\.^$[]{}*+?|()".contains(&b) {
                    quoted.push(b'\\')
                }
                quoted.push(b)
            }
        }
        let pattern = if flags.contains(&b'R') {
            quoted.as_slice()
        } else {
            pattern
        };
        let re = Regex::new_bytes(
            pattern,
            bu_regex::Options {
                icase,
                extended: !opt.more,
                ..Default::default()
            },
        )
        .map_err(io::Error::other)?;
        Ok(Self {
            re,
            backwards,
            hit: None,
            begin: flags.contains(&b'F'),
            across: flags.contains(&b'E'),
            keep: flags.contains(&b'K'),
            wrap: flags.contains(&b'W'),
            invert: flags.contains(&b'N'),
            groups: flags
                .iter()
                .filter(|b| b.is_ascii_digit())
                .map(|&b| (b - b'0') as usize)
                .collect(),
        })
    }

    // Initial searches and prompted searches use the same horizontal target.
    pub fn visible_shift(
        &self,
        src: &mut Source,
        pos: usize,
        opt: &Options,
        width: usize,
        shift: usize,
    ) -> io::Result<usize> {
        if !opt.chop || self.keep || self.invert {
            return Ok(shift);
        }
        let end = src.next(pos, false)?;
        let text = src.text(pos, end)?;
        let from = if opt.skip_columns {
            column_end(&text, opt.columns)
        } else {
            0
        };
        let Some(span) = self.range(&text, from)? else {
            return Ok(shift);
        };
        let col = bu_screen::columns(&text[..span.start]);
        let last = bu_screen::columns(&text[..span.end]);
        let gutter = if opt.number {
            opt.number_width.min(width) + 1
        } else {
            0
        } + if opt.status {
            opt.status_width.min(width)
        } else {
            0
        };
        if col >= opt.columns
            && (col < shift.saturating_add(opt.columns)
                || last > shift.saturating_add(width.saturating_sub(gutter)))
        {
            Ok(col
                .saturating_sub(opt.match_shift.size(width, 0))
                .saturating_sub(opt.columns))
        } else {
            Ok(shift)
        }
    }

    pub fn range(&self, text: &[u8], from: usize) -> io::Result<Option<Range<usize>>> {
        if self.groups.is_empty() {
            return self.re.find_at_bytes(text, from).map_err(io::Error::other);
        }
        let mut start = from;
        while start <= text.len() {
            let Some(mut caps) = self
                .re
                .captures_at_bytes(text, start)
                .map_err(io::Error::other)?
            else {
                break;
            };
            let Some(span) = caps[0].take() else { break };
            if self.groups.iter().all(|&i| {
                caps.get(i)
                    .is_some_and(|r| r.as_ref().is_some_and(|r| !r.is_empty()))
            }) {
                return Ok(Some(span));
            }
            start = span.end.max(span.start + 1);
        }
        Ok(None)
    }

    pub fn navigate(
        &self,
        src: &mut Source,
        view: View<'_>,
        new_search: bool,
        reverse: bool,
        mut acknowledge: impl FnMut(&mut Display) -> io::Result<bool>,
    ) -> io::Result<Option<(usize, usize)>> {
        let View {
            index,
            top,
            page,
            layout,
            display,
        } = view;
        let opt = layout.opt;
        let backwards = self.backwards ^ reverse;
        let edge = if page.next.row == 0 {
            page.next.byte
        } else {
            src.next(page.next.byte, false)?
        };
        let target = page
            .offsets
            .get(opt.target(layout.height + layout.header_rows))
            .copied()
            .unwrap_or(top);
        let at = if opt.more {
            if backwards {
                top
            } else {
                page.next.byte
            }
        } else if self.begin && new_search {
            if backwards {
                src.len
            } else {
                0
            }
        } else if opt.skip_screen {
            if backwards {
                top
            } else {
                edge
            }
        } else if new_search && !opt.skip_target {
            if backwards {
                edge
            } else if opt.header > 0 && !opt.skip_lines {
                layout.header_start
            } else {
                top
            }
        } else if backwards {
            target
        } else {
            src.next(target, false)?
        };
        let mut file = if self.begin && new_search {
            if backwards {
                opt.files.len() - 1
            } else {
                0
            }
        } else {
            index
        };

        loop {
            if file == index {
                if let Some(pos) = self.find(src, at, reverse, display, opt)? {
                    return Ok(Some((file, pos)));
                }
            } else if opt.files[file] != "-" {
                let name = &opt.files[file];
                match InputFile::open(name, opt).and_then(|input| Source::new(input, opt)) {
                    Ok(mut other) => {
                        let start = if backwards { other.len } else { 0 };
                        if let Some(pos) = self.find(&mut other, start, reverse, display, opt)? {
                            return Ok(Some((file, pos)));
                        }
                    }
                    Err(e) => {
                        display.prompt(&super::open_notice(name, &e))?;
                        if !acknowledge(display)? {
                            break;
                        }
                    }
                }
            }
            if !self.across || self.wrap {
                break;
            }
            if backwards && file > 0 {
                file -= 1
            } else if !backwards && file + 1 < opt.files.len() {
                file += 1
            } else {
                break;
            }
        }

        Ok(None)
    }

    pub fn find(
        &self,
        src: &mut Source,
        mut at: usize,
        reverse: bool,
        display: &Display,
        opt: &Options,
    ) -> io::Result<Option<usize>> {
        let backwards = self.backwards ^ reverse;
        let mut wrapped = false;
        let origin = at;
        let floor = if opt.skip_lines {
            src.line(0, opt.header_start.saturating_add(opt.header))?
        } else {
            0
        };
        if !backwards {
            at = at.max(floor)
        }
        while !display.tty.stopping() {
            if if backwards {
                at <= floor
            } else {
                at >= src.len
            } {
                if !self.wrap || wrapped {
                    break;
                }
                wrapped = true;
                at = if backwards { src.len } else { floor };
                continue;
            }
            if wrapped
                && if backwards {
                    at <= origin
                } else {
                    at >= origin
                }
            {
                break;
            }
            let (start, end) = if backwards {
                (src.prev(at, false)?, at)
            } else {
                (at, src.next(at, false)?)
            };
            let text = src.text(start, end)?;
            let from = if opt.skip_columns {
                column_end(&text, opt.columns)
            } else {
                0
            };
            if self.range(&text, from)?.is_some() != self.invert {
                let mut pos = start;
                if opt.more {
                    for _ in 0..2 {
                        pos = src.prev(pos, false)?;
                    }
                }
                return Ok(Some(pos));
            }
            at = if backwards { start } else { end };
        }
        Ok(None)
    }
}
pub fn column_end(s: &[u8], mut count: usize) -> usize {
    let mut end = 0;
    for u in s.units() {
        if count == 0 {
            break;
        }
        count = count.saturating_sub(
            u.scalar()
                .map_or(1, |c| bu_locale::wcwidth(c).max(0) as usize),
        );
        end += u.width();
    }
    end
}
