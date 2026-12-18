use super::{fixture::decode_hex, Fields, Json};

#[derive(Debug)]
pub struct Prompt {
    pub row: usize,
    pub text: String,
    pub cursor_col: usize,
}

#[derive(Debug)]
pub enum Step {
    Wait {
        row: usize,
        col: Option<usize>,
        text: String,
        prompt: Option<Prompt>,
    },
    Send(Vec<u8>),
    Resize {
        rows: u16,
        cols: u16,
    },
    Signal(i32),
    Stopped,
    Screen {
        colors: bool,
    },
    Exit {
        terminal_only: bool,
        /// Record the PTY's output bytes in place of the final screen.
        output: bool,
        stdout_closed: bool,
        expect_signal: Option<i32>,
    },
}

pub struct Script {
    pub steps: Vec<Step>,
    pub json: String,
}

fn dimension(fields: &mut Fields, name: &str) -> Result<u16, String> {
    match fields.integer(name)? {
        Some(n @ 1..=512) => Ok(n as u16),
        _ => Err(format!("{name} must be in 1..=512")),
    }
}

fn parse_prompt(value: Json) -> Result<Prompt, String> {
    let mut fields = Fields::new(value)?;
    let prompt = Prompt {
        row: usize::from(dimension(&mut fields, "row")? - 1),
        text: fields.required_string("text")?,
        cursor_col: usize::from(dimension(&mut fields, "cursor_col")? - 1),
    };
    fields.finish()?;
    Ok(prompt)
}

impl Script {
    pub fn parse(value: Json) -> Result<Self, String> {
        let json = value.to_string();
        let Json::Array(items) = value else {
            return Err("steps must be an array".into());
        };
        let mut steps = Vec::new();
        for item in items {
            if matches!(steps.last(), Some(Step::Exit { .. })) {
                return Err("exit must be last".into());
            }
            let mut f = Fields::new(item)?;
            let step = if let Some(text) = f.string("wait")? {
                if text.is_empty() {
                    return Err("empty terminal wait".into());
                }
                Step::Wait {
                    row: usize::from(dimension(&mut f, "row")? - 1),
                    col: if f.boolean("any_col")? {
                        None
                    } else {
                        Some(usize::from(dimension(&mut f, "col")? - 1))
                    },
                    text,
                    prompt: f.0.remove("prompt").map(parse_prompt).transpose()?,
                }
            } else if let Some(keys) = f.0.remove("send") {
                Step::Send(match keys {
                    Json::String(s) => s.into_bytes(),
                    value => {
                        let mut bytes = Fields::new(value)?;
                        let data = decode_hex(&bytes.required_string("hex")?)?;
                        bytes.finish()?;
                        data
                    }
                })
            } else if f.boolean("resize")? {
                Step::Resize {
                    rows: dimension(&mut f, "rows")?,
                    cols: dimension(&mut f, "cols")?,
                }
            } else if let Some(n) = f.integer("signal")? {
                if !(1..=64).contains(&n) {
                    return Err("invalid signal".into());
                }
                Step::Signal(n as i32)
            } else if f.boolean("stopped")? {
                Step::Stopped
            } else if f.boolean("screen")? {
                Step::Screen {
                    colors: f.boolean("colors")?,
                }
            } else if f.boolean("exit")? {
                Step::Exit {
                    terminal_only: f.boolean("terminal_only")?,
                    output: f.boolean("output")?,
                    stdout_closed: f.boolean("stdout_closed")?,
                    expect_signal: match f.integer("expect_signal")? {
                        Some(n @ 1..=64) => Some(n as i32),
                        Some(_) => return Err("invalid exit signal".into()),
                        None => None,
                    },
                }
            } else {
                return Err("unknown terminal step".into());
            };
            f.finish()?;
            steps.push(step);
        }
        if !matches!(steps.last(), Some(Step::Exit { .. })) {
            return Err("steps must end with exit".into());
        }
        Ok(Self { steps, json })
    }
}
