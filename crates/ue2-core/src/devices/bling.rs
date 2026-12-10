//! The C64U's keyboard board and the two LED engines behind U2P IO 0x10100600-0x101009FF (S48,
//! docs/specs/S48-leds.md), one block as in TRX64-Ultimate's bling_io.v (designs/c64_basic), with the engines of
//! led_engine.v at tag `park/led-effects`. Those are reimplementations from measurements of the 1.1.0 board; Gideon's
//! top level is not public. The firmware side is bling_board.cc, led_strip.cc and keyboard_c64.cc.
//!
//! | Window | What |
//! |---|---|
//! | 0x10100600 | LED engine of the case strip: 84 LEDs sent, ring 252 bytes, WS2812 or APA102; its pins are driven while U64_LEDSTRIP_EN is 1 |
//! | 0x10100800 | the keyboard board's RX (`BLING_RX_*`, u64.h:38-43): +0 DATA, +1 GET, +2 FLAGS, +3 IRQEN, ITU high IRQ 4; `--board c64u` only |
//! | 0x10100900 | LED engine of the keyboard lighting: 84 LEDs sent, 71 fitted, ring 213 bytes; LED 71 (index 70) is the lamp next to POWER and shows SHIFT LOCK |
//!
//! The keyboard board has two halves. Its own controller (behind J8) sends a code per key event on a 250 kbaud line:
//! [`Bling::host_key`], [`Bling::host_restore`], [`Bling::shift_lock_press`]. The gateware (bling_keyboard.v) decodes
//! the codes into the C64 matrix and the SHIFT LOCK, and every byte also goes into the 16-byte RX FIFO the firmware
//! reads. Here the matrix keeps coming from the host keys directly (`Machine::input`); this model adds the FIFO and the
//! SHIFT LOCK, whose left SHIFT reaches both matrices through [`Bling::shift_lock_cell`]. Without the board
//! (`--board u64ii`) the RX window reads 0 and takes no write, and SHIFT LOCK is the C64's mechanical latch on left
//! SHIFT.
//!
//! With `--trx-io` the block is TRX64-Ultimate's own bling_io.v at HEAD: the RX alone. Its LED engines are out of the
//! bitstream (OPT-bling), so 0x600 and 0x900 take no write and read 0, the case strip's pins stay low, and the keyboard
//! lighting gets a fixed frame: 70 LEDs dark, the lamp amber (G R B 1E 24 00) while SHIFT LOCK is locked. Its FLAGS
//! b2 reads 1 whatever board is behind J16 (bling_io.v:72), and a TRX64-Ultimate board is a C64U: the keyboard board
//! counts as fitted whatever `--board` says (Alex, 2026-12-10).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::devices::board::Board;
use crate::host::{Rgb, KEYBOARD_LEDS, STRIP_LEDS};
use crate::machine::TrxIo;
use crate::io::{IoCtx, IoDevice, IoMap};
use crate::machine::MachineConfig;

/// The block's origin: window offsets are bling_io.v's `bl_addr` less 0x600.
pub const ORIGIN: u32 = 0x1010_0600;
const CASE: u32 = 0x000;
const CASE_END: u32 = 0x0FF;
const RX: u32 = 0x200;
const RX_END: u32 = 0x2FF;
const KEYB: u32 = 0x300;
const KEYB_END: u32 = 0x3FF;

/// ITU high IRQ of the RX FIFO: `irqen & avail` (bling_io.v; `install_high_irq(4, …)`, bling_board.cc:558).
pub const IRQ_HIGH_BIT: u8 = 4;

/// RX register offsets, `addr[1:0]` decoded (bling_io.v).
const RX_DATA: u32 = 0;
const RX_GET: u32 = 1;
const RX_FLAGS: u32 = 2;
const RX_IRQEN: u32 = 3;
/// FLAGS bits: b7 data available, b2 board installed, b1 SHIFT LOCK locked, b0 `lock_off`.
const FLAG_AVAIL: u8 = 0x80;
const FLAG_INSTALLED: u8 = 0x04;
const FLAG_LOCKED: u8 = 0x02;
const FLAG_LOCK_OFF: u8 = 0x01;
const FIFO_LEN: usize = 16;

/// The codes the keyboard sends (bling_keyboard.v): a key's code for down, with bit 7 for up.
const KEY_UP: u8 = 0x80;
/// All keys up: comes instead of the last key's up code.
const ALL_UP: u8 = 0x55;
const RESTORE_DOWN: u8 = 0x40;
const RESTORE_UP: u8 = 0xC0;
/// SHIFT LOCK pressed: the key does not latch, every press sends this and then [`ALL_UP`].
const SHIFT_LOCK: u8 = 0x41;

/// The code of matrix key `(row, col)` in the `U64Io::set_key` convention (row = CIA 1 port A bit, col = port B bit).
/// bling_keyboard.v's `c64_bit` takes code bits 5:3 as the port A bit and bits 2:0 as the port B bit, with port A bits
/// 0 and 7 and port B bits 3 and 7 swapped; the swap is its own inverse. So A (1,2) is 0x0A, RETURN (0,1) is 0x39 and
/// 0x01 is ← (7,1). The module's header comment calls RETURN 0x01; its `c64_bit` says otherwise, and that is what the
/// gateware does.
pub fn key_code(row: u8, col: u8) -> u8 {
    swap(row & 7, 0, 7) << 3 | swap(col & 7, 3, 7)
}

/// The matrix key `(row, col)` of a key code 0x00-0x3F (bling_keyboard.v `c64_bit`).
pub fn code_key(code: u8) -> (u8, u8) {
    (swap(code >> 3 & 7, 0, 7), swap(code & 7, 3, 7))
}

fn swap(v: u8, a: u8, b: u8) -> u8 {
    if v == a {
        b
    } else if v == b {
        a
    } else {
        v
    }
}

/// LED engine registers (led_engine.v, bling_board.h:29-32): below them the colour bytes or the map.
const REG_MAP: u8 = 0xFC;
const REG_FROM: u8 = 0xFD;
const REG_INTENSITY: u8 = 0xFE;
const REG_START: u8 = 0xFF;
/// MAP bits: b0 writes go to the map, b1 the shift-lock LED takes colour bytes 0xF9-0xFB, b7/b6 APA102/WS2812.
const MAP_WRITE: u8 = 0x01;
const MAP_SL: u8 = 0x02;
const MAP_APA: u8 = 0x80;
const MAP_WS: u8 = 0x40;
/// The shift-lock LED's colour bytes, G R B (bling_board.cc:147-149).
const SL_BYTES: u16 = 0xF9;
/// `--trx-io`: the lamp while locked, bling_io.v `AMBER = 24'h1E2400` sent G R B, as RGB.
pub const TRX_LAMP: Rgb = [0x24, 0x1E, 0x00];

/// One LED engine (led_engine.v): 256 colour bytes, a 256-byte map, and a frame of [`STRIP_LEDS`] LEDs sent at a write
/// to START. Output byte `k` is colour byte `map[k] + FROM`, wrapped at the ring, for a map entry inside the ring, or
/// `map[k]` itself outside it; the shift-lock LED takes 0xF9-0xFB instead while MAP b1; every byte goes out as
/// `byte * INTENSITY / 128`, at most 255. The frame goes out at once here, so START reads never busy.
#[derive(Clone)]
pub struct LedEngine {
    /// Ring length in bytes (`RING`).
    ring: u16,
    /// The LED that shows SHIFT LOCK (`SL_LED`); None: no such LED.
    sl_led: Option<usize>,
    /// APA102 possible at all (`APA`).
    apa_possible: bool,
    data: [u8; 256],
    map: [u8; 256],
    map_en: u8,
    from: u8,
    intensity: u8,
    /// The protocol MAP b7/b6 chose last: APA102, else WS2812.
    apa: bool,
    /// The last frame sent, RGB per LED.
    frame: [Rgb; STRIP_LEDS],
    /// Frames sent since power-on.
    frames: u64,
}

impl LedEngine {
    /// The case strip's engine (bling_io.v at `park/led-effects`: `NLEDS 84, RING 252, APA 1`).
    pub fn case_strip() -> Self {
        Self::new(252, None, true)
    }

    /// The keyboard lighting's engine (`NLEDS 84, RING 213, SL_LED 70`).
    pub fn keyboard() -> Self {
        Self::new(213, Some(70), false)
    }

    fn new(ring: u16, sl_led: Option<usize>, apa_possible: bool) -> Self {
        LedEngine {
            ring,
            sl_led,
            apa_possible,
            data: [0; 256],
            map: std::array::from_fn(|i| i as u8),
            map_en: 0,
            from: 0,
            intensity: 0,
            apa: false,
            frame: [[0; 3]; STRIP_LEDS],
            frames: 0,
        }
    }

    /// The last frame sent, RGB per LED: a WS2812 takes its three bytes as G, R, B, an APA102 after its 0xFF as B, G, R
    /// (the parts' datasheets). The app writes the keyboard's as G, R, B (bling_board.cc `ShiftInColor`).
    pub fn frame(&self) -> &[Rgb; STRIP_LEDS] {
        &self.frame
    }

    /// Frames sent since power-on.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// The protocol is APA102 (MAP b7), else WS2812.
    pub fn apa102(&self) -> bool {
        self.apa
    }

    fn read(&self, off: u8) -> u8 {
        match off {
            REG_MAP => self.map_en,
            REG_FROM => self.from,
            REG_INTENSITY => self.intensity,
            // b0 busy: the frame went out with the write.
            REG_START => 0,
            // The colour byte, also while MAP b0 points writes at the map.
            _ => self.data[usize::from(off)],
        }
    }

    fn write(&mut self, off: u8, val: u8) {
        match off {
            REG_MAP => {
                self.map_en = val;
                if self.apa_possible && val & MAP_APA != 0 {
                    self.apa = true;
                } else if val & MAP_WS != 0 {
                    self.apa = false;
                }
            }
            REG_FROM => self.from = val,
            REG_INTENSITY => self.intensity = val,
            REG_START => self.send(),
            _ if self.map_en & MAP_WRITE != 0 => self.map[usize::from(off)] = val,
            _ => self.data[usize::from(off)] = val,
        }
    }

    /// led_engine.v `rst`: the registers and the protocol; the colour and map RAMs keep their contents, and the LEDs
    /// keep the last frame they latched.
    fn reset(&mut self) {
        (self.map_en, self.from, self.intensity, self.apa) = (0, 0, 0, false);
    }

    /// Output byte `k` of a frame (the fetch pipeline: map, ring or shift-lock override, intensity).
    fn byte(&self, k: usize) -> u8 {
        let m = u16::from(self.map[k & 0xFF]);
        let sum = m + u16::from(self.from);
        let ca = match self.sl_led {
            Some(sl) if self.map_en & MAP_SL != 0 && (3 * sl..3 * sl + 3).contains(&k) => {
                SL_BYTES + (k - 3 * sl) as u16
            }
            _ if m < self.ring && sum >= self.ring => sum - self.ring,
            _ if m < self.ring => sum,
            _ => m,
        };
        let prod = u16::from(self.data[usize::from(ca & 0xFF)]) * u16::from(self.intensity);
        if prod & 0x8000 != 0 {
            0xFF
        } else {
            (prod >> 7) as u8
        }
    }

    /// A write to START: the frame goes out and the LEDs latch it.
    fn send(&mut self) {
        self.frame = std::array::from_fn(|led| {
            let [b0, b1, b2] = [0, 1, 2].map(|i| self.byte(3 * led + i));
            if self.apa {
                [b2, b1, b0]
            } else {
                [b1, b0, b2]
            }
        });
        self.frames += 1;
    }
}

/// The block: both engines and, on a C64U, the keyboard board's RX and SHIFT LOCK. Mapped at 0x600, 0x800 and 0x900
/// with [`ORIGIN`].
pub struct Bling {
    /// `--board c64u` or `--trx-io`: the board is fitted (FLAGS b2) and its RX answers.
    installed: bool,
    /// The LED engines are in the bitstream: Gideon's; not TRX64-Ultimate's (`--trx-io`).
    engines: bool,
    case: LedEngine,
    keyboard: LedEngine,
    /// The RX FIFO and bling_io.v's 5-bit pointers: equal is empty, apart by 16 is full, and a byte into a full FIFO
    /// is lost.
    fifo: [u8; FIFO_LEN],
    wp: u8,
    rp: u8,
    irqen: bool,
    /// FLAGS b0, written by the menu's key scan (keyboard_c64.cc:255, 364, 376, 488, 499): the lock holds no SHIFT.
    lock_off: bool,
    /// bling_keyboard.v `lock`, toggled by each 0x41; without the board, the C64's mechanical latch.
    locked: bool,
    /// `locked && !lock_off`: left SHIFT is held. Shared with `U64Io` and `C64Port` (`devices::install_all`).
    shift_lock: Arc<AtomicBool>,
    /// What the keyboard's controller holds down, for its 0x55: bit `row * 8 + col`, and RESTORE.
    down: u64,
    restore: bool,
}

impl Bling {
    pub fn new(installed: bool, engines: bool) -> Self {
        Bling {
            installed,
            engines,
            case: LedEngine::case_strip(),
            keyboard: LedEngine::keyboard(),
            fifo: [0; FIFO_LEN],
            wp: 0,
            rp: 0,
            irqen: false,
            lock_off: false,
            locked: false,
            shift_lock: Arc::new(AtomicBool::new(false)),
            down: 0,
            restore: false,
        }
    }

    /// The keyboard board is fitted (`--board c64u` or `--trx-io`).
    pub fn installed(&self) -> bool {
        self.installed
    }

    /// The case strip's engine (0x10100600).
    pub fn case_strip(&self) -> &LedEngine {
        &self.case
    }

    /// The keyboard lighting's engine (0x10100900).
    pub fn keyboard(&self) -> &LedEngine {
        &self.keyboard
    }

    /// The LED engines are in the bitstream (not with `--trx-io`).
    pub fn engines(&self) -> bool {
        self.engines
    }

    /// The keyboard lighting as its 71 LEDs show it: the engine's last frame, or without engines bling_io.v's fixed
    /// frame, 70 dark and the lamp [`TRX_LAMP`] while locked.
    pub fn keyboard_leds(&self) -> [Rgb; KEYBOARD_LEDS] {
        if self.engines {
            return std::array::from_fn(|i| self.keyboard.frame()[i]);
        }
        let mut leds = [[0; 3]; KEYBOARD_LEDS];
        if self.locked {
            leds[KEYBOARD_LEDS - 1] = TRX_LAMP;
        }
        leds
    }

    /// SHIFT LOCK is locked.
    pub fn locked(&self) -> bool {
        self.locked
    }

    /// FLAGS b0 as the firmware last wrote it.
    pub fn lock_off(&self) -> bool {
        self.lock_off
    }

    /// Whether the lock holds left SHIFT now, shared with the matrices.
    pub fn shift_lock_cell(&self) -> Arc<AtomicBool> {
        self.shift_lock.clone()
    }

    /// ITU high IRQ 4: `irqen & avail`.
    pub fn irq(&self) -> bool {
        self.irqen && self.avail()
    }

    fn avail(&self) -> bool {
        self.wp != self.rp
    }

    fn full(&self) -> bool {
        self.wp ^ self.rp == 0x10
    }

    fn update_shift(&self) {
        self.shift_lock.store(self.locked && !self.lock_off, Ordering::Relaxed);
    }

    /// One byte from the keyboard: the gateware toggles the lock on 0x41 (bling_keyboard.v) and puts every byte into
    /// the FIFO unless it is full (bling_io.v).
    fn receive(&mut self, code: u8) {
        if code == SHIFT_LOCK {
            self.locked = !self.locked;
            self.update_shift();
        }
        if !self.full() {
            self.fifo[usize::from(self.wp) % FIFO_LEN] = code;
            self.wp = (self.wp + 1) & 0x1F;
        }
    }

    /// The keyboard's controller after a change of what it holds: the code, or 0x55 for the last release.
    fn released(&mut self, code: u8) {
        let last = self.down == 0 && !self.restore;
        self.receive(if last { ALL_UP } else { code });
    }

    /// A host key at the `U64Io::set_key` matrix position went down or up: the board sends its code (`--board c64u`;
    /// nothing without the board). A press of a key already down and a release of one that is up send nothing.
    pub fn host_key(&mut self, row: u8, col: u8, down: bool) {
        if !self.installed || row >= 8 || col >= 8 {
            return;
        }
        let bit = 1u64 << (row * 8 + col);
        let code = key_code(row, col);
        match (down, self.down & bit != 0) {
            (true, false) => {
                self.down |= bit;
                self.receive(code);
            }
            (false, true) => {
                self.down &= !bit;
                self.released(KEY_UP | code);
            }
            _ => {}
        }
    }

    /// The host RESTORE key: 0x40 down, 0xC0 up, or 0x55 when it was the last key held (`--board c64u`).
    /// bling_keyboard.v lets 0x55 release RESTORE as well, so RESTORE counts among the keys the 0x55 stands for.
    pub fn host_restore(&mut self, held: bool) {
        if !self.installed || held == self.restore {
            return;
        }
        self.restore = held;
        if held {
            self.receive(RESTORE_DOWN);
        } else {
            self.released(RESTORE_UP);
        }
    }

    /// One press of SHIFT LOCK: on the board 0x41 and then 0x55, and the gateware toggles the lock; without one the
    /// C64's mechanical latch toggles.
    pub fn shift_lock_press(&mut self) {
        if self.installed {
            self.receive(SHIFT_LOCK);
            self.receive(ALL_UP);
        } else {
            self.locked = !self.locked;
            self.update_shift();
        }
    }

    fn rx_peek(&self, off: u32) -> u8 {
        if !self.installed {
            return 0;
        }
        match off & 0x03 {
            RX_DATA => self.fifo[usize::from(self.rp) % FIFO_LEN],
            RX_FLAGS => {
                (if self.avail() { FLAG_AVAIL } else { 0 })
                    | FLAG_INSTALLED
                    | (if self.locked { FLAG_LOCKED } else { 0 })
                    | (if self.lock_off { FLAG_LOCK_OFF } else { 0 })
            }
            RX_IRQEN => u8::from(self.irqen),
            _ => 0,
        }
    }

    fn rx_write(&mut self, off: u32, val: u8) {
        if !self.installed {
            return;
        }
        match off & 0x03 {
            RX_GET if self.avail() => self.rp = (self.rp + 1) & 0x1F,
            RX_FLAGS => {
                self.lock_off = val & 0x01 != 0;
                self.update_shift();
            }
            RX_IRQEN => self.irqen = val & 0x01 != 0,
            _ => {}
        }
    }
}

impl IoDevice for Bling {
    fn name(&self) -> &'static str {
        "bling"
    }

    fn read8(&mut self, off: u32, _ctx: &mut IoCtx) -> u8 {
        self.peek8(off)
    }

    fn write8(&mut self, off: u32, val: u8, ctx: &mut IoCtx) {
        match off {
            // `--trx-io`: no engines, the writes go nowhere.
            CASE..=CASE_END | KEYB..=KEYB_END if !self.engines => {}
            CASE..=CASE_END => self.case.write((off - CASE) as u8, val),
            RX..=RX_END => {
                self.rx_write(off - RX, val);
                ctx.irq.set_high(IRQ_HIGH_BIT, self.irq());
            }
            KEYB..=KEYB_END => self.keyboard.write((off - KEYB) as u8, val),
            _ => {}
        }
    }

    /// Reads have no side effects.
    fn peek8(&self, off: u32) -> u8 {
        match off {
            CASE..=CASE_END | KEYB..=KEYB_END if !self.engines => 0,
            CASE..=CASE_END => self.case.read((off - CASE) as u8),
            RX..=RX_END => self.rx_peek(off - RX),
            KEYB..=KEYB_END => self.keyboard.read((off - KEYB) as u8),
            _ => 0,
        }
    }

    /// The `rst` branches of bling_io.v and led_engine.v: the FIFO empties, IRQEN and `lock_off` clear, the engines'
    /// registers clear. The lock itself (bling_keyboard.v has no reset), the colour and map RAMs and the frames the
    /// LEDs latched keep. The IRQ core is reset with the machine (`Machine::reconfigure`).
    fn reset(&mut self) {
        (self.wp, self.rp, self.irqen, self.lock_off) = (0, 0, false, false);
        self.update_shift();
        self.case.reset();
        self.keyboard.reset();
    }

    crate::impl_as_any!();
}

/// Map the block at 0x10100600, 0x10100800 and 0x10100900 (0x10100700 is not its own); with `--trx-io` without the
/// LED engines.
pub fn install(map: &mut IoMap, cfg: &MachineConfig) {
    let trx = cfg.trx_io == TrxIo::On;
    let dev = map.add(ORIGIN, 0x100, Box::new(Bling::new(cfg.board == Board::C64U || trx, !trx)));
    map.map_origin(ORIGIN + RX, 0x100, dev, ORIGIN);
    map.map_origin(ORIGIN + KEYB, 0x100, dev, ORIGIN);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::board::rig::{cfg, Rig};

    const DATA: u32 = 0x1010_0800;
    const GET: u32 = 0x1010_0801;
    const FLAGS: u32 = 0x1010_0802;
    const IRQEN: u32 = 0x1010_0803;
    const KEYB_LEDS: u32 = 0x1010_0900;
    const CASE_LEDS: u32 = 0x1010_0600;

    fn c64u() -> Rig {
        Rig::with_cfg(install, &MachineConfig { board: Board::C64U, ..cfg() })
    }

    fn bling(rig: &mut Rig) -> &mut Bling {
        rig.map.get_mut::<Bling>().expect("installed")
    }

    /// What the firmware's IRQ handler takes (bling_board.cc:171-181): DATA, then GET, while FLAGS b7.
    fn drain(rig: &mut Rig) -> Vec<u8> {
        let mut out = Vec::new();
        while rig.r8(FLAGS) & 0x80 != 0 {
            out.push(rig.r8(DATA));
            rig.w8(GET, 1);
        }
        out
    }

    /// T2: the code table against bling_keyboard.v's `c64_bit` for all 64 codes, and the two keys its comment names.
    #[test]
    fn t2_code_table_is_c64_bit() {
        for code in 0u8..0x40 {
            // c64_bit: c = code[5:3], r = code[2:0]; c 0<->7, r 3<->7; the matrix bit is {c, r} = port A * 8 + port B.
            let (mut c, mut r) = (code >> 3, code & 7);
            c = match c {
                0 => 7,
                7 => 0,
                c => c,
            };
            r = match r {
                3 => 7,
                7 => 3,
                r => r,
            };
            assert_eq!(code_key(code), (c, r), "code {code:#04x}");
            assert_eq!(key_code(c, r), code, "key ({c}, {r})");
        }
        assert_eq!(key_code(1, 2), 0x0A, "A, as the module's comment says");
        assert_eq!(key_code(0, 1), 0x39, "RETURN: c64_bit maps 0x39 there, not 0x01");
        assert_eq!(code_key(0x01), (7, 1), "0x01 is the left arrow");
        assert_eq!(key_code(1, 7), 0x0B, "left SHIFT, bit 15 of `keys`");
    }

    /// T2: key events go out as codes; 0x55 stands in for the last release; RESTORE is 0x40/0xC0.
    #[test]
    fn t2_key_events_as_codes() {
        let mut rig = c64u();
        let b = bling(&mut rig);
        b.host_key(1, 2, true); // A
        b.host_key(1, 2, true); // a repeat sends nothing
        b.host_key(0, 1, true); // RETURN
        b.host_key(1, 2, false);
        b.host_key(0, 1, false);
        b.host_key(0, 1, false); // a release of a key that is up sends nothing
        assert_eq!(drain(&mut rig), [0x0A, 0x39, 0x8A, 0x55]);
        let b = bling(&mut rig);
        b.host_restore(true);
        b.host_key(7, 4, true); // SPACE
        b.host_restore(false);
        b.host_key(7, 4, false);
        assert_eq!(drain(&mut rig), [0x40, key_code(7, 4), 0xC0, 0x55]);
        let b = bling(&mut rig);
        b.host_restore(true);
        b.host_restore(false);
        assert_eq!(drain(&mut rig), [0x40, 0x55], "RESTORE alone: its release is the last");
    }

    /// T2: 16 bytes fit, the 17th is lost; DATA shows the oldest, GET drops it, a GET on an empty FIFO does nothing;
    /// FLAGS b7 and b2; IRQ 4 is IRQEN and data available.
    #[test]
    fn t2_fifo_flags_and_irq_4() {
        let mut rig = c64u();
        assert_eq!(rig.r8(FLAGS), 0x04, "installed, empty");
        rig.w8(GET, 1);
        assert_eq!(rig.r8(FLAGS), 0x04, "GET on an empty FIFO");
        for row in 0..3 {
            for col in 0..8 {
                bling(&mut rig).host_key(row, col, true);
            }
        }
        assert!(!bling(&mut rig).irq() && rig.irq.high_src & 0x10 == 0, "IRQEN 0");
        rig.w8(IRQEN, 0x01);
        assert_eq!(rig.r8(IRQEN), 0x01);
        assert!(rig.irq.high_src & 0x10 != 0, "IRQ 4 raised by the IRQEN write");
        assert_eq!(rig.r8(FLAGS), 0x84);
        assert_eq!(rig.r8(DATA), key_code(0, 0));
        assert_eq!(rig.r8(DATA), key_code(0, 0), "a read takes nothing");
        let got = drain(&mut rig);
        let want: Vec<u8> = (0..2).flat_map(|row| (0..8).map(move |col| key_code(row, col))).collect();
        assert_eq!(got, want, "16 bytes; the 8 after them were lost");
        assert_eq!(rig.r8(FLAGS), 0x04);
        assert!(rig.irq.high_src & 0x10 == 0, "IRQ 4 drops with the last GET");
        // The registers repeat every 4 bytes of the window (`addr[1:0]`).
        bling(&mut rig).host_key(3, 0, true);
        assert_eq!((rig.r8(0x1010_08F6), rig.r8(0x1010_0804)), (0x84, key_code(3, 0)));
        rig.w8(0x1010_08FF, 0);
        assert!(!bling(&mut rig).irq());
        rig.w8(0x1010_0805, 1);
        assert_eq!(rig.r8(FLAGS), 0x04);
    }

    /// T2: each SHIFT LOCK press sends 0x41 and 0x55 and toggles the lock (FLAGS b1); the lock holds left SHIFT unless
    /// `lock_off`; the FPGA reset clears FIFO, IRQEN and `lock_off` but not the lock.
    #[test]
    fn t2_shift_lock_and_lock_off() {
        let mut rig = c64u();
        let cell = bling(&mut rig).shift_lock_cell();
        bling(&mut rig).shift_lock_press();
        assert_eq!(rig.r8(FLAGS), 0x86);
        assert!(cell.load(Ordering::Relaxed), "left SHIFT held");
        assert_eq!(drain(&mut rig), [0x41, 0x55]);
        // keyboard_c64.cc's scan: 0x01 before, 0x00 after.
        rig.w8(FLAGS, 0x01);
        assert_eq!(rig.r8(FLAGS), 0x07);
        assert!(!cell.load(Ordering::Relaxed), "lock_off: no SHIFT for the scan");
        rig.w8(FLAGS, 0x00);
        assert!(cell.load(Ordering::Relaxed));
        bling(&mut rig).shift_lock_press();
        assert_eq!(rig.r8(FLAGS), 0x84);
        assert!(!cell.load(Ordering::Relaxed));
        bling(&mut rig).shift_lock_press();
        rig.w8(IRQEN, 1);
        rig.w8(FLAGS, 0x01);
        bling(&mut rig).reset();
        assert_eq!((rig.r8(FLAGS), rig.r8(IRQEN)), (0x06, 0), "FIFO empty, lock_off and IRQEN clear, still locked");
        assert!(cell.load(Ordering::Relaxed));
    }

    /// T2: without the board (`--board u64ii`) the RX window reads 0 and takes nothing; SHIFT LOCK is the C64's
    /// mechanical latch, which no FLAGS write lifts.
    #[test]
    fn t2_without_the_board() {
        let mut rig = Rig::new(install);
        assert_eq!(rig.r8(FLAGS), 0, "BLINGBOARD_INSTALLED is FLAGS & 0x04");
        bling(&mut rig).host_key(1, 2, true);
        bling(&mut rig).host_restore(true);
        rig.w8(IRQEN, 1);
        assert_eq!([DATA, GET, FLAGS, IRQEN].map(|a| rig.r8(a)), [0; 4]);
        let cell = bling(&mut rig).shift_lock_cell();
        bling(&mut rig).shift_lock_press();
        assert!(bling(&mut rig).locked() && cell.load(Ordering::Relaxed));
        rig.w8(FLAGS, 0x01);
        assert!(cell.load(Ordering::Relaxed), "keyboard_c64.cc's write reaches no board");
        assert_eq!(rig.r8(FLAGS), 0);
        bling(&mut rig).shift_lock_press();
        assert!(!cell.load(Ordering::Relaxed));
    }

    /// T3: MapSingleColor and the shift-lock override as bling_board.cc drives them: every LED takes bytes 0-2 (G R B),
    /// the lamp 3-5, and with MAP b1 the lamp takes 0xF9-0xFB; intensity `byte * INT / 128`, saturating.
    #[test]
    fn t3_single_colour_map_and_the_lamp() {
        let mut rig = c64u();
        let w = |rig: &mut Rig, off: u32, v: u8| rig.w8(KEYB_LEDS + off, v);
        // MapSingleColor (bling_board.cc:200-215).
        w(&mut rig, 0xFC, 1);
        for i in 0..84 {
            for c in 0..3 {
                w(&mut rig, 3 * i + c, c as u8);
            }
        }
        for c in 0..3 {
            w(&mut rig, 210 + c, 3 + c as u8);
        }
        w(&mut rig, 0xFC, 0);
        // G R B = 0x40 0x80 0xFF; the lamp's bytes 3-5.
        for (off, v) in [(0, 0x40), (1, 0x80), (2, 0xFF), (3, 0x11), (4, 0x22), (5, 0x33)] {
            w(&mut rig, off, v);
        }
        w(&mut rig, 0xFE, 128);
        w(&mut rig, 0xFF, 0);
        let leds = *bling(&mut rig).keyboard().frame();
        assert_eq!(leds[0], [0x80, 0x40, 0xFF], "RGB from G R B");
        assert_eq!(leds[69], [0x80, 0x40, 0xFF]);
        assert_eq!(leds[70], [0x22, 0x11, 0x33], "the lamp");
        // SHIFT LOCK on (bling_board.cc:565-567) and MAP b1 (ConfigurePattern's `LEDSTRIP_MAP_ENABLE = 2`).
        w(&mut rig, 0xFA, 0xC0);
        w(&mut rig, 0xF9, 0xA0);
        w(&mut rig, 0xFB, 0x00);
        w(&mut rig, 0xFC, 2);
        w(&mut rig, 0xFE, 64);
        w(&mut rig, 0xFF, 0);
        let leds = *bling(&mut rig).keyboard().frame();
        assert_eq!(leds[70], [0x60, 0x50, 0x00], "C0/A0/00 at half intensity");
        assert_eq!(leds[0], [0x40, 0x20, 0x7F]);
        // INTENSITY 0x7F (bling_board.cc:668) and 0xFF: 0xFF * 0x7F >> 7 = 0xFD; anything from 0x8000 on is 0xFF.
        w(&mut rig, 0xFE, 0x7F);
        w(&mut rig, 0xFF, 0);
        assert_eq!(bling(&mut rig).keyboard().frame()[0], [0x7F, 0x3F, 0xFD]);
        w(&mut rig, 0xFE, 0xFF);
        w(&mut rig, 0xFF, 0);
        // G 0x40 * 0xFF = 0x3FC0, R 0x80 * 0xFF = 0x7F80 (no overflow, 0xFF), B 0xFF * 0xFF = 0xFE01 (saturates).
        assert_eq!(bling(&mut rig).keyboard().frame()[0], [0xFF, 0x7F, 0xFF]);
        assert_eq!(bling(&mut rig).keyboard().frames(), 4);
        // Reads: the registers, START never busy, colour bytes also while MAP b0.
        w(&mut rig, 0xFD, 9);
        w(&mut rig, 0xFC, 0x01);
        assert_eq!([0xFC, 0xFD, 0xFE, 0xFF, 0x01].map(|o| rig.r8(KEYB_LEDS + o)), [0x01, 9, 0xFF, 0, 0x80]);
    }

    /// T3: the ring. Map entries below RING go to `map[k] + FROM`, wrapped at RING, entries at or above it read the
    /// colour byte they name; the keyboard's ring is 213 bytes (71 LEDs), the case strip's 252.
    #[test]
    fn t3_ring_and_from() {
        let mut e = LedEngine::keyboard();
        e.write(REG_INTENSITY, 128);
        for i in 0..252u16 {
            e.write(i as u8, i as u8);
        }
        // Direct map (identity from power-on), FROM 6: byte k takes colour byte k + 6, wrapped at 213.
        e.write(REG_FROM, 6);
        e.write(REG_START, 0);
        assert_eq!(e.frame()[0], [7, 6, 8]);
        assert_eq!(e.frame()[68], [211, 210, 212]);
        assert_eq!(e.frame()[69], [1, 0, 2], "207 + 6 = 213 wraps to 0");
        assert_eq!(e.frame()[70], [4, 3, 5]);
        assert_eq!(e.frame()[71], [214, 213, 215], "213 and up are outside the ring: no FROM");
        assert_eq!(e.frame()[83], [250, 249, 251]);
        // FROM 0xFF: 0 + 255 wraps to 42; 212 + 255 = 467 wraps once, to 254, a colour byte behind the registers that
        // no write reaches.
        e.write(REG_FROM, 0xFF);
        e.write(REG_START, 0);
        assert_eq!(e.frame()[0], [43, 42, 44]);
        assert_eq!(e.frame()[70][2], 0);
        // The case strip: ring 252, no shift-lock LED even with MAP b1.
        let mut c = LedEngine::case_strip();
        c.write(REG_INTENSITY, 128);
        for i in 0..252u16 {
            c.write(i as u8, i as u8);
        }
        c.write(REG_MAP, MAP_SL);
        c.write(REG_FROM, 3);
        c.write(REG_START, 0);
        assert_eq!(c.frame()[0], [4, 3, 5]);
        assert_eq!(c.frame()[70], [214, 213, 215], "no override on the case strip");
        assert_eq!(c.frame()[83], [1, 0, 2], "249 + 3 = 252 wraps");
        // A written map: LED 0 shows LED 5's bytes.
        c.write(REG_MAP, MAP_WRITE);
        for (k, v) in [(0, 15), (1, 16), (2, 17)] {
            c.write(k, v);
        }
        c.write(REG_MAP, 0);
        c.write(REG_FROM, 0);
        c.write(REG_START, 0);
        assert_eq!(c.frame()[0], [16, 15, 17]);
    }

    /// T3: MAP b7/b6 choose APA102 or WS2812 on the case strip only; APA102 takes B G R; reset clears the registers and
    /// keeps the RAMs and the latched frame.
    #[test]
    fn t3_protocol_and_reset() {
        let mut rig = c64u();
        for (off, v) in [(0, 1), (1, 2), (2, 3), (0xFE, 128)] {
            rig.w8(CASE_LEDS + off, v);
        }
        rig.w8(CASE_LEDS + 0xFC, 0x80);
        rig.w8(CASE_LEDS + 0xFF, 0);
        assert!(bling(&mut rig).case_strip().apa102());
        assert_eq!(bling(&mut rig).case_strip().frame()[0], [3, 2, 1]);
        rig.w8(CASE_LEDS + 0xFC, 0x00);
        assert!(bling(&mut rig).case_strip().apa102(), "neither bit keeps the protocol");
        rig.w8(CASE_LEDS + 0xFC, 0x40);
        rig.w8(CASE_LEDS + 0xFF, 0);
        assert_eq!(bling(&mut rig).case_strip().frame()[0], [2, 1, 3]);
        rig.w8(KEYB_LEDS + 0xFC, 0x80);
        assert!(!bling(&mut rig).keyboard().apa102(), "the keyboard is WS2812 only");
        bling(&mut rig).reset();
        assert_eq!([0xFC, 0xFD, 0xFE, 0x00].map(|o| rig.r8(CASE_LEDS + o)), [0, 0, 0, 1]);
        assert_eq!(bling(&mut rig).case_strip().frame()[0], [2, 1, 3], "the LEDs keep what they latched");
    }

    /// `--trx-io` (TRX64-Ultimate bling_io.v): no LED engines, so 0x600 and 0x900 read 0 and take nothing; the RX is
    /// unchanged; the keyboard's LEDs are dark but the lamp, amber while locked.
    #[test]
    fn trx_io_has_the_rx_and_no_engines() {
        let mut rig = Rig::with_cfg(install, &MachineConfig { board: Board::C64U, trx_io: TrxIo::On, ..cfg() });
        for base in [CASE_LEDS, KEYB_LEDS] {
            for (off, v) in [(0x00, 0x40), (0xFC, 0x01), (0xFE, 0x80), (0xFF, 0x00)] {
                rig.w8(base + off, v);
            }
            assert_eq!([0x00, 0xFC, 0xFE].map(|o| rig.r8(base + o)), [0; 3]);
        }
        let b = bling(&mut rig);
        assert!(!b.engines());
        assert_eq!((b.keyboard().frames(), b.case_strip().frames()), (0, 0), "nothing sent");
        assert_eq!(b.keyboard_leds(), [[0; 3]; KEYBOARD_LEDS]);
        b.shift_lock_press();
        let leds = bling(&mut rig).keyboard_leds();
        assert_eq!((leds[70], leds[0]), (TRX_LAMP, [0; 3]), "amber while locked");
        assert_eq!(drain(&mut rig), [0x41, 0x55], "the RX as before");
        rig.w8(FLAGS, 0x01);
        let leds = bling(&mut rig).keyboard_leds();
        assert_eq!(leds[70], TRX_LAMP, "lock_off does not dim it (bling_io.v `lk <= locked`)");
        // Gideon's bitstream: the engine's frame.
        let mut gideon = c64u();
        assert!(bling(&mut gideon).engines());
        gideon.w8(KEYB_LEDS + 0xFE, 128);
        gideon.w8(KEYB_LEDS + 0x01, 0x10);
        gideon.w8(KEYB_LEDS + 0xFF, 0);
        assert_eq!(bling(&mut gideon).keyboard_leds()[0], [0x10, 0, 0]);
    }

    /// `--trx-io`: FLAGS b2 is 1 whatever `--board` says (bling_io.v:72); Gideon's bitstream follows `--board`.
    #[test]
    fn trx_io_reads_the_board_fitted_on_any_board() {
        let mut rig = Rig::with_cfg(install, &MachineConfig { trx_io: TrxIo::On, ..cfg() });
        assert_ne!(cfg().board, Board::C64U);
        assert_eq!(rig.r8(FLAGS), FLAG_INSTALLED);
        assert!(bling(&mut rig).installed());
        let mut gideon = Rig::with_cfg(install, &cfg());
        assert_eq!(gideon.r8(FLAGS), 0);
    }

    /// The block's three windows; 0x700 stays another's.
    #[test]
    fn install_maps_three_windows() {
        let mut map = IoMap::new();
        install(&mut map, &cfg());
        assert_eq!(map.resolve(0x1010_0600).map(|r| r.1), Some(0x000));
        assert_eq!(map.resolve(0x1010_0803).map(|r| r.1), Some(0x203));
        assert_eq!(map.resolve(0x1010_09FF).map(|r| r.1), Some(0x3FF));
        assert!(map.resolve(0x1010_0700).is_none());
        assert!(map.resolve(0x1010_0A00).is_none());
    }
}
