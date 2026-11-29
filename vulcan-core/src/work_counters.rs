//! Deterministic work counters for performance regression tests.
//!
//! Timings are too noisy for CI, so tests count the work instead: bytes
//! allocated, bytes handed to JavaScript, notes hydrated, note files read.
//! The counters are per thread, so tests running in parallel do not see
//! each other's work, and they exist only in test builds: elsewhere every
//! `record_*` call compiles to nothing.

/// What a stretch of work cost on the current thread.
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Work {
    /// Bytes the Rust allocator handed out.
    pub(crate) allocated_bytes: u64,
    /// Values serialized to JSON for JavaScript.
    pub(crate) json_values: u64,
    /// Bytes of JSON handed to JavaScript.
    pub(crate) json_bytes: u64,
    /// Notes whose file objects were loaded from the cache.
    pub(crate) hydrated_notes: u64,
    /// Note files read from disk.
    pub(crate) note_reads: u64,
}

#[cfg(test)]
impl std::ops::Sub for Work {
    type Output = Work;

    fn sub(self, earlier: Work) -> Work {
        Work {
            allocated_bytes: self.allocated_bytes - earlier.allocated_bytes,
            json_values: self.json_values - earlier.json_values,
            json_bytes: self.json_bytes - earlier.json_bytes,
            hydrated_notes: self.hydrated_notes - earlier.hydrated_notes,
            note_reads: self.note_reads - earlier.note_reads,
        }
    }
}

#[cfg(test)]
mod imp {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCATED: Cell<u64> = const { Cell::new(0) };
        static JSON_VALUES: Cell<u64> = const { Cell::new(0) };
        static JSON_BYTES: Cell<u64> = const { Cell::new(0) };
        static HYDRATED: Cell<u64> = const { Cell::new(0) };
        static NOTE_READS: Cell<u64> = const { Cell::new(0) };
    }

    fn add(counter: &'static std::thread::LocalKey<Cell<u64>>, amount: u64) {
        // `try_with`: the allocator runs during thread teardown too.
        let _ = counter.try_with(|cell| cell.set(cell.get().wrapping_add(amount)));
    }

    /// The system allocator, counting what each thread allocates.
    pub(crate) struct CountingAllocator;

    // SAFETY: every call is forwarded unchanged to `System`; counting only
    // touches a const-initialized thread-local, which never allocates.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            add(&ALLOCATED, layout.size() as u64);
            System.alloc(layout)
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            add(&ALLOCATED, layout.size() as u64);
            System.alloc_zeroed(layout)
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            add(&ALLOCATED, new_size.saturating_sub(layout.size()) as u64);
            System.realloc(ptr, layout, new_size)
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
        }
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    pub(crate) fn json(bytes: usize) {
        add(&JSON_VALUES, 1);
        add(&JSON_BYTES, bytes as u64);
    }

    pub(crate) fn hydrated(notes: usize) {
        add(&HYDRATED, notes as u64);
    }

    pub(crate) fn note_read() {
        add(&NOTE_READS, 1);
    }

    pub(crate) fn snapshot() -> super::Work {
        let get = |counter: &'static std::thread::LocalKey<Cell<u64>>| counter.with(Cell::get);
        super::Work {
            allocated_bytes: get(&ALLOCATED),
            json_values: get(&JSON_VALUES),
            json_bytes: get(&JSON_BYTES),
            hydrated_notes: get(&HYDRATED),
            note_reads: get(&NOTE_READS),
        }
    }
}

/// The current thread's counters so far; subtract two snapshots to get the
/// work done between them.
#[cfg(test)]
pub(crate) fn snapshot() -> Work {
    imp::snapshot()
}

/// Count a value of `bytes` bytes of JSON handed to JavaScript.
#[inline]
pub(crate) fn record_json(bytes: usize) {
    #[cfg(test)]
    imp::json(bytes);
    #[cfg(not(test))]
    let _ = bytes;
}

/// Count `notes` notes hydrated from the cache.
#[inline]
pub(crate) fn record_hydrated(notes: usize) {
    #[cfg(test)]
    imp::hydrated(notes);
    #[cfg(not(test))]
    let _ = notes;
}

/// Count a note file read from disk.
#[inline]
pub(crate) fn record_note_read() {
    #[cfg(test)]
    imp::note_read();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_see_only_this_threads_work() {
        let before = snapshot();
        let data = vec![0_u8; 4096];
        record_json(10);
        record_hydrated(3);
        record_note_read();
        let other = std::thread::spawn(|| {
            record_json(1000);
            drop(vec![0_u8; 1 << 20]);
        });
        other.join().unwrap();
        let work = snapshot() - before;
        drop(data);
        assert!(work.allocated_bytes >= 4096, "{work:?}");
        assert!(work.allocated_bytes < 1 << 20, "{work:?}");
        assert_eq!(
            (
                work.json_values,
                work.json_bytes,
                work.hydrated_notes,
                work.note_reads
            ),
            (1, 10, 3, 1)
        );
    }
}
