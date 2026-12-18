//! S49: the MultiCore host's true random generator at 0x10060920. Spec: docs/specs/S49-multicore-trng.md
//!
//! The registers are TRX64U-MultiCore `host/trng.v` (`trng_core`'s read case), decoded by `host/ultimate_sys.vhd` as
//! region `r_trng`, `a(23 downto 4) = X"06092"`. The ring oscillators and the health tests are not modelled: the words
//! come from the host's OS entropy, so the generator is ready and its start-up test has passed from reset. The page
//! around it is [`crate::devices::wifi::Wifi`]'s, because the IO map decodes 256-byte grains.

/// `0x10060920`, region `r_trng` (ultimate_sys.vhd).
pub const TRNG_BASE: u32 = 0x1006_0920;

/// +0, the ID (`8'h52`).
pub const ID: u8 = 0x52;
/// +1, the version (`8'h02`).
pub const VERSION: u8 = 2;
/// +2 b0 READY: a word is in +4..+7.
pub const ST_READY: u8 = 0x01;
/// +2 b1 FAIL: b2 | b3.
pub const ST_FAIL: u8 = 0x02;
/// +2 b2: the repetition count test failed.
pub const ST_RCT: u8 = 0x04;
/// +2 b4: the start-up test passed.
pub const ST_STARTED: u8 = 0x10;
/// +2 b5 GAP: samples were lost while the taken word waited. The model loses none, so it stays 0.
pub const ST_GAP: u8 = 0x20;
/// +8, the repetition count test's cut-off: `trng`'s parameter default `RCT_C = 81`.
const RCT_C: u8 = 81;
/// +9 / +A, the adaptive proportion test's cut-off, little endian: `APT_C = 824`.
const APT_C: u16 = 824;

/// The register model. Reading +7 takes the word, and the next one is there at once.
pub struct Trng {
    word: u32,
    /// The source gave no word. A stuck noise source fails the repetition count test, so the model shows that: FAIL
    /// and RCT set, no word, the data bytes 0, until reset.
    failed: bool,
    source: fn() -> Option<u32>,
}

impl Default for Trng {
    fn default() -> Self {
        Self::new()
    }
}

impl Trng {
    /// Words from the host's OS entropy (`getrandom`).
    pub fn new() -> Self {
        Self::with_source(os_word)
    }

    /// Words from `source`; `None` is a source that stopped.
    pub fn with_source(source: fn() -> Option<u32>) -> Self {
        let mut trng = Trng { word: 0, failed: false, source };
        trng.next_word();
        trng
    }

    fn next_word(&mut self) {
        match (self.source)() {
            Some(w) => self.word = w,
            None => {
                self.failed = true;
                self.word = 0;
            }
        }
    }

    fn ready(&self) -> bool {
        !self.failed
    }

    /// `rst`: a new start, the failure cleared.
    pub fn reset(&mut self) {
        *self = Self::with_source(self.source);
    }

    /// A bus read at `off` (address bits 3:0). Reading +7 while a word is ready takes it.
    pub fn read8(&mut self, off: u32) -> u8 {
        let v = self.peek8(off);
        if off & 0xF == 7 && self.ready() {
            self.next_word();
        }
        v
    }

    /// The byte at `off` without taking the word.
    pub fn peek8(&self, off: u32) -> u8 {
        let off = off & 0xF;
        match off {
            0 => ID,
            1 => VERSION,
            2 if self.failed => ST_STARTED | ST_RCT | ST_FAIL,
            2 => ST_STARTED | ST_READY,
            4..=7 if self.ready() => (self.word >> ((off - 4) * 8)) as u8,
            8 => RCT_C,
            9 => APT_C as u8,
            0xA => (APT_C >> 8) as u8,
            _ => 0,
        }
    }
}

fn os_word() -> Option<u32> {
    getrandom::u32().ok()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        static NEXT: Cell<u32> = const { Cell::new(0x1122_3344) };
    }

    /// A source that counts, so each word is known.
    fn counter() -> Option<u32> {
        NEXT.with(|n| {
            let w = n.get();
            n.set(w.wrapping_add(0x0101_0101));
            Some(w)
        })
    }

    fn stopped() -> Option<u32> {
        None
    }

    fn word(t: &mut Trng) -> u32 {
        u32::from_le_bytes([t.read8(4), t.read8(5), t.read8(6), t.read8(7)])
    }

    #[test]
    fn trng_registers_as_trng_v_reads_them() {
        let mut t = Trng::new();
        assert_eq!((t.read8(0), t.read8(1)), (0x52, 2), "ID, version");
        assert_eq!(t.read8(2), 0x11, "READY | start-up passed");
        assert_eq!((t.read8(8), t.read8(9), t.read8(0xA)), (81, 0x38, 0x03), "RCT_C 81, APT_C 824");
        for off in [3, 0xB, 0xC, 0xD, 0xE, 0xF] {
            assert_eq!(t.read8(off), 0, "+{off:X} reads 0");
        }
        assert_eq!((t.read8(0x20), t.read8(0x22)), (0x52, 0x11), "address bits 3:0 only");
    }

    #[test]
    fn trng_reading_7_takes_the_word_and_makes_the_next() {
        NEXT.with(|n| n.set(0x1122_3344));
        let mut t = Trng::with_source(counter);
        assert_eq!([t.read8(4), t.read8(5), t.read8(6)], [0x44, 0x33, 0x22], "little endian");
        assert_eq!(t.read8(4), 0x44, "+4..+6 do not take the word");
        assert_eq!(t.peek8(7), 0x11, "a peek does not take it");
        assert_eq!(t.read8(7), 0x11);
        assert_eq!(word(&mut t), 0x1223_3445, "the next word after +7");
        assert_eq!(word(&mut t), 0x1324_3546);
        assert_eq!(t.read8(2), 0x11, "ready again at once");
        assert_eq!(t.read8(2) & ST_GAP, 0, "no sample lost");
    }

    #[test]
    fn trng_os_words_change() {
        let mut t = Trng::new();
        let words: Vec<u32> = (0..4).map(|_| word(&mut t)).collect();
        assert!(words.windows(2).any(|w| w[0] != w[1]), "four OS words all equal: {words:08x?}");
    }

    #[test]
    fn trng_a_stopped_source_fails_until_reset() {
        let mut t = Trng::with_source(stopped);
        assert_eq!(t.read8(2), ST_STARTED | ST_RCT | ST_FAIL);
        assert_eq!(word(&mut t), 0, "no word while failed");
        assert_eq!(t.read8(0), 0x52, "the ID stays");
        t.source = counter;
        t.reset();
        assert_eq!(t.read8(2), 0x11, "reset clears the failure");
    }
}
