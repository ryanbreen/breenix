//! The reader's keys. They are those that the reference's help window lists.
use bu_screen::Key;

pub const KEYS: &str = "\
Keys in Info

Moving in a node
  SPC, PageDown     forward one screen, and then to the next node
  DEL, PageUp       back one screen, and then to the node before
  C-v, M-v          forward or back one screen in this node
  Down, C-n         down a line
  Up, C-p           up a line
  Right, C-f        forward a character
  Left, C-b         back a character
  M-f, M-b          forward or back a word
  C-a, C-e          start or end of the line
  b, Home, M-<      start of the node
  e, End, M->       end of the node
  M-r               middle of the window

Going to other nodes
  n, p, u           Next, Prev, and Up, as the first line names them
  ], [              next or previous node in the order of the manual
  t, <, >           top, first, and last node of the manual
  d                 the menu of manuals
  l                 back to the node before, where you left it
  g                 a node by name, such as Top or (manual)Node
  G                 through menus, by entries with commas between them
  O                 the node on how to run a program

Menus and cross references
  TAB, M-TAB        next or previous entry or reference
  RET               follow the one on this line
  1 to 9, 0         follow that entry in the menu, or the last one
  m                 follow a menu entry by name
  f, r              follow a cross reference by name

Searching
  /, s              search the manual for a regular expression
  ?                 search back
  S                 search with capitals and small letters distinct
  }, {              next or previous match
  R                 use plain text in place of regular expressions, or go back
  i                 find an entry in the index
  ,                 next entry in the index
  I                 make a menu of the entries that match

Other
  H, h              this list
  C-l               draw the screen again
  C-g               give up an answer
  q, C-x C-c        quit

In an answer, TAB completes a name.
";

pub const VI_KEYS: &str = "
With --vi-keys, these keys differ
  j, k              down or up a line
  e, C-e, C-n, RET, Down
                    move the window down a line
  y, C-y, C-p, C-k, Up
                    move the window up a line
  f, C-f, Right     forward one screen in this node
  b, C-b, Left      back one screen in this node
  d, C-d, u, C-u    forward or back half a screen
  M-b, M-e          start or end of the node
  g, G              first or last node of the manual
  C-x n, C-x u      Next and Up; p is Prev
  C-x g             a node by name
  ', l              back to the node before
  M-t, M-d          top node, and the menu of manuals
  M-1 to M-9, M-0   follow an entry in the menu
  M-m, M-f, C-x r   follow a menu entry or a cross reference by name
  M-g, C-x RET      follow the entry or reference on this line
  n, N              next or previous match
  M-n, M-/          search; M-N and M-? search back
  C-x i, C-x ,      find an entry in the index, and the next one
  M-I               make a menu of the entries that match
  I, C-x O          the node on how to run a program
  r                 draw the screen again
  Q, :q, ZZ         quit
";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    /// The cursor, down or up, and on to other nodes.
    Line(bool),
    /// The window, a line, and on to other nodes.
    Scroll(bool),
    Character(bool),
    Word(bool),
    LineStart,
    LineEnd,
    Start,
    End,
    Middle,
    /// Screens, and on to other nodes.
    Read(bool),
    /// Screens in this node.
    Screen(bool),
    Half(bool),
    Next,
    Prev,
    Up,
    Forward,
    Back,
    Top,
    First,
    Final,
    Directory,
    History,
    Link(bool),
    Select,
    Digit(usize),
    Match(bool),
    Literal,
    NextEntry,
    Help,
    Redraw,
    Abort,
    Quit,
    Ask(Question),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Question {
    Menu,
    Reference,
    Node,
    Sequence,
    Program,
    Index,
    IndexMenu,
    Search { back: bool, exact: bool },
}

/// What came before a key: ESC, C-x, or, with --vi-keys, a colon or Z.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Prefix {
    #[default]
    None,
    Meta,
    Control,
    Colon,
    Zed,
}

pub fn command(prefix: Prefix, key: &Key, vi: bool) -> Option<Command> {
    use Command::*;
    let search = |back, exact| Ask(Question::Search { back, exact });
    if prefix == Prefix::None {
        let named = match key {
            Key::Up if vi => Some(Scroll(false)),
            Key::Down | Key::Enter if vi => Some(Scroll(true)),
            Key::Left if vi => Some(Screen(false)),
            Key::Right if vi => Some(Screen(true)),
            Key::Up => Some(Line(false)),
            Key::Down => Some(Line(true)),
            Key::Left => Some(Character(false)),
            Key::Right => Some(Character(true)),
            Key::Home => Some(Start),
            Key::End => Some(End),
            Key::PageUp | Key::Backspace | Key::Delete => Some(Read(false)),
            Key::PageDown => Some(Read(true)),
            Key::Enter => Some(Select),
            Key::Modified(inner, 1) if **inner == Key::Byte(b'\t') => Some(Link(false)),
            _ => None,
        };
        if named.is_some() {
            return named;
        }
    }
    let byte = match key {
        Key::Byte(byte) => *byte,
        Key::Enter => b'\n',
        _ => return None,
    };
    let digit = |byte: u8| Digit(usize::from(byte - b'0'));
    let found = match (prefix, byte) {
        (Prefix::Colon, b'q' | b'Q') | (Prefix::Zed, b'Z') => Quit,
        (Prefix::Colon | Prefix::Zed, _) => return None,
        (Prefix::Control, 3) => Quit,
        (Prefix::Control | Prefix::Meta, 7) => Abort,
        (Prefix::Control, b'\n') if vi => Select,
        (Prefix::Control, b'n') if vi => Next,
        (Prefix::Control, b'p') if vi => Prev,
        (Prefix::Control, b'u') if vi => Up,
        (Prefix::Control, b'g') if vi => Ask(Question::Node),
        (Prefix::Control, b'i') if vi => Ask(Question::Index),
        (Prefix::Control, b',') if vi => NextEntry,
        (Prefix::Control, b'r') if vi => Ask(Question::Reference),
        (Prefix::Control, b'O' | b'I') if vi => Ask(Question::Program),
        (Prefix::Control, b'n') => Match(true),
        (Prefix::Control, b'N') => Match(false),
        (Prefix::Control, _) => return None,
        (Prefix::Meta, b'\t') => Link(false),
        (Prefix::Meta, b'<') => Start,
        (Prefix::Meta, b'>') => End,
        (Prefix::Meta, b'v') => Screen(false),
        (Prefix::Meta, b' ') if vi => Screen(true),
        (Prefix::Meta, b'b') if vi => Start,
        (Prefix::Meta, b'e') if vi => End,
        (Prefix::Meta, b'd') if vi => Directory,
        (Prefix::Meta, b't') if vi => Top,
        (Prefix::Meta, b'm') if vi => Ask(Question::Menu),
        (Prefix::Meta, b'f') if vi => Ask(Question::Reference),
        (Prefix::Meta, b'I') if vi => Ask(Question::IndexMenu),
        (Prefix::Meta, b'g') if vi => Select,
        (Prefix::Meta, b'h') if vi => Help,
        (Prefix::Meta, b'n' | b'/') if vi => search(false, false),
        (Prefix::Meta, b'N' | b'?') if vi => search(true, false),
        (Prefix::Meta, b'0'..=b'9') if vi => digit(byte),
        (Prefix::Meta, b'f') if !vi => Word(true),
        (Prefix::Meta, b'b') => Word(false),
        (Prefix::Meta, b'r') if !vi => Middle,
        (Prefix::Meta, _) => return None,
        (_, b'j') if vi => Line(true),
        (_, b'k') if vi => Line(false),
        (_, b'e' | 5 | 14 | b'\n') if vi => Scroll(true),
        (_, b'y' | 25 | 11 | 16) if vi => Scroll(false),
        (_, b'f' | b'F' | 6) if vi => Screen(true),
        (_, b'b' | 2) if vi => Screen(false),
        (_, b'd' | 4) if vi => Half(true),
        (_, b'u' | 21) if vi => Half(false),
        (_, b'g') if vi => First,
        (_, b'G') if vi => Final,
        (_, b'n') if vi => Match(true),
        (_, b'N') if vi => Match(false),
        (_, b'\'') if vi => History,
        (_, b'I') if vi => Ask(Question::Program),
        (_, b'r' | 18) if vi => Redraw,
        (_, b'Q') if vi => Quit,
        (_, 7) if vi => return None,
        // A digit starts a count there, which is not supported.
        (_, b'0'..=b'9') if vi => return None,
        (_, b' ') => Read(true),
        (_, 8) => Read(false),
        (_, 22) => Screen(true),
        (_, 14) => Line(true),
        (_, 16) => Line(false),
        (_, 6) => Character(true),
        (_, 2) => Character(false),
        (_, 1) => LineStart,
        (_, 5) => LineEnd,
        (_, b'b') => Start,
        (_, b'e') => End,
        (_, b'n') => Next,
        (_, b'p') => Prev,
        (_, b'u') => Up,
        (_, b']') => Forward,
        (_, b'[') => Back,
        (_, b't') => Top,
        (_, b'<') => First,
        (_, b'>') => Final,
        (_, b'd') => Directory,
        (_, b'l') => History,
        (_, b'\t') => Link(true),
        (_, b'\n') => Select,
        (_, b'0'..=b'9') => digit(byte),
        (_, b'm') => Ask(Question::Menu),
        (_, b'f' | b'r') => Ask(Question::Reference),
        (_, b'g') => Ask(Question::Node),
        (_, b'G') => Ask(Question::Sequence),
        (_, b'O') => Ask(Question::Program),
        (_, b'i') => Ask(Question::Index),
        (_, b'I') => Ask(Question::IndexMenu),
        (_, b',') => NextEntry,
        (_, b'/' | b's') => search(false, false),
        (_, b'?') => search(true, false),
        (_, b'S') => search(false, true),
        (_, b'}') => Match(true),
        (_, b'{') => Match(false),
        (_, b'R') => Literal,
        (_, b'H' | b'h') => Help,
        (_, 12) => Redraw,
        (_, 7) => Abort,
        (_, b'q') => Quit,
        _ => return None,
    };
    Some(found)
}

pub fn unknown(prefix: Prefix, key: &Key) -> String {
    let before = match prefix {
        Prefix::None => "",
        Prefix::Meta => "M-",
        Prefix::Control => "C-x ",
        Prefix::Colon => ":",
        Prefix::Zed => "Z",
    };
    let name = match key {
        Key::Byte(b @ 0..=0x1f) => format!("C-{}", (b ^ 0x40).to_ascii_lowercase() as char),
        Key::Byte(b) if b.is_ascii() => (*b as char).to_string(),
        Key::Enter => "RET".into(),
        Key::Escape => "ESC".into(),
        _ => "that key".into(),
    };
    format!("Unknown command ({before}{name})")
}
