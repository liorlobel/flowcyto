#![no_main]
// The included parser has items the fuzz target doesn't call (open/peek etc.)
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

// The FCS parser, compiled straight from the bin's source. The root crate is
// bin-only (no lib target), so cargo-fuzz can't depend on it normally; fcs.rs
// is self-contained (std + anyhow + byteorder), so a `#[path]` include works.
// If fcs.rs ever grows a `crate::` dependency, this include breaks — give the
// parser a lib target instead (see CLAUDE.md, "Fuzz target").
#[path = "../../src/fcs.rs"]
mod fcs;

fuzz_target!(|data: &[u8]| {
    // The parser must never panic on arbitrary bytes: malformed headers,
    // bogus TEXT/DATA offsets, huge $PAR/$TOT, truncated segments, bad
    // $BYTEORD permutations — all must return Err, not crash.
    let _ = fcs::FcsFile::parse_bytes(data);
});