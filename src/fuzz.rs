//! In-repo mutation fuzzer for the FCS parser.
//!
//! Why not cargo-fuzz here: libFuzzer needs the clang sanitizer runtimes,
//! which this Windows box's VS BuildTools only ships for x86 — the x64 ASan
//! link fails (`clang_rt.asan_dynamic_runtime_thunk-x86_64.lib` missing).
//! The `fuzz/` cargo-fuzz target in the repo root still works on Linux/macOS
//! (and anywhere with the full runtime); this harness needs no external
//! tools at all, so it guards the parser on every platform and in CI.
//!
//! How it works: a seeded splitmix64 RNG mutates the `tiny.fcs` seed corpus
//! (byte flips, truncations, splices, deletes, inserts, chunk duplication,
//! and structured patches of the ASCII header offset fields) and feeds each
//! mutant to `FcsFile::parse_bytes`. Any panic — unwrap on `Err`, index OOB,
//! arithmetic overflow (debug builds), slice misalignment — fails the test.
//! The RNG is seeded from a constant, so a failure is fully reproducible:
//! the panic message carries the iteration number and the exact input bytes.
//!
//! Run: `cargo test fuzz` (quick smoke, always) ·
//! `cargo test --release -- --ignored` (long run, ~seconds in release).
//! The long run is `#[ignore]`d so the default suite stays fast.

use crate::fcs::FcsFile;

/// Seed corpus: the real tiny fixture (valid FCS 3.0 with a small event set).
const SEED: &[u8] = include_bytes!("../tests/fixtures/tiny.fcs");

/// FCS header layout: the four 8-byte ASCII offset fields we scramble.
const OFFSET_FIELDS: [std::ops::Range<usize>; 4] = [10..18, 18..26, 26..34, 34..42];

/// Small splitmix64 — same construction as `umap.rs`'s RNG (no new deps).
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (n ≥ 1).
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Apply one random mutation to `buf` in place. `buf` is never left empty
/// (the parser's first check needs ≥ 1 byte to reason about).
fn mutate(buf: &mut Vec<u8>, rng: &mut Rng) {
    if buf.is_empty() {
        return;
    }
    match rng.below(8) {
        // flip one bit of a random byte
        0 => {
            let i = rng.below(buf.len());
            buf[i] ^= 1 << rng.below(8);
        }
        // overwrite a random byte
        1 => {
            let i = rng.below(buf.len());
            buf[i] = rng.next() as u8;
        }
        // truncate (keep at least 1 byte)
        2 => {
            let cut = rng.below(buf.len()) + 1;
            buf.truncate(cut);
        }
        // delete a random chunk (keep at least 1 byte)
        3 => {
            if buf.len() <= 1 {
                return;
            }
            let start = rng.below(buf.len() - 1); // 0..=len-2
            let end = start + 1 + rng.below(buf.len() - start); // ≤ len
            buf.drain(start..end);
        }
        // insert 1..=16 random bytes at a random position
        4 => {
            let at = rng.below(buf.len() + 1);
            let n = 1 + rng.below(16);
            let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            buf.splice(at..at, bytes);
        }
        // duplicate a chunk (≤ 32 bytes) somewhere in the buffer
        5 => {
            if buf.len() < 2 {
                return;
            }
            let start = rng.below(buf.len() - 1); // 0..=len-2
            let len = 1 + rng.below((buf.len() - start).min(32));
            let chunk = buf[start..start + len].to_vec();
            let at = rng.below(buf.len() + 1);
            buf.splice(at..at, chunk);
        }
        // structured: scramble the ASCII header offset fields — random bytes
        // or random digit strings, the classic corrupt-header attack surface
        6 => {
            if buf.len() >= 42 {
                for r in OFFSET_FIELDS {
                    if rng.below(2) == 0 {
                        for b in &mut buf[r.start..r.end] {
                            *b = if rng.below(4) == 0 {
                                rng.next() as u8
                            } else {
                                b'0' + (rng.below(10) as u8)
                            };
                        }
                    }
                }
            }
        }
        // delta-patch the header offsets: keep the file structurally valid but
        // shift a segment boundary by a small delta — reaches parse_text /
        // parse_data with misaligned reads (paths random bytes rarely hit)
        _ => {
            if buf.len() >= 42 {
                for r in OFFSET_FIELDS {
                    if rng.below(2) == 0 {
                        continue;
                    }
                    let cur = std::str::from_utf8(&buf[r.start..r.end]).ok()
                        .and_then(|s| s.trim().parse::<usize>().ok());
                    if let Some(cur) = cur {
                        let delta = rng.below(17) as i64 - 8; // −8..=8
                        let next = (cur as i64 + delta).max(0) as usize;
                        let s = format!("{next}        "); // pad to 8 chars
                        buf[r.start..r.end].copy_from_slice(&s.as_bytes()[..8]);
                    }
                }
            }
        }
    }
}

/// Run `iters` mutants from the seeded corpus. A panic anywhere inside
/// `parse_bytes` fails the test with the iteration number and the exact
/// input (fixed seed → fully reproducible).
fn run(iters: usize, seed: u64) {
    let mut rng = Rng::new(seed);
    for i in 0..iters {
        let mut buf = SEED.to_vec();
        let k = 1 + rng.below(8); // 1..=8 mutations per mutant
        for _ in 0..k {
            mutate(&mut buf, &mut rng);
        }
        // catch_unwind so the panic message can name the iteration and the
        // input bytes (the parser's own panic doesn't know either).
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            FcsFile::parse_bytes(&buf)
        }));
        if res.is_err() {
            panic!(
                "fuzz iteration {i} panicked (seed {seed:#x}); input ({} bytes): {:02x?}",
                buf.len(), buf);
        }
        // Ok(_) and Err(_) are both fine — the parser must simply not panic.
    }
}

/// Quick smoke run — part of the default suite (cheap: tiny inputs, the
/// parser bails early on most mutants).
#[test]
fn fuzz_fcs_parser_smoke() {
    run(3_000, 0xF1C5_2026);
}

/// Long run — `#[ignore]`d so `cargo test` stays fast; run with
/// `cargo test --release -- --ignored` (or plain `cargo test -- --ignored`
/// for debug semantics with overflow checks, slower).
#[test]
#[ignore = "long-running mutation fuzz; run with cargo test --release -- --ignored"]
fn fuzz_fcs_parser_long() {
    run(200_000, 0xF1C5_2026);
}