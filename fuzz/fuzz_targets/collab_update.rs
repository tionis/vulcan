#![no_main]

use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;
use vulcan_app::collab::doc::CollabDoc;
use vulcan_app::collab::validate::apply_untrusted;

/// The seeded document every input is applied to, as a state update.
fn seed() -> &'static (ulid::Ulid, u64, Vec<u8>) {
    static SEED: OnceLock<(ulid::Ulid, u64, Vec<u8>)> = OnceLock::new();
    SEED.get_or_init(|| {
        let doc = CollabDoc::seed("hello\nworld 😀\n");
        (doc.epoch(), doc.run_client(), doc.encode_state())
    })
}

// An untrusted co-editing update: refused, or applied without panicking and
// without leaving pending items (`apply_untrusted` asserts that).
fuzz_target!(|data: &[u8]| {
    let (epoch, run, state) = seed();
    let mut doc = CollabDoc::resume(*epoch, *run, std::slice::from_ref(state)).unwrap();
    let _ = apply_untrusted(&mut doc, data);
});
