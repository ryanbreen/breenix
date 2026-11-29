use std::cell::Cell;

#[path = "../../../kernel/src/gpu/svga/backing.rs"]
mod backing;

thread_local! {
    static FAIL_AT: Cell<usize> = const { Cell::new(0) };
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    static LIVE: Cell<usize> = const { Cell::new(0) };
}

// The real allocator owns physical frames. Inject refusal at the same ownership
// boundary here, independently for the payload and header.
struct DmaBox(usize);
impl DmaBox {
    fn new(bytes: usize) -> Self {
        Self::try_new(bytes).expect("DMA refused")
    }
    fn try_new(bytes: usize) -> Option<Self> {
        let ordinal = ATTEMPTS.get() + 1;
        ATTEMPTS.set(ordinal);
        if FAIL_AT.get() == ordinal {
            return None;
        }
        LIVE.set(LIVE.get() + 1);
        Some(Self(bytes))
    }
}
impl Drop for DmaBox {
    fn drop(&mut self) {
        LIVE.set(LIVE.get() - 1);
    }
}

#[test]
fn dma_refusal_releases_every_unpublished_buffer() {
    let (header, payload) = backing::allocate(128, 64).expect("successful preparation");
    assert_eq!((header.0, payload.0), (64, 128));
    drop((header, payload));
    let count = ATTEMPTS.get();
    assert_eq!(count, 2);
    for ordinal in 1..=count {
        ATTEMPTS.set(0);
        FAIL_AT.set(ordinal);
        assert!(backing::allocate(128, 64).is_none());
        assert_eq!(ATTEMPTS.get(), ordinal);
        assert_eq!(LIVE.get(), 0);
    }
}
