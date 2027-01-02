//! What a stream from a stranger may not do: read outside a texture, or pass a limit of the contract.
#![cfg(feature = "alloc")]
use gpu_abi::{
    draw::{self, Instance},
    format, limits, pipeline as p,
    stream::{self, encode, error, Plan, Refusal, Resolver, SourceInfo, TargetInfo},
};

const TARGET: u64 = 1;
const OTHER: u64 = 2;
/// 10 by 6 pixels.
const COLORED: u64 = 3;
const SINGLE: u64 = 4;
/// As large as a texture can be.
const LARGE: u64 = 5;
/// Buffers of 1 MiB, from here on.
const BUFFERS: u64 = 100;

#[derive(Default)]
struct Names {
    /// What every buffer holds.
    table: Vec<u32>,
}
impl Resolver for Names {
    fn target(&self, handle: u64) -> Option<TargetInfo> {
        let (width, height) = (limits::SIDE, limits::SIDE);
        matches!(handle, TARGET | OTHER).then_some(TargetInfo { width, height, invalid: false, format: format::B8G8R8A8 })
    }
    fn source(&self, handle: u64) -> Option<SourceInfo> {
        let (width, height, format) = match handle {
            COLORED => (10, 6, format::B8G8R8A8),
            SINGLE => (10, 6, format::R8),
            LARGE | TARGET | OTHER => (limits::SIDE, limits::SIDE, format::B8G8R8A8),
            _ => return None,
        };
        Some(SourceInfo { width, height, format, invalid: false })
    }
    fn buffer_size(&self, handle: u64) -> Option<u64> {
        (handle >= BUFFERS).then_some(1 << 20)
    }
    fn buffer_rect(&self, _: u64, _: u64) -> [i32; 4] {
        [1, 1, 2, 2]
    }
    fn buffer_word(&self, _: u64, offset: u64) -> u32 {
        self.table.get(offset as usize / 4).copied().unwrap_or(0)
    }
}

fn check(words: &[u32]) -> Result<Plan, Refusal> {
    stream::validate(words, &Names::default())
}
fn after_begin(f: impl FnOnce(&mut Vec<u32>)) -> Result<Plan, u32> {
    let mut words = Vec::new();
    encode::begin(&mut words, TARGET);
    f(&mut words);
    check(&words).map_err(|refusal| refusal.error)
}
fn one(words: &mut Vec<u32>, pipe: u32, texture: u64, rect: [i32; 4], params: &[i32]) {
    let mut all = [0; 16];
    for (to, from) in all.iter_mut().zip(params) {
        *to = *from as u32;
    }
    draw::encode(words, pipe, 0, texture, 0, 0, &[Instance { rect, params: all }]);
}

/// For every pipeline that reads a texture: all of it is taken, and a texel more on each side is refused.
#[test]
fn a_source_rectangle_stays_inside_its_texture() {
    // The parameters that read the source rectangle x, y, w, h into the pixels from (20, 30) on.
    type Params = fn([i32; 4]) -> Vec<i32>;
    let cases: [(u32, u64, i32, Params); 9] = [
        (p::COPY, COLORED, 1, |[x, y, _, _]| vec![x - 20, y - 30]),
        (p::COPY_SCALED, COLORED, 3, |[x, y, _, _]| vec![20, 30, x, y, 3]),
        // An origin that lies four squares to the right of and below the first.
        (p::COPY_SCALED, COLORED, 3, |[x, y, _, _]| vec![32, 42, x + 4, y + 4, 3]),
        (p::NEAREST_SCALED, COLORED, 2, |[x, y, w, h]| vec![20, 30, 2 * w, 2 * h, x, y, w, h]),
        (p::BOX_FILTER, COLORED, 1, |[x, y, w, h]| vec![20, 30, w, h, x, y, w, h]),
        (p::OVER, COLORED, 1, |[x, y, _, _]| vec![25, 37, x + 5, y + 7]),
        (p::OVER_STRAIGHT, COLORED, 1, |[x, y, _, _]| vec![20, 30, x, y]),
        (p::COVERAGE, SINGLE, 1, |[x, y, _, _]| vec![20, 30, x, y, 0]),
        (p::BITMAP_TEXT, SINGLE, 1, |[x, y, w, h]| vec![20, 30, x, y, w, h, 1, 1]),
    ];
    let outside = [[-1, 0, 10, 6], [0, -1, 10, 6], [0, 0, 11, 6], [0, 0, 10, 7], [1, 0, 10, 6], [0, 1, 10, 6], [10, 0, 1, 1],
        [0, 6, 1, 1], [i32::MAX - 20, 0, 1, 1], [0, i32::MIN + 60, 1, 1]];
    let far = limits::SIDE as i32;
    for (i, (pipe, texture, scale, params)) in cases.into_iter().enumerate() {
        let draw = |source: [i32; 4]| after_begin(|words| {
            one(words, pipe, texture, [20, 30, 20 + source[2] * scale, 30 + source[3] * scale], &params(source))
        });
        for source in [[0, 0, 10, 6], [3, 2, 7, 4], [9, 5, 1, 1]] {
            assert_eq!(draw(source).map(|plan| plan.drawn), Ok(1), "case {i}, {source:?}");
        }
        for source in outside {
            assert_eq!(draw(source), Err(error::SOURCE_RECT), "case {i}, {source:?}");
        }
        // Also where the target would have cut the texels away, so that a stream is good or bad by itself.
        let beyond = after_begin(|words| {
            let params: Vec<i32> = params([0, 0, 11, 6]);
            one(words, pipe, texture, [20, 30, 20 + 11 * scale, 30 + 6 * scale], &params);
        });
        assert_eq!(beyond, Err(error::SOURCE_RECT));
    }
    for size in [i32::MIN, -1, 11, i32::MAX] {
        for source in [[0, 0, size, 6], [0, 0, 10, size]] {
            let params = [20, 30, 1, 1, source[0], source[1], source[2], source[3]];
            for pipe in [p::NEAREST_SCALED, p::BOX_FILTER] {
                assert_eq!(after_begin(|words| one(words, pipe, COLORED, [20, 30, 21, 31], &params)), Err(error::SOURCE_RECT), "{source:?}");
            }
        }
    }
    // A row of bits is one texel, and there are as many as rows.
    let bits = |x, y, rows| after_begin(|words| one(words, p::BITMAP_TEXT, SINGLE, [0, 0, 8, 8], &[0, 0, x, y, 8, rows, 1, 0]));
    assert!(bits(9, 0, 6).is_ok());
    assert_eq!(bits(10, 0, 6), Err(error::SOURCE_RECT));
    assert_eq!(bits(0, 1, 6), Err(error::SOURCE_RECT));
    assert_eq!(bits(0, 0, 7), Err(error::SOURCE_RECT));

    let sampled = |rect: [i32; 6]| after_begin(|words| encode::draw_sampled(words, p::COPY, COLORED, &[rect]));
    assert!(sampled([far - 5, 3, far + 5, 9, 0, 0]).is_ok());
    for rect in [[0, 0, 10, 6, 1, 0], [0, 0, 10, 6, 0, 1], [0, 0, 1, 1, -1, 0], [0, 0, 1, 1, 0, -1], [0, 0, 11, 6, 0, 0],
        [far - 5, 0, far + 6, 6, 0, 0], [i32::MIN, i32::MIN, i32::MAX, i32::MAX, 0, 0], [0, 0, 1, 1, i32::MAX, 0]] {
        assert_eq!(sampled(rect), Err(error::SOURCE_RECT), "{rect:?}");
    }
    let copied = |rect: [u32; 4]| after_begin(|words| encode::copy(words, COLORED, rect, TARGET, [limits::SIDE - 1, 0]));
    assert!(copied([0, 0, 10, 6]).is_ok());
    for rect in [[1, 0, 10, 6], [0, 1, 10, 6], [0, 0, 11, 6], [10, 0, 1, 1], [u32::MAX, 0, 1, 1], [1, 0, u32::MAX, 1], [0, u32::MAX, 1, u32::MAX]] {
        assert_eq!(copied(rect), Err(error::SOURCE_RECT), "{rect:?}");
    }
    // No pixel, and so no texel.
    assert!(copied([90, 90, 0, 5]).is_ok());
    assert!(after_begin(|words| one(words, p::OVER, COLORED, [5, 5, 5, 9], &[0, 0, 90, 90])).is_ok());
}

/// A stream at a limit is taken, and one command or instance more is refused.
#[test]
fn every_limit_holds_at_its_number() {
    let at = |good: &dyn Fn(&mut Vec<u32>), more: &dyn Fn(&mut Vec<u32>), error: u32| {
        let mut words = Vec::new();
        encode::begin(&mut words, TARGET);
        good(&mut words);
        let plan = check(&words).unwrap_or_else(|r| panic!("{r:?} at the limit of error {error}"));
        more(&mut words);
        assert_eq!(check(&words).expect_err("past the limit").error, error);
        plan
    };
    let empty = |count: usize| move |words: &mut Vec<u32>| encode::draw(words, p::SOLID, 0, &vec![[0; 4]; count]);
    let dot = |words: &mut Vec<u32>| encode::draw(words, p::SOLID, 0, &[[0, 0, 1, 1]]);

    let plan = at(&|words| (0..limits::DRAWS).for_each(|_| empty(0)(words)), &dot, error::DRAW_LIMIT);
    assert_eq!(plan.draws, limits::DRAWS);

    let plan = at(&empty(limits::INSTANCES as usize), &dot, error::INSTANCE_LIMIT);
    assert_eq!(plan.instances, limits::INSTANCES);
    at(&empty(limits::INSTANCES as usize), &|words| encode::draw_sampled(words, p::COPY, COLORED, &[[0, 0, 1, 1, 0, 0]]), error::INSTANCE_LIMIT);
    at(&empty(limits::INSTANCES as usize), &|words| encode::draw_buffer(words, p::SOLID, 0, BUFFERS, 0, 1), error::INSTANCE_LIMIT);
    at(&empty(limits::INSTANCES as usize), &|words| one(words, p::CIRCLE_FILL, 0, [0, 0, 1, 1], &[0, 0, 5]), error::INSTANCE_LIMIT);
    at(&empty(limits::INSTANCES as usize), &|words| encode::clear(words, 0), error::INSTANCE_LIMIT);
    at(&empty(limits::INSTANCES as usize), &|words| encode::copy(words, COLORED, [0, 0, 1, 1], TARGET, [0, 0]), error::INSTANCE_LIMIT);

    let buffers = |count: u64| move |words: &mut Vec<u32>| (0..count).for_each(|i| encode::draw_buffer(words, p::SOLID, 0, BUFFERS + i, 0, 1));
    let plan = at(&buffers(limits::BUFFERS as u64), &|words| encode::draw_buffer(words, p::SOLID, 0, BUFFERS + 64, 0, 1), error::BUFFER_LIMIT);
    assert_eq!(plan.buffer_bytes, limits::BUFFER_BYTES, "64 buffers of 1 MiB are also the most bytes");

    // All of the work: seven whole targets, and pixels for what the commands leave of it.
    let side = limits::SIDE as i32;
    let fill = |words: &mut Vec<u32>| {
        let rest = limits::WORK - 7 * (side as u64).pow(2) - limits::PASS - 2 * limits::COMMAND - 9 * limits::INSTANCE;
        let (rows, last) = ((rest / side as u64) as i32, (rest % side as u64) as i32);
        let mut all = vec![[0, 0, side, side]; 7];
        all.extend([[0, 0, side, rows], [0, 0, last, 1]]);
        encode::draw(words, p::SOLID, 0, &all);
    };
    let plan = at(&fill, &|words| words.extend([8, 6, 0, 0, 1, 1]), error::WORK_LIMIT);
    assert_eq!(plan.work(), limits::WORK);
}

/// A stream has at most 80 MiB, whatever is in it.
#[test]
fn a_stream_has_a_length() {
    let length = (limits::STREAM_BYTES / 4) as usize;
    let instances = (length - 4 - draw::HEADER) / 6 / 16384;
    // One draw as long as that would have too many instances, so the words are of a command that is refused for it.
    let mut words = vec![0; length];
    words[..4].copy_from_slice(&[1, 4, TARGET as u32, 0]);
    words[4..9].copy_from_slice(&[3, length as u32 - 4, p::SOLID, 0, (length as u32 - 9) / 4]);
    assert!(instances > 0 && (length - 9) % 4 != 0);
    assert_eq!(check(&words), Err(Refusal { index: 1, error: error::BAD_LENGTH }), "it was read");
    words.push(0);
    assert_eq!(check(&words), Err(Refusal { index: 0, error: error::STREAM_LENGTH }));
    assert_eq!(check(&[]), Err(Refusal { index: 0, error: error::STREAM_LENGTH }));
}

/// Every command, each change of target, and each copy has its price.
#[test]
fn what_is_not_a_pixel_costs_too() {
    let overhead = |f: &dyn Fn(&mut Vec<u32>)| after_begin(f).map(|plan| plan.overhead - limits::COMMAND);
    let (command, instance, pass) = (limits::COMMAND, limits::INSTANCE, limits::PASS);
    let dot = |words: &mut Vec<u32>, target: u64| {
        encode::begin(words, target);
        encode::draw(words, p::SOLID, 0, &[[0, 0, 1, 1]]);
    };
    assert_eq!(overhead(&|_| ()), Ok(0));
    assert_eq!(overhead(&|words| encode::begin(words, OTHER)), Ok(command), "nothing is drawn there");
    assert_eq!(overhead(&|words| encode::draw(words, p::SOLID, 0, &[[5, 5, 5, 5]; 3])), Ok(command + 3 * instance));
    assert_eq!(overhead(&|words| [TARGET, TARGET].map(|t| dot(words, t)).into_iter().collect()), Ok(4 * command + 2 * instance + pass));
    assert_eq!(overhead(&|words| [TARGET, OTHER, TARGET].map(|t| dot(words, t)).into_iter().collect()), Ok(6 * command + 3 * instance + 3 * pass));
    assert_eq!(overhead(&|words| { dot(words, TARGET); encode::clear(words, 0); dot(words, TARGET) }), Ok(5 * command + 3 * instance + 2 * pass));
    assert_eq!(overhead(&|words| { dot(words, TARGET); encode::copy(words, COLORED, [0, 0, 1, 1], OTHER, [0, 0]); dot(words, TARGET) }),
        Ok(5 * command + 3 * instance + 3 * pass));

    // The most changes of target that a stream can have, and the most commands that do nothing.
    let most = |part: &dyn Fn(&mut Vec<u32>, u64)| {
        let mut words = Vec::new();
        (0..1 << 20).for_each(|i| part(&mut words, i));
        let refusal = check(&words).expect_err("more than there is");
        assert_eq!(refusal.error, error::WORK_LIMIT);
        refusal.index
    };
    assert_eq!(most(&|words, i| dot(words, TARGET + i % 2)) / 2, 4031);
    assert_eq!(most(&|words, _| encode::copy(words, COLORED, [0, 0, 1, 1], TARGET, [0, 0])), 4062);
    assert_eq!(most(&|words, i| encode::begin(words, TARGET + i % 2)), 1 << 19);
}

/// One pixel has a limit of its own, because a device gives up on a pixel that takes it too long.
#[test]
fn a_pixel_has_a_limit() {
    // 512 by 511 texels for a pixel, and then a column more.
    let filter = |width: i32| after_begin(|words| one(words, p::BOX_FILTER, LARGE, [0, 0, 1, 1], &[0, 0, 1, 1, 0, 0, width, 512]));
    assert!(filter(511).is_ok());
    assert_eq!(filter(512), Err(error::WORK_LIMIT), "the pixel itself counts too");

    // A glyph of one pixel with `crossings` on its first sub-row.
    let spans = |crossings: u32| {
        let mut table = vec![crossings; 9];
        table[0] = 0;
        (0..crossings).for_each(|i| table.extend([1f32.to_bits(), if i % 2 == 0 { 1 } else { u32::MAX }]));
        let bytes = 4 * table.len() as u32;
        let mut words = Vec::new();
        encode::begin(&mut words, TARGET);
        let mut params = [0; 16];
        params[2..4].copy_from_slice(&[1, 1]);
        draw::encode(&mut words, p::COVERAGE_SPANS, 0, 0, BUFFERS, bytes, &[Instance { rect: [0, 0, 1, 1], params }]);
        stream::validate(&words[..], &Names { table }).map_err(|refusal| refusal.error)
    };
    let most = (limits::PIXEL / draw::steps(p::COVERAGE_SPANS).unwrap()) as u32 - 1;
    assert!(spans(most).is_ok());
    assert_eq!(spans(most + 1), Err(error::WORK_LIMIT));
}
