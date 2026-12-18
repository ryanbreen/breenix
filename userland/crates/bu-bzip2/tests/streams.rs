use bu_bzip2::{decode, encode, DecodeError, Meter};

const INPUT: &[u8] = include_bytes!("../../../bzip2/suite/inputs/level-1.in");

#[test]
fn lookahead_across_short_reads() {
    use std::io::Read;

    struct SingleByte<'a>(&'a [u8]);
    impl Read for SingleByte<'_> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let n = out.len().min(1);
            self.0.read(&mut out[..n])
        }
    }
    let members = include_bytes!("../../../bzip2/suite/inputs/members.in");
    let mut expected = Vec::new();
    let mut meter = Meter::default();
    assert!(!decode(SingleByte(members), &mut expected, &mut meter).unwrap());
    let mut exact = Meter::limited(meter.steps);
    let mut actual = Vec::new();
    assert!(!decode(&members[..], &mut actual, &mut exact).unwrap());
    assert_eq!(actual, expected);
    assert_eq!(exact.steps, meter.steps);
    assert!(matches!(
        decode(
            &members[..members.len() - 1],
            std::io::sink(),
            &mut Meter::default()
        ),
        Err(DecodeError::Truncated)
    ));
}

#[test]
fn multiblock_and_size() {
    // bcapture --linux bzip2 1.0.8-6, same input at each level (suite README).
    for (level, reference) in [(1, 64618), (6, 61447), (9, 61447)] {
        let mut stream = Vec::new();
        encode(INPUT, &mut stream, level).unwrap();
        assert_eq!(&stream[..4], &[b'B', b'Z', b'h', b'0' + level]);
        assert!(
            stream.len() * 100 <= reference * 101,
            "level {level}: {} bytes vs {reference}",
            stream.len()
        );
        let mut output = Vec::new();
        decode(&stream[..], &mut output, &mut Meter::default()).unwrap();
        assert_eq!(output, INPUT);
    }
}

#[test]
fn rejects_crc_and_exhausted_budget() {
    let mut stream = include_bytes!("../../../bzip2/suite/inputs/edge.in").to_vec();
    let mut sink = std::io::sink();
    assert!(matches!(
        decode(&stream[..], &mut sink, &mut Meter::limited(100)),
        Err(DecodeError::Limit)
    ));
    // Last byte may contain padding. This bit is within the combined CRC.
    let last = stream.len() - 2;
    stream[last] ^= 1;
    assert!(matches!(
        decode(&stream[..], &mut sink, &mut Meter::default()),
        Err(DecodeError::Corrupt)
    ));
}

#[test]
fn bounded_runs_and_periodic_blocks() {
    let mut data = vec![0xa5; 255 * 20001];
    data.extend(b"abca".repeat(26000));
    let mut stream = Vec::new();
    encode(&data[..], &mut stream, 1).unwrap();
    let mut out = Vec::new();
    decode(&stream[..], &mut out, &mut Meter::default()).unwrap();
    assert_eq!(out, data);
}
