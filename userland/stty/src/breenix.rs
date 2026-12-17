//! Existing Breenix TCGETS encoding.
// termios(3) control flags, libbreenix TCGETS layout.
pub const PARENB: u32 = 256;
pub const CSIZE: u32 = 48;
pub const CREAD: u32 = 128;

pub const CONTROL: &[(&str, u32)] = &[
    ("parenb", PARENB),
    ("parodd", 512),
    ("cmspar", 1 << 30),
    ("cs", CSIZE),
    ("hupcl", 1024),
    ("cstopb", 64),
    ("cread", CREAD),
    ("clocal", 2048),
    ("crtscts", 1 << 31),
];
pub const INPUT: &[(&str, u32)] = &[
    ("ignbrk", 1),
    ("brkint", 2),
    ("ignpar", 4),
    ("parmrk", 8),
    ("inpck", 16),
    ("istrip", 32),
    ("inlcr", 64),
    ("igncr", 128),
    ("icrnl", 256),
    ("ixon", 1024),
    ("ixoff", 4096),
    ("iuclc", 512),
    ("ixany", 2048),
    ("imaxbel", 8192),
    ("iutf8", 16384),
];
pub const OUTPUT: &[(&str, u32)] = &[
    ("opost", 1),
    ("olcuc", 2),
    ("ocrnl", 8),
    ("onlcr", 4),
    ("onocr", 16),
    ("onlret", 32),
    ("ofill", 64),
    ("ofdel", 128),
    ("nl", 256),
    ("cr", 1536),
    ("tab", 6144),
    ("bs", 8192),
    ("vt", 16384),
    ("ff", 32768),
];
pub const LOCAL: &[(&str, u32)] = &[
    ("isig", 1),
    ("icanon", 2),
    ("iexten", 32768),
    ("echo", 8),
    ("echoe", 16),
    ("echok", 32),
    ("echonl", 64),
    ("noflsh", 128),
    ("xcase", 4),
    ("tostop", 256),
    ("echoprt", 1024),
    ("echoctl", 512),
    ("echoke", 2048),
    ("flusho", 4096),
    ("extproc", 65536),
];
// termios(3) Bxxx rates. CBAUD and CIBAUD follow libbreenix::IoctlTermios.
pub const BAUD: u32 = 0x100f;
pub const RATES: &[u32] = &[
    0, 50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 0, 57600,
    115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000, 2500000,
    3000000, 3500000, 4000000,
];

pub const TAB_BITS: [u32; 4] = [0, 0x800, 0x1000, 0x1800];
pub const DISABLED: u8 = 0;
pub const VSWTC: usize = 7;
pub const VREPRINT: usize = 12;
pub const VDISCARD: usize = 13;
