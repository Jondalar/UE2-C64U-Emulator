//! Where in the frame an input step presses: C64RE's src/reel/input-offset.ts and sweep.ts (Spec 899), S50 D6.

/// The most runs a sweep makes (C64RE `MAX_SWEEP`).
pub const MAX_SWEEP: u64 = 64;

/// How the inputs of a run are placed: `offset` cycles past where each step presses, or a seeded offset per step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Placement {
    pub offset: Option<u64>,
    pub seed: Option<i64>,
}

/// C64RE `offsetRefusal` for the command line's values.
pub fn refusal(offset: Option<u64>, seed: Option<i64>) -> Option<String> {
    (offset.is_some() && seed.is_some())
        .then(|| "input_offset_cycles and jitter_seed are two ways to choose the offset — give one".to_string())
}

/// The murmur3 finaliser as C64RE writes it (`x | 0` and `Math.imul`: 32-bit wrapping).
pub fn mix32(x: u32) -> u32 {
    let mut z = x.wrapping_add(0x9e37_79b9);
    z = (z ^ (z >> 16)).wrapping_mul(0x85eb_ca6b);
    z = (z ^ (z >> 13)).wrapping_mul(0xc2b2_ae35);
    z ^ (z >> 16)
}

/// The offset of input step `index` in a frame of `frame` cycles, or None without a placement (the step presses where
/// it always did, with no cycle of its own).
pub fn input_offset_for(p: Placement, index: usize, frame: u64) -> Option<u64> {
    if let Some(o) = p.offset {
        return Some(o);
    }
    let seed = p.seed? as i32 as u32;
    let i = (index as u32).wrapping_add(1).wrapping_mul(0x27d4_eb2f);
    Some(u64::from(mix32(mix32(seed) ^ i)) % frame.max(1))
}

/// A sweep's offsets: `floor(i * frame / count)`.
pub fn sweep_offsets(frame: u64, count: u64) -> Vec<u64> {
    (0..count).map(|i| i * frame / count).collect()
}

/// C64RE `sweepRefusal`: the count, and a scenario that can be swept.
pub fn sweep_refusal(count: u64, placement: Placement, checks: usize, inputs: usize) -> Option<String> {
    if !(2..=MAX_SWEEP).contains(&count) {
        return Some(format!("sweep is a number of runs, 2 to {MAX_SWEEP} (got {count})"));
    }
    if placement.offset.is_some() || placement.seed.is_some() {
        return Some("a sweep chooses the offsets itself — give sweep, or input_offset_cycles, or jitter_seed".into());
    }
    if checks == 0 {
        return Some("a sweep needs at least one `Then` to decide each offset by".into());
    }
    if inputs == 0 {
        return Some("a sweep moves input inside the frame, and these steps press nothing".into());
    }
    None
}
