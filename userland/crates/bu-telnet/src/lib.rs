//! Incremental Network Virtual Terminal (RFC 854, 855, 857, and 858).
#![forbid(unsafe_code)]
pub mod server;
const IAC: u8 = 255;
const DO: u8 = 253;
const DONT: u8 = 254;
const WILL: u8 = 251;
const WONT: u8 = 252;
#[derive(Default)]
enum State {
    #[default]
    Text,
    Command,
    Option(u8),
    Sub,
    SubCommand,
}
#[derive(Default)]
pub struct Session {
    state: State,
    local: [bool; 32],
    remote: [bool; 32],
    sub: Vec<u8>,
    cr: bool,
    pub size: Option<(u16, u16)>,
    pub term: Vec<u8>,
}
fn quote(out: &mut Vec<u8>, b: u8) {
    out.push(b);
    if b == IAC {
        out.push(b)
    }
}
fn suboption(out: &mut Vec<u8>, code: u8, bytes: &[u8]) {
    out.extend([IAC, 250, code]);
    for &b in bytes {
        quote(out, b)
    }
    out.extend([IAC, 240])
}
impl Session {
    pub fn echo(&self) -> bool {
        self.remote[1]
    }
    pub fn character_mode(&self) -> bool {
        self.echo() && self.remote[3]
    }
    fn option(&mut self, cmd: u8, code: u8, answer: &mut Vec<u8>) {
        let local = cmd == DO || cmd == DONT;
        let yes = cmd == WILL || cmd == DO;
        let (allowed, flags, on, off) = if local {
            (matches!(code, 0 | 3 | 24 | 31), &mut self.local, WILL, WONT)
        } else {
            (matches!(code, 0 | 1 | 3), &mut self.remote, DO, DONT)
        };
        if !allowed {
            if yes {
                answer.extend([IAC, off, code])
            }
            return;
        }
        let flag = &mut flags[code as usize];
        if *flag == yes {
            return;
        }
        *flag = yes;
        answer.extend([IAC, if yes { on } else { off }, code]);
        if local && yes && code == 31 {
            let (w, h) = self.size.unwrap_or((80, 24));
            let [a, b] = w.to_be_bytes();
            let [c, d] = h.to_be_bytes();
            suboption(answer, 31, &[a, b, c, d])
        }
    }
    pub fn receive(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let (mut text, mut reply) = (Vec::new(), Vec::new());
        for &b in bytes {
            self.state = match self.state {
                State::Text if b == IAC => State::Command,
                State::Text => {
                    if !self.cr || b != 0 {
                        text.push(b)
                    }
                    self.cr = b == 13 && !self.remote[0];
                    State::Text
                }
                State::Command => match b {
                    WILL | WONT | DO | DONT => State::Option(b),
                    250 => {
                        self.sub.clear();
                        State::Sub
                    }
                    _ => {
                        if b == IAC {
                            text.push(b)
                        }
                        State::Text
                    }
                },
                State::Option(cmd) => {
                    self.option(cmd, b, &mut reply);
                    State::Text
                }
                State::Sub if b == IAC => State::SubCommand,
                State::SubCommand if b == 240 => {
                    if self.local[24] && self.sub == [24, 1] {
                        let mut term = vec![0];
                        term.extend(self.term.iter().take(40).map(u8::to_ascii_uppercase));
                        suboption(&mut reply, 24, &term)
                    }
                    State::Text
                }
                State::Sub | State::SubCommand => {
                    if self.sub.len() < 3 {
                        self.sub.push(b)
                    }
                    State::Sub
                }
            };
        }
        (text, reply)
    }
    pub fn send(&self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &b in bytes {
            if !self.local[0] && matches!(b, 10 | 13) {
                out.extend([
                    13,
                    if b == 13 && self.character_mode() {
                        0
                    } else {
                        10
                    },
                ])
            } else {
                quote(&mut out, b)
            }
        }
        out
    }
}
