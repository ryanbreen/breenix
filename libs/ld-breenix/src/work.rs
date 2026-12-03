//! Symbol-resolution work counts for host tests. Outside `cfg(test)` the
//! `count!` macro only evaluates its amounts, which the optimizer drops; the
//! counters exist in test builds alone.

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Work {
    /// Symbolic relocations that asked `bind` for S.
    pub binds: usize,
    /// `bind` answered from the per-index table.
    pub binding_hits: usize,
    /// `Resolver::lookup` calls: one per name resolved through the scope.
    pub scope_lookups: usize,
    /// `Resolver::lookup` answered from the name cache.
    pub scope_cache_hits: usize,
    /// Objects whose hash table a lookup consulted.
    pub object_probes: usize,
    /// GNU-hash probes the Bloom filter rejected.
    pub bloom_rejects: usize,
    /// GNU-hash probes that reached an empty bucket.
    pub empty_buckets: usize,
    /// GNU chain words read.
    pub chain_steps: usize,
    /// Probes of objects without DT_GNU_HASH (SysV buckets and chains).
    pub sysv_probes: usize,
    /// SysV chain links followed.
    pub sysv_steps: usize,
    /// Candidate symbols whose name was compared with the query.
    pub name_compares: usize,
    /// Bytes of those compares (query length plus its terminator).
    pub name_compare_bytes: usize,
    /// Names located by searching for their NUL byte.
    pub nul_scans: usize,
    /// Bytes those searches covered, terminators included.
    pub nul_scan_bytes: usize,
    /// GNU and SysV hash computations.
    pub hashes: usize,
    /// Bytes those computations read.
    pub hashed_bytes: usize,
}

#[cfg(test)]
impl Work {
    /// Passes over symbol name bytes: NUL searches, hash computations and
    /// compares. A pass that finds the NUL and hashes together is one.
    pub fn name_reads(&self) -> usize {
        self.nul_scans + self.hashes + self.name_compares
    }

    pub fn name_read_bytes(&self) -> usize {
        self.nul_scan_bytes + self.hashed_bytes + self.name_compare_bytes
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static WORK: core::cell::Cell<Work> = const {
        core::cell::Cell::new(Work {
            binds: 0,
            binding_hits: 0,
            scope_lookups: 0,
            scope_cache_hits: 0,
            object_probes: 0,
            bloom_rejects: 0,
            empty_buckets: 0,
            chain_steps: 0,
            sysv_probes: 0,
            sysv_steps: 0,
            name_compares: 0,
            name_compare_bytes: 0,
            nul_scans: 0,
            nul_scan_bytes: 0,
            hashes: 0,
            hashed_bytes: 0,
        })
    };
}

/// Run `f` and return the work it counted on this thread.
#[cfg(test)]
pub(crate) fn measure<R>(f: impl FnOnce() -> R) -> (R, Work) {
    WORK.set(Work::default());
    let result = f();
    (result, WORK.get())
}

#[cfg(test)]
macro_rules! count {
    ($($field:ident += $amount:expr),+ $(,)?) => {
        $crate::work::WORK.with(|cell| {
            let mut work = cell.get();
            $(work.$field += $amount as usize;)+
            cell.set(work);
        })
    };
}

// The amounts are side-effect-free lengths; naming them keeps the call
// sites' bindings used, and the optimizer drops them.
#[cfg(not(test))]
macro_rules! count {
    ($($field:ident += $amount:expr),+ $(,)?) => {{
        $(let _ = $amount;)+
    }};
}

pub(crate) use count;
