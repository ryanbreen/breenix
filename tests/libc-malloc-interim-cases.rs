#[test]
fn interim_warm_malloc_free_issues_no_syscalls() {
    use stdlib::malloc::*;
    unsafe {
        let warm = malloc(80);
        assert!(!warm.is_null());
        free(warm);
        SYSCALLS.store(0, Relaxed);
        for _ in 0..64 {
            let p = malloc(80);
            assert_eq!(p, warm);
            free(p);
        }
        assert_eq!(SYSCALLS.load(Relaxed), 0);
        __breenix_malloc_release_cached();
    }
}

#[test]
fn interim_contended_malloc_waits_and_reuses_a_slot() {
    use stdlib::{alloc_cache, malloc::*};
    let (held, entered) = std::sync::mpsc::sync_channel(0);
    let (notify, event) = std::sync::mpsc::sync_channel(0);
    let holder = std::thread::spawn(move || unsafe {
        let class = alloc_cache::class(2048).unwrap();
        let mut waited = false;
        let (p, tag) = alloc_cache::take(class, |len| {
            let base = mmap(std::ptr::null_mut(), len, 0, 0, -1, 0);
            held.send(()).unwrap();
            waited = event.recv().unwrap();
            assert!(!base.is_null());
            base
        })
        .unwrap();
        (p.addr(), tag, waited)
    });
    entered.recv().unwrap();
    *CONTENDED.lock().unwrap() = Some(notify);
    let p = unsafe { malloc(2048) };
    let (first, first_arena, waited) = holder.join().unwrap();
    assert!(!p.is_null());
    let tag = unsafe { p.cast::<usize>().sub(1).read() };
    assert!(waited, "contender used mmap before a futex wait");
    assert_eq!(
        tag, first_arena,
        "contender allocated outside the holder's arena"
    );
    unsafe {
        free(p);
        alloc_cache::put_run(
            first_arena,
            std::ptr::with_exposed_provenance_mut(first),
            2048,
            |p, n| munmap(p, n) == 0,
        );
        __breenix_malloc_release_cached();
    }
}

#[test]
fn interim_calloc_clears_only_recycled_storage() {
    use stdlib::malloc::*;
    unsafe {
        CLEARS.store(0, Relaxed);
        let small = calloc(32, 4);
        let large = calloc(1, 65_536);
        for (p, len) in [(small, 128), (large, 65_536)] {
            assert!(!p.is_null());
            assert!(std::slice::from_raw_parts(p, len).iter().all(|&b| b == 0));
        }
        assert_eq!(CLEARS.load(Relaxed), 0);
        small.write_bytes(0xa5, 128);
        free(small);
        let reused = calloc(128, 1);
        assert_eq!(reused, small);
        assert!(std::slice::from_raw_parts(reused, 128)
            .iter()
            .all(|&b| b == 0));
        assert_eq!(CLEARS.load(Relaxed), 128);
        free(reused);
        free(large);
        __breenix_malloc_release_cached();
    }
}

#[test]
fn interim_realloc_claims_and_releases_adjacent_slots() {
    use stdlib::malloc::*;
    unsafe {
        let p = malloc(64);
        let blocked = malloc(64);
        let free_slot = malloc(64);
        assert!(!free_slot.is_null());
        p.write_bytes(0xa5, 64);
        free(blocked);
        free(free_slot);
        let grown = realloc(p, 180);
        assert_eq!(grown, p);
        assert!(std::slice::from_raw_parts(grown, 64)
            .iter()
            .all(|&b| b == 0xa5));
        assert!(malloc_usable_size(grown) >= 180);
        grown.write_bytes(0x5a, 180);
        let next = malloc(64);
        assert!(next.addr() >= grown.addr() + 180);
        assert_eq!(realloc(grown, 64), grown);
        let reused = malloc(64);
        assert_eq!(reused, blocked);
        free(reused);
        free(next);
        free(grown);
        __breenix_malloc_release_cached();
    }
}
#[test]
fn f9_malloc_and_free_have_local_only_fast_paths() {
    let malloc = include_str!("../libs/libbreenix-libc/src/stdlib/malloc.rs");
    let cache = include_str!("../libs/libbreenix-libc/src/stdlib/alloc_cache.rs");
    let allocate = malloc.split_once("fn allocate(").unwrap().1;
    let free = malloc.split_once("fn free(").unwrap().1;
    assert!(allocate
        .split("\n}")
        .next()
        .unwrap()
        .contains("take_cached("));
    assert!(free.split("\n}").next().unwrap().contains("put_cached("));

    for (dispatch, local, slow) in [
        ("take_cached", "pop", "refill"),
        ("put_cached", "push", "drain_or_put"),
    ] {
        let body = cache.split_once(&format!("fn {dispatch}(")).unwrap().1;
        let fast = body.split_once(&format!("{slow}(")).unwrap().0;
        assert!(fast.contains(&format!(".{local}(")) && fast.contains("return"));
        assert!(!fast.contains("Guard::acquire") && !fast.contains("futex("));
        let body = cache.split_once(&format!("fn {local}(")).unwrap().1;
        let body = body.split("\n    }").next().unwrap();
        assert!(!body.contains("Guard::acquire") && !body.contains("futex("));
    }
}

#[test]
fn f9_warm_cache_bypasses_a_held_central_heap() {
    use stdlib::{alloc_cache, malloc::*};
    let warm = unsafe { malloc(64) };
    assert!(!warm.is_null());
    unsafe { free(warm) };

    let (held, entered) = std::sync::mpsc::sync_channel(0);
    let (notify, event) = std::sync::mpsc::sync_channel(0);
    let holder = std::thread::spawn(move || unsafe {
        let mut waited = false;
        let (p, tag) = alloc_cache::take(alloc_cache::class(2048).unwrap(), |len| {
            held.send(()).unwrap();
            waited = event.recv().unwrap();
            mmap(std::ptr::null_mut(), len, 0, 0, -1, 0)
        })
        .unwrap();
        (p.addr(), tag, waited)
    });
    entered.recv().unwrap();
    *CONTENDED.lock().unwrap() = Some(notify);
    let p = unsafe { malloc(64) };
    unsafe { free(p) };
    let unused_notifier = CONTENDED.lock().unwrap().take();
    if let Some(notifier) = unused_notifier {
        notifier.send(false).unwrap();
    }
    let (first, tag, waited) = holder.join().unwrap();
    unsafe {
        alloc_cache::put_run(
            tag,
            std::ptr::with_exposed_provenance_mut(first),
            2048,
            |p, n| munmap(p, n) == 0,
        );
        __breenix_malloc_release_cached();
    }
    assert_eq!(p, warm);
    assert!(!waited, "a warm malloc/free pair entered the central futex");
}

#[test]
fn f9_thread_exit_returns_cached_blocks_to_the_central_heap() {
    use stdlib::{alloc_cache, malloc::*};
    let (cached, received) = std::sync::mpsc::sync_channel(0);
    let (exit, wait) = std::sync::mpsc::sync_channel(0);
    let worker = std::thread::spawn(move || unsafe {
        let p = malloc(8192);
        assert!(!p.is_null());
        free(p);
        cached.send(p.addr()).unwrap();
        wait.recv().unwrap();
    });
    let cached = received.recv().unwrap();
    let class = alloc_cache::class(8192).unwrap();
    let no_map = |_| std::ptr::null_mut();
    unsafe {
        let mut held = Vec::new();
        while let Some(block) = alloc_cache::take(class, no_map) {
            held.push(block);
        }
        let exposed_early = held.iter().any(|(p, _)| p.addr() == cached);
        exit.send(()).unwrap();
        worker.join().unwrap();
        let mut returned = false;
        while let Some(block) = alloc_cache::take(class, no_map) {
            returned |= block.0.addr() == cached;
            held.push(block);
        }
        for (p, tag) in held {
            alloc_cache::put_run(tag, p, 8192, |p, n| munmap(p, n) == 0);
        }
        __breenix_malloc_release_cached();
        assert!(
            !exposed_early,
            "a live thread's cached block was available centrally"
        );
        assert!(returned, "thread exit did not return a cached block");
    }
}

#[test]
fn f9_cross_thread_frees_preserve_contents_and_alignment() {
    use stdlib::malloc::*;
    const THREADS: usize = 4;
    const ROUNDS: usize = 32;
    const SIZES: [usize; 12] = [
        1, 16, 17, 64, 129, 511, 1024, 3000, 4096, 8193, 32768, 65537,
    ];
    let channels: Vec<_> = (0..THREADS)
        .map(|_| std::sync::mpsc::channel::<Vec<(usize, usize, usize, u8)>>())
        .collect();
    let live = std::sync::Barrier::new(THREADS);
    std::thread::scope(|scope| {
        let (senders, receivers): (Vec<_>, Vec<_>) = channels.into_iter().unzip();
        let mut workers = Vec::new();
        for (thread, receive) in receivers.into_iter().enumerate() {
            let send = senders[(thread + 1) % THREADS].clone();
            let live = &live;
            workers.push(scope.spawn(move || unsafe {
                for round in 0..ROUNDS {
                    let mut blocks = Vec::new();
                    for i in 0..48 {
                        let mut size = SIZES[(i + round) % SIZES.len()];
                        let alignment = match i % 6 {
                            3 => 256,
                            4 => 4096,
                            _ => 16,
                        };
                        let mut p = std::ptr::null_mut();
                        match i % 6 {
                            0 => p = malloc(size),
                            1 => {
                                p = calloc(size, 1);
                                assert!(!p.is_null());
                                assert!(std::slice::from_raw_parts(p, size)
                                    .iter()
                                    .all(|&b| b == 0));
                            }
                            2 => {
                                p = malloc(size);
                                assert!(!p.is_null());
                                p.write_bytes(0xa5, size);
                                p = realloc(p, size + 137);
                                assert!(!p.is_null());
                                assert!(std::slice::from_raw_parts(p, size)
                                    .iter()
                                    .all(|&b| b == 0xa5));
                                size += 137;
                            }
                            3 => assert_eq!(posix_memalign(&mut p, alignment, size), 0),
                            4 => {
                                size = size.next_multiple_of(alignment);
                                p = aligned_alloc(alignment, size);
                            }
                            _ => p = malloc(size),
                        }
                        assert!(!p.is_null());
                        assert_eq!(p.addr() % alignment, 0);
                        let pattern = (thread * 48 + i + round) as u8;
                        p.write_bytes(pattern, size);
                        blocks.push((p.expose_provenance(), size, alignment, pattern));
                    }
                    live.wait();
                    send.send(blocks).unwrap();
                    let incoming = receive.recv().unwrap();
                    for (addr, size, alignment, pattern) in incoming {
                        let p = std::ptr::with_exposed_provenance_mut::<u8>(addr);
                        assert_eq!(addr % alignment, 0);
                        assert!(
                            std::slice::from_raw_parts(p, size)
                                .iter()
                                .all(|&b| b == pattern),
                            "thread {thread}, round {round}, size {size}"
                        );
                        free(p);
                    }
                }
            }));
        }
        // Join the OS threads, including their TLS destructors, before
        // inspecting allocator mappings.
        for worker in workers {
            worker.join().unwrap();
        }
    });
    unsafe { __breenix_malloc_release_cached() };
    assert!(MAPPINGS.lock().unwrap().is_empty());
}

/// The pages a block of `len` bytes at `p` covers, its 16-byte header included.
fn block_pages(p: *mut u8, len: usize, pages: &mut std::collections::BTreeSet<usize>) {
    pages.extend((p.addr() - 16) / 4096..=(p.addr() + len - 1) / 4096);
}

/// One breengel capture round's decode of its 256x256 RGB input, as libimg runs it: the
/// file (3869 bytes), its IDAT data (3800), and the decoded rows, which the inflater
/// grows by realloc from 4096 bytes, doubling, to 196,864 (`Inflater::byte`); the rows
/// go first, then the data, then the file. Adds the pages the blocks covered.
unsafe fn decode_round(pages: &mut std::collections::BTreeSet<usize>) {
    use stdlib::malloc::*;
    let file = malloc(3869);
    file.write_bytes(1, 3869);
    block_pages(file, 3869, pages);
    let data = malloc(3800);
    data.write_bytes(2, 3800);
    block_pages(data, 3800, pages);
    let mut len = 4096;
    let mut rows = malloc(len);
    rows.write_bytes(3, len);
    block_pages(rows, len, pages);
    while len < 196_864 {
        let next = (2 * len).min(196_864);
        rows = realloc(rows, next);
        assert!(!rows.is_null());
        rows.add(len).write_bytes(3, next - len);
        len = next;
        block_pages(rows, len, pages);
    }
    free(rows);
    free(data);
    free(file);
}

/// The pages three measured decode rounds cover that three warm-up rounds did not, with
/// a 4096-byte block (the case's status buffer) taken before the warm-up or between
/// the warm-up and the measured rounds, on a fresh thread over a 4096-byte class whose
/// arena holds live blocks of another thread at `held` slots.
fn new_pages_in_measured_rounds(held: &'static [usize], between: bool) -> usize {
    use stdlib::malloc::*;
    // The live blocks a runner left in the class when it forked the case.
    let runner = std::thread::spawn(move || unsafe {
        let blocks: Vec<usize> = (0..64).map(|_| malloc(4096).expose_provenance()).collect();
        let mut order = blocks.clone();
        order.sort();
        for &block in &blocks {
            let slot = order.iter().position(|&b| b == block).unwrap();
            if !held.contains(&slot) {
                free(std::ptr::with_exposed_provenance_mut(block));
            }
        }
        held.iter().map(|&slot| order[slot]).collect::<Vec<usize>>()
    }).join().unwrap();
    let new = std::thread::spawn(move || unsafe {
        let mut warm = std::collections::BTreeSet::new();
        let mut measured = std::collections::BTreeSet::new();
        let status_first = if between { None } else { Some(malloc(4096)) };
        for _ in 0..3 {
            decode_round(&mut warm);
        }
        let status = status_first.unwrap_or_else(|| malloc(4096));
        for _ in 0..3 {
            decode_round(&mut measured);
        }
        free(status);
        measured.difference(&warm).count()
    }).join().unwrap();
    // Freed on a thread of their own, whose exit returns its cache, so the release
    // leaves no mapping for the next check.
    std::thread::spawn(move || unsafe {
        for block in runner {
            free(std::ptr::with_exposed_provenance_mut(block));
        }
    }).join().unwrap();
    unsafe { __breenix_malloc_release_cached() };
    assert!(MAPPINGS.lock().unwrap().is_empty());
    new
}

/// breengel windows/capture-across-destroy on the R240 at 8090eef3c: 212 kB fewer free
/// after the rounds, the case's own 53 copies. The case took its 4096-byte status buffer
/// after its warm-up rounds; this shows, with libc's allocator, that a block taken
/// between identical rounds moves their decode's 48-slot growth run onto pages the
/// earlier rounds did not cover (48 or more), and that the same block taken before them moves
/// nothing.
/// claim-lint:ok: the assertions below, run by tests/libc_malloc_interim_host.py.
#[test]
fn a_block_taken_between_identical_rounds_moves_their_growth_onto_new_pages() {
    // A runner block 48 slots past the warm-up's run start: the run fits beside it until
    // the status buffer takes the slot the run began at.
    let moved = new_pages_in_measured_rounds(&[50], true);
    assert!(moved >= 48, "the run moved onto {moved} new pages");
    assert_eq!(new_pages_in_measured_rounds(&[50], false), 0);
    assert_eq!(new_pages_in_measured_rounds(&[], false), 0);
}

/// The arena pages (of any class) 20 decode rounds cover that 3 identical rounds before them did not,
/// on a fresh thread whose 4096-byte bin holds 4 slots a runner thread took (0, 1, 13
/// and 21 of 70), with no block taken between the rounds. Each round takes the file and
/// the IDAT data, then the rows: grown by realloc from 4096 bytes when `grown`, as libimg
/// grew them before `zlib_decompress_exact`, or taken at 196,864 bytes.
fn new_arena_pages_after_identical_rounds(grown: bool) -> usize {
    use stdlib::malloc::*;
    unsafe fn arena_pages(p: *mut u8, len: usize, pages: &mut std::collections::BTreeSet<usize>) {
        if stdlib::alloc_cache::is_arena_tag(p.cast::<usize>().sub(1).read()) {
            block_pages(p, len, pages);
        }
    }
    unsafe fn round(pages: &mut std::collections::BTreeSet<usize>, grown: bool) {
        let file = malloc(3869);
        file.write_bytes(1, 3869);
        arena_pages(file, 3869, pages);
        let data = malloc(3800);
        data.write_bytes(2, 3800);
        arena_pages(data, 3800, pages);
        let mut len = if grown { 4096 } else { 196_864 };
        let mut rows = malloc(len);
        rows.write_bytes(3, len);
        arena_pages(rows, len, pages);
        while len < 196_864 {
            let next = (2 * len).min(196_864);
            rows = realloc(rows, next);
            assert!(!rows.is_null());
            rows.add(len).write_bytes(3, next - len);
            len = next;
            arena_pages(rows, len, pages);
        }
        free(rows);
        free(data);
        free(file);
    }
    let blocks = std::thread::spawn(|| unsafe {
        let blocks: Vec<usize> = (0..70).map(|_| malloc(4000).expose_provenance()).collect();
        for (slot, &block) in blocks.iter().enumerate() {
            if ![0, 1, 13, 21].contains(&slot) {
                free(std::ptr::with_exposed_provenance_mut(block));
            }
        }
        [0, 1, 13, 21].map(|slot| blocks[slot])
    }).join().unwrap();
    let new = std::thread::spawn(move || unsafe {
        for block in blocks {
            free(std::ptr::with_exposed_provenance_mut(block));
        }
        let mut warm = std::collections::BTreeSet::new();
        for _ in 0..3 {
            round(&mut warm, grown);
        }
        let mut measured = std::collections::BTreeSet::new();
        for _ in 0..20 {
            round(&mut measured, grown);
        }
        measured.difference(&warm).count()
    }).join().unwrap();
    unsafe { __breenix_malloc_release_cached() };
    assert!(MAPPINGS.lock().unwrap().is_empty());
    new
}

/// breengel windows/capture-across-destroy on the R240 at 3a6f3f211: 268 kB fewer free,
/// the case's own 53 copies, with no block taken between its warm-up and measured
/// rounds. Grown rows start at the slot the bin hands out and grow in place until a
/// live slot stops them, then move to a larger class or a mapping of their own. Here
/// the 3 warm-up rounds' rows move to their own mapping at 64 KiB; the bin turns over,
/// and from the first measured round the data block stops them at 32 KiB, so they move
/// into a 32 KiB-class arena block and grow over 7 of its slots, 49 pages no earlier
/// round wrote. In a forked case, arena pages it shares with its runner become copies
/// when written. Rows taken whole are a mapping of their own each round, and the file and
/// data blocks leave the bin as they found it.
/// claim-lint:ok: the assertions below, run by tests/libc_malloc_interim_host.py.
#[test]
fn rows_grown_in_place_drift_past_identical_rounds_and_rows_taken_whole_do_not() {
    let moved = new_arena_pages_after_identical_rounds(true);
    assert!(moved >= 48, "grown rows moved onto {moved} new pages");
    assert_eq!(new_arena_pages_after_identical_rounds(false), 0);
}
