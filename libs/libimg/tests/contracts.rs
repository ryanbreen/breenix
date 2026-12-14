use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
thread_local! { static REFUSE_SIZE: Cell<usize> = const { Cell::new(usize::MAX) }; }
// This thread's reallocations, and its allocations of at least `LARGE_FROM` bytes.
thread_local! { static REALLOCS: Cell<usize> = const { Cell::new(0) }; }
thread_local! { static LARGE: Cell<[usize; 2]> = const { Cell::new([0; 2]) }; }
const LARGE_FROM: usize = 1 << 20;
struct FailingAllocator;
unsafe impl GlobalAlloc for FailingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_large(layout.size());
        if refuse(layout.size()) { std::ptr::null_mut() } else { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count_large(layout.size());
        if refuse(layout.size()) { std::ptr::null_mut() } else { System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = REALLOCS.try_with(|count| count.set(count.get() + 1));
        count_large(size);
        if refuse(size) { std::ptr::null_mut() } else { System.realloc(ptr, layout, size) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) { System.dealloc(ptr, layout); }
}
fn count_large(size: usize) {
    let _ = LARGE.try_with(|large| {
        let [count, most] = large.get();
        if size >= LARGE_FROM { large.set([count + 1, most.max(size)]); }
    });
}
fn refuse(size: usize) -> bool {
    REFUSE_SIZE.try_with(|wanted| {
        if wanted.get() != size { return false; }
        wanted.set(usize::MAX);
        true
    }).unwrap_or(false)
}
#[global_allocator]
static ALLOCATOR: FailingAllocator = FailingAllocator;
mod checks;
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn run(prefix: &str) {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut failures = Vec::new();
    for &(name, run) in checks::CHECKS {
        let _ = checks::take_judged_images();
        if name.starts_with(prefix) {
            match std::panic::catch_unwind(run) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => failures.push(format!("{name}: {e}")),
                Err(_) => failures.push(format!("{name}: codec panicked")),
            }
        }
        for frame in checks::take_judged_images() {
            assert!(!frame.label.is_empty());
            for image in [frame.actual, frame.expected] {
                assert_eq!(image.pixels.len(), image.width as usize * image.height as usize * 4);
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn inflate_contracts() {
    run("inflate_");
}
#[test]
fn png_decode_contracts() {
    run("png_decode_");
}
#[test]
fn png_encode_contracts() {
    run("png_encode_");
}
#[test]
fn bmp_contracts() {
    run("bmp_");
}

#[test]
fn allocation_errors_return_without_aborting() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    REFUSE_SIZE.with(|size| size.set(4096));
    let result = libimg::inflate::inflate(&[1, 1, 0, 254, 255, 42], usize::MAX);
    REFUSE_SIZE.with(|size| size.set(usize::MAX));
    assert_eq!(result, Err(libimg::inflate::InflateError::OutOfMemory));
    let png = checks::pngfile(&checks::ihdr(1, 1, 8, 0, 0), &[], &[0, 42]);
    REFUSE_SIZE.with(|size| size.set(4));
    let result = libimg::png::decode(&png);
    REFUSE_SIZE.with(|size| size.set(usize::MAX));
    assert_eq!(result, Err(libimg::png::PngError::OutOfMemory));
}

/// A PNG's filtered rows inflate into one block taken at their size, with no
/// reallocation: grown by doubling from 4096 bytes, the rows of a 256x256 RGB input
/// (196,864 bytes) went through six reallocations, and Breenix libc grows such a block in
/// place over arena slots wherever its first slot lands, a place that depends on the
/// heap the decode starts from (breengel windows/capture-across-destroy, R240 at
/// 3a6f3f211). A header declaring more rows than its data could inflate to at the
/// largest expansion (1032 bytes per input byte) reserves no block of 1 MiB or more
/// ahead and fails as before.
/// claim-lint:ok: the assertions below (0 reallocations; 0 allocations of 1 MiB or more).
#[test]
fn png_rows_inflate_into_one_block_of_their_size() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut raw = Vec::new();
    for y in 0..256u32 {
        raw.push(0);
        raw.extend((0..768u32).map(|x| (x * 7 + y * 5) as u8));
    }
    let png = checks::pngfile(&checks::ihdr(256, 256, 8, 2, 0), &[], &raw);
    REALLOCS.with(|count| count.set(0));
    let image = libimg::png::decode(&png);
    let reallocs = REALLOCS.with(|count| count.get());
    let image = image.expect("the 256x256 RGB input decodes");
    assert_eq!((image.width, image.height, image.pixels.len()), (256, 256, 256 * 256 * 4));
    assert_eq!(reallocs, 0, "the decode reallocated {reallocs} times");
    // 4096x4096 RGBA rows are 67,112,960 bytes; a few stored bytes inflate to at most 1032
    // times their length (RFC 1951 §3.2.5: 258 bytes for a one-bit length and a one-bit
    // distance code).
    let png = checks::pngfile(&checks::ihdr(4096, 4096, 8, 6, 0), &[], &[0, 1, 2, 3, 4]);
    LARGE.with(|large| large.set([0; 2]));
    let result = libimg::png::decode(&png);
    let [count, most] = LARGE.with(|large| large.get());
    assert_eq!(result.map(|_| ()), Err(libimg::png::PngError::Truncated));
    assert_eq!(count, 0, "a 5-byte stream reserved {most} bytes ahead");
}

#[test]
fn judged_images_retain_alpha_and_fixture_sequence() {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = checks::take_judged_images();
    checks::png_decode_trns_gray().unwrap();
    let images = checks::take_judged_images();
    assert_eq!(images.len(), 9); // five depths, plus four keys with high bits
    assert_eq!(&images[1].actual.pixels[..4], &[0, 0, 0, 0]);
    assert_eq!(&images[1].expected.pixels[..4], &[0, 0, 0, 0]);
    checks::png_decode_independent_fixtures().unwrap();
    let images = checks::take_judged_images();
    assert_eq!(images.len(), 72);
    assert_ne!(images[0].label, images[71].label);
}
