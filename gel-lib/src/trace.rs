//! Streaming progress trace for a program that is too slow, or too hungry,
//! to finish.
//!
//! Deliberately separate from `GEL_PROFILE` (see [`crate::instruction`]),
//! which aggregates per instruction *kind* and only reports once the run
//! ends. That is no help for the case worth diagnosing - a program killed
//! by a Lambda timeout or an OOM never reaches the report, and "LoopOver
//! took 900s" would not say which iteration or what it was holding. This
//! prints a line as each iteration finishes, so a run killed at any point
//! still says where it got to.
//!
//! Gated on an environment variable at runtime rather than behind
//! `#[cfg(debug_assertions)]`, because the runs worth measuring are release
//! builds: a debug build's geometry is slow enough that it never reaches
//! the part that hurts.
//!
//!     GEL_TRACE=1   one line per LoopOver/While iteration
//!     GEL_TRACE=2   also one line per instruction inside them

use std::sync::OnceLock;

use crate::Data;

/// 0 off, 1 per iteration, 2 per inner instruction. Anything set but
/// unparseable counts as 1 - `GEL_TRACE=yes` should trace, not silently do
/// nothing.
pub fn level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| match std::env::var("GEL_TRACE") {
        Ok(value) => value.trim().parse::<u8>().unwrap_or(1),
        Err(_) => 0,
    })
}

pub fn enabled() -> bool {
    level() > 0
}

/// Resident set size in KB, or 0 where /proc is not readable.
///
/// Reads VmRSS out of /proc/self/status rather than the page counts in
/// /proc/self/statm, so there is no page-size assumption to get wrong on
/// aarch64 - the field is already in KB.
pub fn rss_kb() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest
                .split_whitespace()
                .next()
                .and_then(|kb| kb.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

/// What the run is holding: (shapes, named groups, index entries).
///
/// Groups are `Vec<Vec<usize>>` of indexes into `shapes`, so the shape count
/// is the thing that actually costs geometry while the group count says how
/// many names are pinning it. A program that suffixes its scratch groups per
/// iteration grows both without bound; one that reuses names grows neither.
///
/// Takes the two locks in sequence and never both at once, so it cannot
/// deadlock against an instruction holding one of them.
pub fn store(data: &Data) -> (usize, usize, usize) {
    let shapes = data.shapes.lock().map(|s| s.len()).unwrap_or(0);
    let (names, entries) = match data.groups.lock() {
        Ok(groups) => (
            groups.len(),
            groups
                .values()
                .map(|group| group.iter().map(Vec::len).sum::<usize>())
                .sum(),
        ),
        Err(_) => (0, 0),
    };
    (shapes, names, entries)
}
