//! Server negotiation for a cooked pseudoterminal. RFCs 854, 855, 857, 858,
//! 1073 (NAWS), 1079 (speed), 1091 (type), and 1572 (NEW-ENVIRON).
use super::{quote, suboption, State, DO, DONT, IAC, WILL, WONT};
const ECHO: u8 = 1;
const SGA: u8 = 3;
const TYPE: u8 = 24;
const NAWS: u8 = 31;
const SPEED: u8 = 32;
const ENV: u8 = 39;
const SUB_LIMIT: usize = 512;

#[derive(Default)]
struct Options {
    requested: u64,
    enabled: u64,
}
impl Options {
    fn request(&mut self, code: u8) {
        self.requested |= 1 << code;
    }
    fn on(&self, code: u8) -> bool {
        self.enabled & (1 << code) != 0
    }
    fn change(
        &mut self,
        code: u8,
        yes: bool,
        positive: u8,
        negative: u8,
        out: &mut Vec<u8>,
    ) -> bool {
        let mask = 1 << code;
        let pending = self.requested & mask != 0;
        self.requested &= !mask;
        if self.on(code) == yes {
            return false;
        }
        self.enabled ^= mask;
        // An acknowledgment is not another request.
        if !pending {
            out.extend([IAC, if yes { positive } else { negative }, code]);
        }
        yes
    }
}

#[derive(Default)]
pub struct Server {
    state: State,
    local: Options,
    remote: Options,
    awaiting: u64,
    cr_in: bool,
    cr_out: bool,
    sub: Vec<u8>,
    pub size: Option<(u16, u16)>,
    pub speed: Option<(u32, u32)>,
    pub term: Vec<u8>,
    pub debug: bool,
}
impl Server {
    pub fn hello(&mut self) -> Vec<u8> {
        let mut out = vec![];
        for code in [ECHO, SGA] {
            self.local.request(code);
            out.extend([IAC, WILL, code]);
        }
        for code in [TYPE, NAWS, SPEED, ENV] {
            self.remote.request(code);
            out.extend([IAC, DO, code]);
        }
        out
    }
    pub fn negotiating(&self) -> bool {
        self.remote.requested | self.awaiting != 0
    }

    fn option(&mut self, cmd: u8, code: u8, out: &mut Vec<u8>) {
        if self.debug {
            out.extend_from_slice(format!("IAC {cmd} {code}\r\n").as_bytes());
        }
        match cmd {
            DO | DONT if matches!(code, 0 | ECHO | SGA) => {
                self.local.change(code, cmd == DO, WILL, WONT, out);
            }
            WILL | WONT if matches!(code, 0 | SGA | TYPE | NAWS | SPEED | ENV) => {
                if cmd == WONT {
                    self.awaiting &= !(1 << code);
                }
                if self.remote.change(code, cmd == WILL, DO, DONT, out)
                    && matches!(code, TYPE | SPEED | ENV)
                {
                    self.awaiting |= 1 << code;
                    // SEND only the terminal setting. Never import credentials,
                    // executable paths, or arbitrary environment variables.
                    let send: &[u8] = if code == ENV { b"\x01\x03TERM" } else { &[1] };
                    suboption(out, code, send);
                }
            }
            WILL => out.extend([IAC, DONT, code]),
            DO => out.extend([IAC, WONT, code]),
            _ => {}
        }
    }

    fn subnegotiation(&mut self) {
        let Some((&code, data)) = self.sub.split_first() else {
            return;
        };
        if code >= 64 || !self.remote.on(code) || self.sub.len() > SUB_LIMIT {
            return;
        }
        if code != NAWS && self.awaiting & (1 << code) == 0 {
            return;
        }
        self.awaiting &= !(1 << code);
        match (code, data) {
            (NAWS, &[a, b, c, d]) => {
                self.size = Some((u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])));
            }
            (SPEED, [0, speeds @ ..]) => {
                self.speed = std::str::from_utf8(speeds)
                    .ok()
                    .and_then(|s| s.split_once(','))
                    .and_then(|(tx, rx)| Some((tx.parse().ok()?, rx.parse().ok()?)));
            }
            _ => {
                let value = match (code, data) {
                    (TYPE, [0, name @ ..]) => name,
                    (ENV, _) if self.term.is_empty() => {
                        let Some(name) = data.strip_prefix(b"\0\x03TERM\x01") else {
                            return;
                        };
                        name
                    }
                    _ => return,
                };
                if (1..=40).contains(&value.len())
                    && value
                        .iter()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_+.".contains(b))
                    && value[0].is_ascii_alphanumeric()
                {
                    self.term = value.to_ascii_lowercase();
                }
            }
        }
    }

    pub fn receive(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let (mut input, mut out) = (Vec::new(), Vec::new());
        for &b in bytes {
            self.state = match self.state {
                State::Text if b == IAC => State::Command,
                State::Text => {
                    // The terminal's ICRNL supplies the newline.
                    if !(self.cr_in && matches!(b, 0 | 10)) {
                        input.push(b);
                    }
                    self.cr_in = b == 13 && !self.remote.on(0);
                    State::Text
                }
                State::Command => match b {
                    DO | DONT | WILL | WONT => State::Option(b),
                    250 => {
                        self.sub.clear();
                        State::Sub
                    }
                    _ => {
                        match b {
                            IAC => {
                                self.cr_in = false;
                                input.push(IAC);
                            }
                            243 | 244 => input.push(3), // Break or interrupt
                            246 => out.extend_from_slice(b"\r\n[Yes]\r\n"),
                            247 => input.push(127),
                            248 => input.push(21),
                            _ => {}
                        }
                        State::Text
                    }
                },
                State::Option(cmd) => {
                    self.option(cmd, b, &mut out);
                    State::Text
                }
                State::Sub if b == IAC => State::SubCommand,
                State::SubCommand if b == 240 => {
                    self.subnegotiation();
                    State::Text
                }
                State::Sub | State::SubCommand => {
                    // One byte over the limit marks a discarded suboption.
                    if self.sub.len() <= SUB_LIMIT {
                        self.sub.push(b);
                    }
                    State::Sub
                }
            };
        }
        (input, out)
    }

    pub fn send(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &b in bytes {
            let after_cr = std::mem::take(&mut self.cr_out);
            if after_cr && b != 10 {
                out.push(0);
            }
            if !self.local.on(0) {
                if b == 10 && !after_cr {
                    out.push(13);
                }
                self.cr_out = b == 13;
            }
            quote(&mut out, b);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_type_and_naws_split_at_every_byte() {
        let mut server = Server::default();
        let mut response = Vec::new();
        for &b in b"\xff\xfb\x18\xff\xfb\x18\xff\xfa\x18\0VT100\xff\xf0\xff\xfb\x1f\xff\xfa\x1f\0\xff\xff\0\x19\xff\xf0" {
            let (data, reply) = server.receive(&[b]);
            assert!(data.is_empty());
            response.extend(reply);
        }
        assert_eq!(
            response,
            b"\xff\xfd\x18\xff\xfa\x18\x01\xff\xf0\xff\xfd\x1f"
        );
        assert_eq!(server.size, Some((255, 25)));
        assert_eq!(server.term, b"vt100");
    }

    #[test]
    fn negotiation_requests_only_term_and_bounds_suboptions() {
        let mut server = Server::default();
        assert!(server
            .hello()
            .starts_with(&[IAC, WILL, ECHO, IAC, WILL, SGA]));
        let (_, reply) = server.receive(b"\xff\xfc\x18\xff\xfc\x1f\xff\xfb\x20\xff\xfb\x27");
        assert_eq!(
            reply,
            b"\xff\xfa\x20\x01\xff\xf0\xff\xfa\x27\x01\x03TERM\xff\xf0"
        );
        assert!(server.negotiating());
        server.receive(b"\xff\xfa\x20\0\x31\x32\x30\x30,9600\xff\xf0");
        assert_eq!(server.speed, Some((1200, 9600)));
        server.receive(b"\xff\xfa\x27\0\x03TERM\x01vt100\x03PATH\x01/tmp\xff\xf0");
        assert!(server.term.is_empty());
        assert!(!server.negotiating());
        server.receive(b"\xff\xfb\x18\xff\xfa\x18\0");
        server.receive(&[b'x'; 4096]);
        assert!(server.sub.len() <= SUB_LIMIT + 1);
        assert_eq!(server.receive(b"\xff\xf0ok").0, b"ok");
        assert!(server.term.is_empty());
    }

    #[test]
    fn cooked_input_and_escaped_output() {
        let mut server = Server::default();
        assert_eq!(server.receive(b"a\r").0, b"a\r");
        assert_eq!(server.receive(b"\nb\r\0\xff\xff").0, b"b\r\xff");
        assert_eq!(server.send(b"a\r\n\xffb\r."), b"a\r\n\xff\xffb\r\0.");
    }
}
