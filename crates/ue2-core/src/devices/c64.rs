//! C64 cart/machine control, DMA window, MATRIX_KEYB, core config, palette and ROM windows ([`C64Port`]), plus the
//! C64-side windows that stay T0 stubs (legacy SID, EEPROM, PLD, …).
//! Spec: docs/specs/S14-c64-trx64.md (T0: docs/specs/S04-board-t0.md). Registers: docs/hw/10-c64-machine.md.
//!
//! Without a backend [`C64Port`] is the T0 stub of doc 10 §T0. `Machine::attach_c64` plugs in a [`C64Backend`], and
//! the same windows then drive a real C64 (S14 §5).

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

use crate::c64host::{C64Backend, C64CartSlot, C64Frame, C64Rom, CartPeek, CartRom, EngineCfg, TapEvent};
use crate::devices::board::{add_table, at, span, Reg, RegTable, Span, RAM, RAM_PAGE};
use crate::devices::drives::DriveRegs;
use crate::devices::trx::{self, Link};
use crate::devices::trx_dbg::{self as dbg, Act};
use crate::devices::trx_engine as engine;
use crate::devices::trx_session::Lines;
use crate::devices::u64io::LEFT_SHIFT;
use crate::devices::wifi::EspButtons;
use crate::io::{IoCtx, IoDevice, IoMap, IO_BASE};
use crate::machine::MachineConfig;
use crate::time;

/// C64_CORE_VERSION (0x10180010). Display only ("1.%02x", product.cc:139, system_info.cc:176); the value on
/// real cores is OPEN (10 Q6), so any fixed non-zero value serves.
const CORE_VERSION: u8 = 0x01;

/// [`C64Port`] windows as offsets from `IO_BASE`, mapped with `IoMap::map_origin` (S14 §2).
const CART: u32 = 0x4_0000;
const CART_END: u32 = CART + 0xFF;
const DMA: u32 = 0x5_0000;
const DMA_END: u32 = DMA + 0xFFFF;
const MATRIX: u32 = 0x10_0300;
const MATRIX_END: u32 = MATRIX + 0xFF;
const CORE: u32 = 0x18_0000;
const CORE_END: u32 = CORE + 0xFF;
/// C64_VOICE_ADSR(x), x = SID select * 4 + voice (u64.h:154): the envelopes of UltiSID 1 A-D and UltiSID 2 A-D (S48).
const VOICE_ADSR: u32 = CORE + 0x80;
const VOICE_ADSR_END: u32 = CORE + 0x9F;
const PALETTE: u32 = 0x18_0800;
const PALETTE_END: u32 = PALETTE + 0x7FF;
const BASIC: u32 = 0x18_8000;
const KERNAL: u32 = 0x18_A000;
const CHAR: u32 = 0x18_C000;
const CHAR_END: u32 = CHAR + 0xFFF;
/// EEPROM_BASE 0x1004C000: dirty flag and GMOD2 EEPROM, served by the backend's cartridge (W4-CART).
const EEPROM: u32 = 0x4_C000;
const EEPROM_END: u32 = EEPROM + 0xFFF;
/// W4-DRIVE, S27: drives A (0x10020000) and B (0x10024000) (devices/drives.rs), served here so they reach the
/// backend's drives. One window of 0x4000 each.
const DRIVE_A: u32 = 0x2_0000;
const DRIVE_WINDOW: u32 = 0x4000;
const DRIVES_END: u32 = DRIVE_A + 2 * DRIVE_WINDOW - 1;
/// UCI: `CMD_IF_BASE` 0x10044000, the firmware side of the Ultimate Command Interface (iomap.h:16). Served by the
/// backend's block when it has one, else by the T0 table [`UCI_T0`] (docs/specs/S15-uci.md).
const UCI: u32 = 0x4_4000;
const UCI_END: u32 = UCI + 0xFFF;
/// S30: the IEC processor at `IEC_BASE` 0x10028000 (iomap.h:13). Served by the backend's engine when it has one, else
/// by the T0 table [`IEC_T0`].
const IEC: u32 = 0x2_8000;
const IEC_END: u32 = IEC + 0xFFF;
/// Ultimate Audio: `SAMPLER_BASE` 0x10048000 (iomap.h:19), the firmware side of the sampler — 256 bytes of register
/// file aliased over 8 K. Served by the backend's block when it has one, else RAZ/WI as it was before S16
/// (docs/specs/S16-ultimate-audio.md).
const SAMPLER: u32 = 0x4_8000;
const SAMPLER_END: u32 = SAMPLER + 0x1FFF;
/// UltiSID: `U64_AUDIO_MIXER` 0x10100500 (u64.h:16), twenty write-only bytes that reach the backend. The speaker mixer
/// at +0x40 and the resampler at +0x80 stay write sinks, and the whole page reads 0 (docs/specs/S17-ultisid.md §2.5).
const MIXER: u32 = 0x10_0500;
const MIXER_END: u32 = MIXER + 0xFF;
const MIXER_BYTES: u32 = 20;

/// (offset, size) of every [`C64Port`] window.
const WINDOWS: [(u32, u32); 14] = [
    (DRIVE_A, 2 * DRIVE_WINDOW),
    (IEC, 0x1000),
    (CART, 0x100),
    (DMA, 0x1_0000),
    (MATRIX, 0x100),
    (CORE, 0x100),
    (PALETTE, 0x800),
    (BASIC, 0x2000),
    (KERNAL, 0x2000),
    (CHAR, 0x1000),
    (EEPROM, 0x1000),
    (UCI, 0x1000),
    (SAMPLER, 0x2000),
    (MIXER, 0x100),
];

/// IEC processor 0x10028000 without a backend that has one (iec_processor_io.vhd; moved here from devices/iec.rs with
/// the window, S30). Registers decode `address(3:0)`, CODE RAM is bit 11.
const IEC_T0: &[Span] = &[
    // VERSION, only printed (iec_interface.cc:73).
    at(0x00, Reg::Const(0x25)),
    // 00 §2 C22, 11 H11/H12: idle FIFOs. TX_FIFO_STATUS 0x01 = down FIFO empty, not full; RX_FIFO_STATUS
    // 0x01 = up FIFO empty, so the "IEC Server" poll every 2 ticks (iec_interface.cc:182-189) reads nothing.
    at(0x01, Reg::Const(0x01)),
    at(0x02, Reg::Const(0x01)),
    // CODE RAM: 0x768-byte microcode plus the patched device address bytes (iec_interface.cc:71-81,128-145).
    span(0x800, 0x1000, RAM),
];

/// UltiCommand interface 0x10044000 without a backend that has the block (command_protocol.vhd; moved here from
/// devices/iec.rs with the UCI window). No C64 command ever arrives at T0.
const UCI_T0: &[Span] = &[
    // SLOT_BASE, slot_base(6 downto 1).
    at(0x00, Reg::Latch { mask: 0x7E, init: 0 }),
    // SLOT_ENABLE: bit7 = 0 writes the enable (bit0); bit7 = 1 writes the C64 bus ID instead, so the
    // SoftIEC 0x8B (iec_drive.cc:199) leaves the slot disabled for c64.cc:1355.
    at(0x01, Reg::Gated { mask: 0x01, veto: 0x80 }),
    // 0x02 HANDSHAKE_OUT (freeze|trigger|state) and 0x03 STATUSBYTE read 0: 11 H14 `is_dma_active` false,
    // 11 H7 / 00 §2 C3 ITU bit 4 stays low.
    // 00 §2 A5, 11 H6: buffer bases read in the pre-main ctor (command_intf.cc:50-53), buffer address(10:3).
    // +4/+5 writes are IRQ mask set/clear, not stores (command_intf.cc:117-118).
    at(0x04, Reg::Set { cell: 0x0B, mask: 0x07, read: Some(0x00) }),
    at(0x05, Reg::Clear { cell: 0x0B, mask: 0x07, read: Some(0x6F) }),
    at(0x06, Reg::Const(0x70)),
    at(0x07, Reg::Const(0xDF)),
    at(0x08, Reg::Const(0xE0)),
    at(0x09, Reg::Const(0xFF)),
    // 0x0A status read pointer idles at 0x700 (low byte 0).
    // IRQMASK, reset 0b111.
    at(0x0B, Reg::Latch { mask: 0x07, init: 0x07 }),
    // Response read pointer idles at the response buffer 0x380 (`reset_response`).
    at(0x0C, Reg::Const(0x80)),
    at(0x0D, Reg::Const(0x03)),
    // 0x0E/0x0F COMMAND_LEN 0. Command 0x800, response 0xB80, status 0xF00 buffers.
    span(0x800, 0x1000, RAM),
];

/// S31: ITU high IRQ of drive A's WD177x; drive B's is the next (`install_high_irq(1 + drive)`, wd177x.cc:63). With
/// `--trx-io` the next one is the TRX block's (S37), and drive B's controller drives nothing.
const WD_IRQ_HIGH_BIT: u8 = 1;
/// ITU low bit 4 `ITU_INTERRUPT_CMDIF` (itu.h:37): the UCI's firmware interrupt, a level
/// (command_protocol.vhd:310; docs/hw/02 §Low IRQ byte).
const UCI_IRQ_BIT: u8 = 4;
/// ITU low bit 7 `ITU_INTERRUPT_RESET` (itu.h:40): the C64 reset, an edge (ultimate_logic_32.vhd:531).
const C64_RESET_IRQ_BIT: u8 = 7;
/// ITU high IRQ 6, `unlock_irq` (itu.h:46; u64_config.cc:974). A level with no ack register in the ITU; its handler
/// drops the source with `C64_POKE(0xD038, 0)` (u64_config.cc:1014).
const UNLOCK_IRQ_HIGH_BIT: u8 = 6;
/// The DMA write that acks high IRQ 6 (u64_config.cc:1014).
const UNLOCK_ACK_ADDR: u16 = 0xD038;

/// Clocks between periodic C64 syncs: 1 ms, about 985 C64 cycles (S14 §4).
const SYNC_PERIOD: u64 = 100_000;
/// S43: slot_port.v's `rcnt[10]`: the port's RESET stays low 1024 clocks of the core's dot4x clock (31.527936 MHz,
/// PAL) after our own reset lets go, 32.5 µs (T16 §13.6).
const PORT_RESET_STRETCH: u64 = 1024 * crate::time::CLOCK_HZ / 31_527_936;

/// Cart register latches other than C64_MODE / C64_STOP / C64_CARTRIDGE_KILL (cart_slot_registers.vhd, reset per
/// cart_slot_pkg.vhd `c_cart_control_init`). 10 H16: read-modify-write users need read-back.
const CART_REGS: &[Span] = &[
    // C64_STOP_MODE bits 1:0 (c64.h:77-79). Latch only: every stop is immediate (S14 §5.1).
    at(0x02, Reg::Latch { mask: 0x03, init: 0 }),
    // 00 §2 C14, 10 H4/H8: PHI2 present (bit0) and RESET sense (bit4) never set, so
    // `while (C64_CLOCK_DETECT & 0x10);` (u64_config.cc:662-663) exits and `phi2_present()` holds.
    at(0x03, Reg::Const(0x01)),
    // C64_CARTRIDGE_TYPE: type 4:0 | variant 7:5.
    at(0x05, RAM),
    // 0x06 W kill/force strobes; R CARTRIDGE_ACTIVE bit0 = 0 without a C64 (10 T0).
    at(0x07, Reg::Latch { mask: 0x01, init: 0 }),
    at(0x08, Reg::Latch { mask: 0x01, init: 0 }),
    // C64_REU_SIZE, reset "111".
    at(0x09, Reg::Latch { mask: 0x07, init: 0x07 }),
    // 0x0A SWAP_CART_BUTTONS and 0x0B TIMING_ADDR_VALID: the VHDL read-back is commented out.
    // C64_PHI2_EDGE_RECOVER: bit0 (reset 1) and force_serve_vic bit2 read back; bit3 is a trigger strobe.
    at(0x0C, Reg::Latch { mask: 0x05, init: 0x01 }),
    // C64_SERVE_CONTROL (u64_machine.cc:204-210) and C64_SAMPLER_ENABLE (c64.cc:1362). SERVE_WHILE_STOPPED needs no
    // action: the backend's cartridge always answers the bus.
    at(0x0D, Reg::Latch { mask: 0x01, init: 0 }),
    at(0x0E, Reg::Latch { mask: 0x01, init: 0 }),
];

/// Cart register offsets (c64.h:54-68).
const MODE: u32 = 0x00;
const STOP: u32 = 0x01;
const CLOCK_DETECT: u32 = 0x03;
const CARTRIDGE_TYPE: u32 = 0x05;
const CARTRIDGE_KILL: u32 = 0x06;

/// C64_MODE bits (c64.h:70-73).
const MODE_ULTIMAX: u8 = 0x02;
const MODE_RESET: u8 = 0x04;
const MODE_UNRESET: u8 = 0x08;
const MODE_NMI: u8 = 0x10;

/// C64_CLOCK_DETECT bits (c64.h:88-93).
const CD_PHI2_DETECT: u8 = 0x01;
const CD_RESET_SENSE: u8 = 0x10;

/// C64_CARTRIDGE_KILL write strobes: bit0 kill, bit1 force update (c64.cc:1469-1474, c64_subsys.cc:189-190).
const KILL_CART: u8 = 0x01;
const KILL_FORCE: u8 = 0x02;

/// C64_REU_ENABLE and C64_REU_SIZE (c64.h:62-63). The firmware writes the size first and the enable after
/// (c64.cc:315-317), and both are read back as the latches they are (docs/status/reu.md).
const REU_ENABLE: u32 = 0x08;
const REU_SIZE: u32 = 0x09;
/// C64_SAMPLER_ENABLE (c64.h:68): bit 0 maps the sampler at `$DF20-$DFFF` for the C64 (c64.cc:310, 319-326).
const SAMPLER_ENABLE: u32 = 0x0E;

/// C64_REU_SIZE 0..7 as KiB: `128 << n`, the firmware's `reu_size` table (c64.cc:60).
fn reu_size_kb(reg: u8) -> u32 {
    128 << (reg & 0x07)
}

/// What `set_cart` hands the backend from `__cart_rom_start` ([`CartRom`]): the ROM of the CART_TYPE_NORMAL family,
/// 16 K (`set_cartridge` memcpy, c64.cc:1285-1288).
const CART_ROM_SIZE: usize = 0x4000;

/// C64 core config 0x10180000 (u64.h:104-154): RAM-like latches (10 H16), CORE_VERSION constant.
const CORE_CONFIG: &[Span] = &[
    at(0x10, Reg::Const(CORE_VERSION)),
    // C64_VOICE_ADSR(x): the voices' envelope levels, which the LED tasks read (led_strip.cc:333-335). They are the
    // backend's (`C64Backend::voice_envelope`, see `read8` and `peek8`); writes go nowhere.
    span(0x80, 0xA0, Reg::Raz),
    // C64_JOY1/2_SWOUT, active low: released until joystick_output.cc:81-82 or usb_hid.cc:69 writes them. The RAM
    // spans leave them out, because a later span's power-on fill would overwrite this one.
    span(JOY1_SWOUT, JOY2_SWOUT + 1, Reg::Latch { mask: 0xFF, init: 0xFF }),
    span(0x00, JOY1_SWOUT, RAM),
    span(JOY2_SWOUT + 1, 0x100, RAM),
];

/// Core config offsets (u64.h:104-154).
const VIDEOFORMAT: u32 = 0x01;
/// C64_VIDEOFORMAT's cycles-per-line bit: 65 cycles, the System Mode's 60 Hz family (NTSC, PAL-60).
const VIDEOFORMAT_65: u8 = 0x20;
/// C64_VIDEOFORMAT's bit 0, the NTSC colour carrier: with b5 it names the System Mode (mode_ctl.v `fmt_mode` =
/// {b5 != b0, b0}), the family's second one (PAL-60, NTSC-50) where the two differ.
const VIDEOFORMAT_NTSC: u8 = 0x01;
const DMA_MEMONLY: u32 = 0x03;
/// C64_SPEED_UPDATE, a strobe: a new core is not handed it (S41 §5).
const SPEED_UPDATE: u32 = 0x2E;
const JOY1_SWOUT: u32 = 0x30;
const JOY2_SWOUT: u32 = 0x31;

/// C64_PALETTE RGB: 16 × {R,G,B,pad} at +0x000; YUV at +0x400 has no effect (u64_config.cc:2720-2763).
const PALETTE_RGB_SIZE: u32 = 0x40;

/// MATRIX_KEYB [9]: restore (keyboard_usb.cc:227).
const MATRIX_RESTORE: u32 = 9;
/// MATRIX_KEYB [10]: freeze, the freezer cartridges' button (keyboard_usb.cc:228; W4-CART).
const MATRIX_FREEZE: u32 = 10;

/// 00 §1c M8: ROM windows read back what was written. `U64Machine::read_cpu_block` loads from them
/// (u64_machine.cc:92-107, ELF 0x52A14-0x52A88) and the monitor caches them (u64_memory_backend.cc:74-83).
const ROM_8K: &[Span] = &[span(0, 0x2000, RAM)];
const ROM_4K: &[Span] = &[span(0, 0x1000, RAM)];

/// PAL raster lines; the T0 per-read counter wraps here.
const RASTER_LINES: u16 = 312;

/// T0 stand-in for the C64 bus: a 64 K byte array plus a minimal I/O overlay (10 §Emulator model tiers T0).
/// C64_MODE and DMA_MEMONLY mapping are ignored.
struct DmaStub {
    mem: Vec<u8>,
    /// Raster line 0..311, advanced by each `$D012` read.
    raster: u16,
    /// Pressed keys: bit `col` of `keys[row]`, the `U64Io::set_key` convention.
    keys: [u8; 8],
}

impl DmaStub {
    fn new() -> Self {
        DmaStub { mem: vec![0; 0x1_0000], raster: 0, keys: [0; 8] }
    }

    /// Press/release a C64 matrix key (`U64Io::set_key` convention). A firmware UI on the C64 screen, such as the
    /// updater's, scans it through $DC00/$DC01 (`Keyboard_C64` on `CIA1_DPB`/`CIA1_DPA`, c64.cc:144;
    /// update_common.h:208-218).
    fn set_key(&mut self, row: u8, col: u8, down: bool) {
        if row >= 8 || col >= 8 {
            return;
        }
        if down {
            self.keys[row as usize] |= 1 << col;
        } else {
            self.keys[row as usize] &= !(1 << col);
        }
    }

    fn read(&mut self, addr: u16) -> u8 {
        // 00 §2 C16, 10 H5: `while (C64_PEEK(0xD012) != 0xFF);` runs with interrupts masked
        // (u64_config.cc:2239-2240, 2349), so the raster must reach 0xFF by reads alone.
        if addr == 0xD012 {
            self.raster = (self.raster + 1) % RASTER_LINES;
        }
        self.peek(addr)
    }

    fn peek(&self, addr: u16) -> u8 {
        match addr {
            // $D011 bit7 = raster bit 8; the other bits are the written value.
            0xD011 => (self.mem[0xD011] & 0x7F) | ((self.raster >> 8) as u8) << 7,
            0xD012 => self.raster as u8,
            // $D019: no VIC interrupt ever latches (10 T0).
            0xD019 => 0,
            // 00 §2 C18, §3 C11, 10 H11: CIA1 port A reads 0xFF, so a port-2 joystick read after W $DC00 ← 0xFF
            // sees no press.
            0xDC00 => 0xFF,
            // 10 H10: port B returns the keys of the rows the last $DC00 write drives low, a pure function of that
            // write and the pressed keys, so `do{R $DC01; W $DC00} while (R $DC01 differs)` (keyboard_c64.cc:135-138,
            // 240-243) terminates. With no key down it reads 0xFF, a stable "no key".
            0xDC01 => {
                let select = self.mem[0xDC00];
                (0..8).filter(|&row| select & (1 << row) == 0).fold(0xFF, |v, row| v & !self.keys[row])
            }
            // 00 §2 C15, §3 C11, 10 H12/H13: SID sockets read 0, so every probe (u64_config.cc:572-640,
            // sid_device_pdsid.cc:113, sid_device_sidkick.cc:175-183) and S_SidDetector report "none".
            0xD400..=0xD7FF => 0,
            _ => self.mem[usize::from(addr)],
        }
    }
}

/// The firmware's view of the C64: cart/machine control 0x10040000, DMA window 0x10050000, MATRIX_KEYB 0x10100300,
/// core config 0x10180000, palette 0x10180800 and the ROM windows 0x10188000-0x1018CFFF (S14 §5), one device mapped
/// with origin `IO_BASE`.
///
/// Every access to the cart registers, the DMA window or MATRIX_KEYB first advances the backend to the accessing
/// instruction's clock; in between, `tick` advances it every [`SYNC_PERIOD`] (S14 §4).
pub struct C64Port {
    backend: Option<Box<dyn C64Backend>>,
    /// Clock the backend was last advanced to.
    synced: u64,
    cart: RegTable,
    /// C64_MODE read value: ULTIMAX, RESET, NMI.
    mode: u8,
    /// C64_STOP bit0, the stop request.
    stop: bool,
    /// The C64 bus while no backend is attached.
    dma: DmaStub,
    matrix: RegTable,
    core: RegTable,
    /// BASIC, KERNAL and CHAR windows while no backend is attached.
    roms: [RegTable; 3],
    /// Physical joystick lines of control ports 1 and 2, active low (S36).
    joysticks: [u8; 2],
    /// What the CIA sees on ports 1 and 2: the physical lines ANDed with C64_JOY1/2_SWOUT. Shared with `U64Io`,
    /// whose U64II_KEYB_JOY reads it (S36).
    joy_lines: Arc<[AtomicU8; 2]>,
    /// Host RESTORE key held.
    restore: bool,
    /// W4-DRIVE, S27: drive A and B registers; the drives behind them are the backend's (`C64Backend::drive`).
    drives: [DriveRegs; 2],
    /// CARTSLOT: U64_CART_DETECT, shared with `U64Io` (docs/status/cart-slot.md).
    cart_detect: Option<Arc<AtomicU8>>,
    /// UCI 0x10044000 while the backend has no block of its own (S15).
    uci: RegTable,
    /// The IEC processor 0x10028000 while the backend has none (S30).
    iec: RegTable,
    /// Where this firmware keeps the cartridge ROM (`Machine::new` reads it from the image).
    cart_rom: CartRom,
    /// S37: `--trx-io`. Drive B has no WD177x interrupt and no 1581; the machine pause, the freeze session and the
    /// still capture are shared with `devices::trx::Trx` through the link, and every sync publishes the VIC frame
    /// count there.
    trx: Option<Link>,
    /// S37: the machine pause as last given to the backend.
    paused: bool,
    /// S42: with `--trx-io` the ESP32's EVENT_RESET hold, ORed into the C64's reset beside C64_MODE's
    /// (ultimate_sys.vhd:1320); C64_MODE reads only its own.
    esp: Option<Arc<EspButtons>>,
    /// S42: that hold as last given to the backend.
    esp_reset: bool,
    /// S43: with `--trx-io` the port's RESET stays low 32 µs after our own reset lets go (slot_port.v `rcnt`), and the
    /// C64 with it: whether that stretch stands, until when, and whether our own reset was held at the last change.
    /// slot_port.v is the core's: an absent core has no stretch.
    port_reset: bool,
    port_reset_until: u64,
    own_reset: bool,
    /// S37: TRX64-Ultimate's `c64_mute` as last given to the backend.
    muted: bool,
    /// S37: a still frame for guest DDR (address, bytes), written when the access hands DDR back.
    still_out: Option<(u32, Vec<u8>)>,
    /// S40: what the engine last asked of the backend's run.
    engine_cfg: EngineCfg,
    /// S43: ROM_WR_EN and the reSID8 bypasses as last given to the backend (None: not yet).
    slot_wr_en: Option<bool>,
    sid_bypass: [Option<bool>; 2],
    /// S39: the 6510's stop (C64_STOP without OWNER) as last given to the backend, and whether the debugger held the
    /// machine at the last look.
    cpu_stopped: bool,
    dbg_held: bool,
    /// S41 §5: the swappable core is not loaded. The bus keeps the firmware out of the core's windows; here the C64
    /// stops: no sync, no tick, no frame, no backend for the monitor. The backend stays, for its physical cartridge.
    core_absent: bool,
    /// S41 §5: the core config offsets written since power-up (or since the decoupler reset the latches behind
    /// them), which a new core is handed when it comes; the rest are at their power-up values on the core's side.
    core_written: [bool; 0x100],
    /// The latches behind registers whose read-back is a byte of the page RAM (ultimate_sys.vhd a75c356): the core
    /// sees these, the firmware reads the RAM byte, and the decoupler resets only the latch.
    latch: Latches,
    /// S48: left SHIFT, the host's and the SHIFT LOCK's.
    shift: ShiftKey,
}

/// S48: the C64's left SHIFT is the host's key or the SHIFT LOCK's hold (bling_keyboard.v `keys = down | lock &
/// !lock_off`, or the mechanical latch without the board; `devices::bling`).
#[derive(Clone, Default)]
struct ShiftKey {
    /// The hold, shared with `Bling` (`devices::install_all`); None: no keyboard board model, as in a port alone.
    lock: Option<Arc<AtomicBool>>,
    /// The host's left SHIFT is down.
    host: bool,
    /// What the keyboard was last given.
    applied: bool,
}

/// ultimate_sys's latches behind page 0 and page 3 bytes that read back from the page RAM: REU_ENABLE, REU_SIZE and
/// SAMPLER_ENABLE (`reu_enable_i`, `reu_size_i`, `smp_en_i`), MEMONLY (`dma_memonly`) and the two software joystick
/// outputs (`app_joy_i`). C64_MODE, C64_STOP and C64_CARTRIDGE_TYPE read their latches themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Latches {
    reu_enable: bool,
    reu_size: u8,
    sampler: bool,
    mem_only: bool,
    swout: [u8; 2],
}

impl Latches {
    /// Power-up, and what the decoupler's rise sets.
    const POWER_UP: Latches = Latches { reu_enable: false, reu_size: 0x07, sampler: false, mem_only: false, swout: [0xFF; 2] };
}

impl Default for C64Port {
    fn default() -> Self {
        Self::new()
    }
}

impl C64Port {
    pub fn new() -> Self {
        C64Port {
            backend: None,
            synced: 0,
            cart: RegTable::new("c64-cartregs", CART_REGS),
            mode: 0,
            stop: false,
            dma: DmaStub::new(),
            matrix: RegTable::new("matrix-keyb", RAM_PAGE),
            core: RegTable::new("c64-core-config", CORE_CONFIG),
            roms: [
                RegTable::new("basic-rom", ROM_8K),
                RegTable::new("kernal-rom", ROM_8K),
                RegTable::new("char-rom", ROM_4K),
            ],
            joysticks: [0xFF; 2],
            joy_lines: Arc::new([AtomicU8::new(0xFF), AtomicU8::new(0xFF)]),
            restore: false,
            drives: [DriveRegs::new(0), DriveRegs::new(1)],
            cart_detect: None,
            uci: RegTable::new("uci", UCI_T0),
            iec: RegTable::new("iec", IEC_T0),
            cart_rom: CartRom::LARGE,
            trx: None,
            paused: false,
            esp: None,
            esp_reset: false,
            port_reset: false,
            port_reset_until: 0,
            own_reset: false,
            muted: false,
            still_out: None,
            engine_cfg: EngineCfg::default(),
            slot_wr_en: None,
            sid_bypass: [None; 2],
            cpu_stopped: false,
            dbg_held: false,
            core_absent: false,
            core_written: [false; 0x100],
            latch: Latches::POWER_UP,
            shift: ShiftKey::default(),
        }
    }

    /// S37: `--trx-io`; `link` carries the pause, the session and the still between this port and the block. S43: the
    /// bitstream's `drive_registers` has no multi-mode (c1541_drive.vhd:308, `g_multi_mode` false), so neither drive
    /// unit is anything but a 1541.
    pub fn set_trx_io(&mut self, link: Link) {
        for d in &mut self.drives {
            d.single_mode();
        }
        let d = trx::lock(&link).dbg.clone();
        self.trx = Some(link);
        if let Some(b) = &mut self.backend {
            b.set_trx_bitstream(true);
            b.set_dbg(Some(d));
        }
    }

    /// S37: the link to the TRX IO block, with `--trx-io`.
    pub fn trx_link(&self) -> Option<Link> {
        self.trx.clone()
    }

    /// Attach the C64 at clock `now`, which anchors its clock (S14 §3).
    pub fn attach(&mut self, mut backend: Box<dyn C64Backend>, now: u64) {
        backend.set_cart_rom(self.cart_rom);
        backend.set_trx_bitstream(self.trx.is_some());
        if let Some(link) = &self.trx {
            backend.set_dbg(Some(trx::lock(link).dbg.clone()));
        }
        backend.advance_to(now);
        self.synced = now;
        self.backend = Some(backend);
        // S43: a new backend holds none of the block's settings yet; `trx_apply` hands them over.
        (self.slot_wr_en, self.sid_bypass) = (None, [None; 2]);
        // S48: nor left SHIFT.
        self.shift.applied = false;
        self.apply_shift();
        self.refresh_cart_detect();
        self.trx_update();
    }

    /// The attached backend, for a frontend that needs more of it than [`C64Backend`] offers (S23's monitor host
    /// downcasts through `C64Backend::as_any_mut`). None while the core is absent (S41 §5).
    pub fn backend_mut(&mut self) -> Option<&mut (dyn C64Backend + 'static)> {
        self.backend.as_deref_mut().filter(|_| !self.core_absent)
    }

    /// The attached backend, for reads (S37: the TRX text layer). None while the core is absent (S41 §5).
    pub fn backend(&self) -> Option<&(dyn C64Backend + 'static)> {
        self.backend.as_deref().filter(|_| !self.core_absent)
    }

    /// S41 §5: the core goes: the C64 runs up to `now` and stops there, with no clock, no picture and no sound, and the
    /// drives' WD177x interrupts into the ITU drop. With the host's decoupler (`decouple`, ultimate_sys.vhd a75c356, on
    /// the rise of `core_decouple`) the latches behind pages 0 and 3 go back to power-up once: C64_MODE with the C64's
    /// reset held (`c64_reset_i`), which the firmware hears as the reset sense, ITU low bit 7; C64_STOP and the
    /// cartridge type, which read their latches; the REU, the sampler, MEMONLY and the joystick outputs, whose
    /// read-back bytes in the page RAM keep what the firmware last wrote. After that they take writes as always.
    /// MATRIX_KEYB (the host's page 1) and the UCI keep what they have.
    pub fn set_core_absent(&mut self, now: u64, irq: &mut crate::irq::IrqState, decouple: bool) {
        self.sync(now);
        self.core_absent = true;
        // S43: the stretch is the core's slot_port.v; without the core nothing holds the port's RESET.
        self.port_reset = false;
        if decouple {
            (self.mode, self.stop, self.latch) = (MODE_RESET, false, Latches::POWER_UP);
            self.cart.set(CARTRIDGE_TYPE, 0);
            self.core_written = [false; 0x100];
            self.apply_joysticks();
            irq.pulse(C64_RESET_IRQ_BIT);
        }
        for unit in 0..2 {
            irq.set_high(WD_IRQ_HIGH_BIT + unit, false);
        }
    }

    /// S41 §5: whether the core is absent.
    pub fn core_absent(&self) -> bool {
        self.core_absent
    }

    /// S42: `--trx-io`; the ESP32's events can hold the C64's reset.
    pub fn set_esp_buttons(&mut self, buttons: Arc<EspButtons>) {
        self.esp = Some(buttons);
    }

    /// The C64's reset line: C64_MODE's, or with `--trx-io` also the ESP32's hold (ultimate_sys.vhd:1320) and the
    /// port's stretch after them (S43).
    fn reset_held(&self) -> bool {
        self.mode & MODE_RESET != 0 || self.esp_reset || self.port_reset
    }

    /// The backend follows the reset line after a change of one of its sources; `before` is the line before it.
    /// S37: a reset in a freeze session first writes the session's VIC registers for real and ends it. S14 §7: a
    /// release rebuilds the cartridge from DDR, then warm-resets.
    fn reset_changed(&mut self, before: bool, ram: &[u8]) {
        // S43: our own reset (`cpu_reset_req`) let go: the port's RESET stays low, and the C64 in reset, for the stretch;
        // asked for again, the count reloads (slot_port.v:270-276).
        let own = self.mode & MODE_RESET != 0 || self.esp_reset;
        if self.trx.is_some() && self.own_reset && !own && !self.core_absent {
            (self.port_reset, self.port_reset_until) = (true, self.synced + PORT_RESET_STRETCH);
        }
        if own {
            self.port_reset = false;
        }
        self.own_reset = own;
        let held = self.reset_held();
        if held == before {
            return;
        }
        let (cart_type, rom) = (self.cart.get(CARTRIDGE_TYPE), self.cart_rom);
        if let (Some(link), Some(b)) = (&self.trx, self.backend.as_deref_mut()) {
            if held {
                trx::lock(link).session.reset(b);
            }
        }
        if let Some(b) = &mut self.backend {
            if !held {
                b.set_cart(cart_type, cart_rom(ram, rom));
            }
            b.set_reset(held);
        }
    }

    /// S42: the ESP32's reset hold as of `now`, applied after the C64 has run up to `now`.
    fn follow_esp_reset(&mut self, now: u64, ram: &[u8]) {
        let Some(want) = self.esp.as_ref().map(|e| e.reset(now)) else { return };
        if want != self.esp_reset && !self.core_absent {
            let before = self.reset_held();
            self.esp_reset = want;
            self.reset_changed(before, ram);
            self.trx_update();
        }
    }

    /// S43: the port's reset stretch ends at its clock, after the C64 has run up to `now`.
    fn follow_port_reset(&mut self, now: u64, ram: &[u8]) {
        if self.port_reset && now >= self.port_reset_until && !self.core_absent {
            let before = self.reset_held();
            self.port_reset = false;
            self.reset_changed(before, ram);
            self.trx_update();
        }
    }

    /// S41 §5: the backend, taken off the port (the core being replaced keeps nothing but its physical cartridge).
    pub fn take_backend(&mut self) -> Option<Box<dyn C64Backend>> {
        self.backend.take()
    }

    /// S41 §5: a core is loaded (`core_decouple` = 0): `backend`, a fresh C64 from power-up, attached at `now`, and the
    /// port's own state for the core side (the session, the pause, the engine's wishes) new. The registers are the
    /// host's and stay as they are — pages 0 and 3 with their latches and read-back bytes, MATRIX_KEYB (page 1) — and
    /// the new C64 is handed the latches, which is what a core reads from the host: its reset held while C64_MODE holds
    /// it (so it waits for the firmware, as at power-up), the cartridge type, the REU and the sampler, the core config
    /// written since the decoupler's reset, the keyboard rows, RESTORE and freeze. Its UCI events of the power-up are
    /// dropped: the release raises nothing (ultimate_sys.vhd a75c356). Also kept: the physical joysticks and RESTORE
    /// key, the lines shared with `U64Io`, the cartridge ROM's place in DDR, the link to the TRX block.
    pub fn power_up(&mut self, backend: Option<Box<dyn C64Backend>>, now: u64, ram: &[u8]) {
        let (joysticks, joy_lines, restore, keys) = (self.joysticks, self.joy_lines.clone(), self.restore, self.dma.keys);
        let (cart_detect, rom_place, link) = (self.cart_detect.take(), self.cart_rom, self.trx.take());
        let (esp, esp_reset, shift) = (self.esp.take(), self.esp_reset, self.shift.clone());
        let blank = || RegTable::new("matrix-keyb", RAM_PAGE);
        let matrix = std::mem::replace(&mut self.matrix, blank());
        let cart = std::mem::replace(&mut self.cart, RegTable::new("c64-cartregs", CART_REGS));
        let core = std::mem::replace(&mut self.core, RegTable::new("c64-core-config", CORE_CONFIG));
        let (mode, stop, written, latch) = (self.mode, self.stop, self.core_written, self.latch);
        *self = C64Port::new();
        (self.joysticks, self.joy_lines, self.restore, self.dma.keys) = (joysticks, joy_lines, restore, keys);
        (self.cart_detect, self.cart_rom, self.matrix) = (cart_detect, rom_place, matrix);
        (self.esp, self.esp_reset, self.shift) = (esp, esp_reset, shift);
        (self.cart, self.core, self.mode, self.stop, self.core_written, self.latch) = (cart, core, mode, stop, written, latch);
        if let Some(link) = link {
            if backend.is_none() {
                // No C64 in the new core (S44: another machine): no VIC counts frames, so the TRX block times its
                // frame starts on its own again, as without a C64.
                let mut l = trx::lock(&link);
                (l.frames, l.frame_clocks) = (0, 0);
            }
            self.set_trx_io(link);
        }
        if let Some(backend) = backend {
            self.attach(backend, now);
        }
        let rows = std::array::from_fn(|i| self.matrix.get(i as u32));
        let freeze = self.matrix.get(MATRIX_FREEZE) != 0;
        let (cart_type, rom) = (self.cart.get(CARTRIDGE_TYPE), self.cart_rom);
        let written: Vec<(u8, u8)> =
            (0..0x100u32).filter(|&r| self.core_written[r as usize] && r != SPEED_UPDATE).map(|r| (r as u8, self.core.get(r))).collect();
        let (size_kb, reu_on, sampler_on) = (reu_size_kb(self.latch.reu_size), self.latch.reu_enable, self.latch.sampler);
        let (mode, stop, trx, reset) = (self.mode, self.stop, self.trx.is_some(), self.reset_held());
        if let Some(b) = &mut self.backend {
            b.set_matrix_keyb(rows);
            b.set_freeze_button(freeze);
            for (reg, val) in written {
                b.core_config_write(reg, val);
            }
            b.set_reu_size_kb(size_kb);
            b.set_reu_enabled(reu_on);
            b.set_sampler_enabled(sampler_on);
            b.set_cart(cart_type, cart_rom(ram, rom));
            b.set_reset(reset);
            b.set_ultimax(mode & MODE_ULTIMAX != 0);
            if !trx {
                b.set_stopped(stop);
                b.set_muted(stop);
                self.muted = stop;
            }
            let _ = b.uci_take_events();
        }
        self.apply_joysticks();
        self.apply_nmi();
        self.trx_update();
    }

    /// S41: tell the backend which blocks this bitstream lacks.
    pub fn set_absent(&mut self, blocks: &[crate::absent::Block]) {
        if let Some(b) = &mut self.backend {
            for &block in blocks {
                b.set_absent(block);
            }
        }
    }

    /// Where this firmware keeps the cartridge ROM (docs/status/carts.md, "Cartridge ROM in DDR"); passed on to the
    /// backend now and on every attach.
    /// Where this firmware keeps the cartridge ROM (S23, the monitor's `cart`).
    pub fn cart_rom(&self) -> CartRom {
        self.cart_rom
    }

    pub fn set_cart_rom(&mut self, rom: CartRom) {
        self.cart_rom = rom;
        if let Some(b) = &mut self.backend {
            b.set_cart_rom(rom);
        }
    }

    /// CARTSLOT: share U64_CART_DETECT with `U64Io`; the port keeps it at the backend's physical cartridge lines
    /// (docs/status/cart-slot.md).
    pub fn set_cart_detect(&mut self, cell: Arc<AtomicU8>) {
        self.cart_detect = Some(cell);
        self.refresh_cart_detect();
    }

    /// The cartridge in the backend's physical expansion port.
    pub fn cart_slot(&mut self) -> Option<&mut dyn C64CartSlot> {
        self.backend.as_mut()?.cart_slot()
    }

    /// Store the physical cartridge's GAME/EXROM for U64_CART_DETECT. Called after every access that may run the C64
    /// or reach its bus, so a firmware read sees the lines as of its last C64 access.
    fn refresh_cart_detect(&self) {
        if let (Some(cell), Some(b)) = (&self.cart_detect, &self.backend) {
            cell.store(b.cart_detect(), Ordering::Relaxed);
        }
    }

    /// Host key at the `U64Io::set_key` matrix position: the backend's keyboard, or CIA1 of the T0 stub. Left SHIFT
    /// also stays down while the SHIFT LOCK holds it (S48).
    pub fn set_key(&mut self, row: u8, col: u8, down: bool) {
        if (row, col) == LEFT_SHIFT {
            self.shift.host = down;
            self.apply_shift();
            return;
        }
        match &mut self.backend {
            Some(b) => b.set_key(row, col, down),
            None => self.dma.set_key(row, col, down),
        }
    }

    /// S48: share the SHIFT LOCK's hold of left SHIFT (`devices::bling::Bling::shift_lock_cell`).
    pub fn set_shift_lock(&mut self, lock: Arc<AtomicBool>) {
        self.shift.lock = Some(lock);
        self.apply_shift();
    }

    /// S48: left SHIFT follows the SHIFT LOCK's hold as it stands. Every sync does this, so a change by the firmware
    /// (`lock_off`) reaches the C64 before its next instruction runs; `Machine::input` after a SHIFT LOCK press.
    pub fn follow_shift_lock(&mut self) {
        self.apply_shift();
    }

    /// Hand the keyboard left SHIFT when it changed: the host's key or the lock's hold.
    fn apply_shift(&mut self) {
        let want = self.shift.host || self.shift.lock.as_ref().is_some_and(|l| l.load(Ordering::Relaxed));
        if want == self.shift.applied {
            return;
        }
        self.shift.applied = want;
        let (row, col) = LEFT_SHIFT;
        match &mut self.backend {
            Some(b) => b.set_key(row, col, want),
            None => self.dma.set_key(row, col, want),
        }
    }

    /// S48: drive A and B for the case LEDs: (powered, activity), where the activity LED lights only while the drive is
    /// powered (mm_drive_cpu.vhd:746 `act_led <= not (power and mm.act_led)`).
    pub fn drive_lights(&self) -> [(bool, bool); 2] {
        self.drives.each_ref().map(|d| (d.powered(), d.powered() && d.led()))
    }

    /// S48: the C64 CPU's IRQ input; false without a C64 and while the core is absent.
    pub fn irq_line(&self) -> bool {
        self.backend().is_some_and(|b| b.irq_line())
    }

    /// S48: the cartridge logic is enabled (`cart_en`, case LED 3); false without a C64 and while the core is absent.
    pub fn cart_enabled(&self) -> bool {
        self.backend().is_some_and(|b| b.cart_active())
    }

    /// S48 `--trx-io`: the C64 is out of reset, case LED 1 until the selector is written (TRX64-Ultimate top.v, the
    /// core's `leds[0]` = `!cpu_reset && !vic_reset_req`); false without a C64 and while the core is absent.
    pub fn c64_running(&self) -> bool {
        self.backend().is_some() && !self.reset_held()
    }

    /// What a DMA read of C64 address `addr` returns, without side effects (the backend's bus or the T0 stub).
    pub fn dma_peek(&self, addr: u16) -> u8 {
        self.peek8(DMA + u32::from(addr))
    }

    /// Physical joystick on control port 1 or 2, active low, ANDed with C64_JOY1/2_SWOUT (S36). Other ports are
    /// ignored.
    pub fn set_joystick(&mut self, port: u8, lines: u8) {
        if let 1 | 2 = port {
            self.joysticks[usize::from(port - 1)] = lines;
            self.apply_joysticks();
        }
    }

    /// The port lines the CIA sees, for `U64Io`'s U64II_KEYB_JOY (S36).
    pub fn joy_lines(&self) -> Arc<[AtomicU8; 2]> {
        self.joy_lines.clone()
    }

    /// Host RESTORE key, ORed into the NMI line (S14 §6).
    pub fn set_restore(&mut self, held: bool) {
        self.restore = held;
        self.apply_nmi();
    }

    /// The C64 frame, None without a backend and while the core is absent (S41 §5).
    pub fn frame(&self) -> Option<C64Frame> {
        self.backend().map(|b| b.frame())
    }

    /// The attached C64's frame counter, or 0 with no C64 (S24 §4).
    pub fn frame_counter(&self) -> u64 {
        self.backend.as_ref().map_or(0, |b| b.frame_counter())
    }

    /// Turn the attached C64's audio-stream tap on or off (S24 §1 M3).
    pub fn set_stream_audio(&mut self, on: bool) {
        if let Some(b) = &mut self.backend {
            b.set_stream_audio(on);
        }
    }

    /// Samples the attached C64 collected for the audio stream.
    pub fn take_stream_audio(&mut self) -> Vec<i16> {
        self.backend.as_mut().map_or_else(Vec::new, |b| b.take_stream_audio())
    }

    fn sync(&mut self, now: u64) {
        // S48: the C64 runs on with left SHIFT as the lock holds it now.
        self.apply_shift();
        // S41 §5: an absent core has no clock.
        if self.core_absent {
            return;
        }
        if self.trx.is_some() {
            self.trx_sync(now);
            return;
        }
        if let Some(b) = &mut self.backend {
            if now > self.synced {
                b.advance_to(now);
                self.synced = now;
            }
        }
    }

    /// S37 phase B: [`Self::sync`] with `--trx-io`. The block's writes to registers of the C64's clock (GATE_CTRL,
    /// CAP_CTRL, STOP_POS, SB_LOAD, page 2) take effect at their clocks, in order (S40 §3); the pause and the session
    /// follow the lines; after the run the VIC frame count goes to the block, and when frames ended the newest is
    /// captured into the still (§5.5).
    fn trx_sync(&mut self, now: u64) {
        let Some(link) = self.trx.clone() else { return };
        if self.backend.is_none() {
            return;
        }
        let ops = std::mem::take(&mut trx::lock(&link).ops);
        for op in ops {
            if op.at > self.synced && op.at < now {
                self.trx_advance(op.at);
            }
            self.trx_op(op);
        }
        self.trx_update();
        if now <= self.synced {
            self.trx_live();
            self.trx_slot_publish();
            return;
        }
        self.trx_advance(now);
        let Some(b) = self.backend.as_deref_mut() else { return };
        let frames = b.frame_counter();
        let mut l = trx::lock(&link);
        if frames > l.frames && l.frames != 0 && l.still.on {
            let base = l.still.base & trx::DDR_ADDR_MASK;
            let lines = b.frame_lines();
            let ended = frames - l.frames;
            let slot = l.still.frames(ended, trx::still_complete(lines), trx::still_v60(lines));
            // The default base lies past UE2's 64 MB: nothing to write, so no frame to build.
            if (base as usize) < crate::bus::RAM_SIZE {
                let bytes = trx::still_window(&b.frame());
                self.still_out = Some((base + u32::from(slot) * trx::STILL_SLOT, bytes));
            }
        }
        l.frames = frames;
        l.frame_clocks = b.frame_clocks();
        drop(l);
        self.trx_live();
        self.trx_slot_publish();
    }

    /// Run the C64 up to `to`. A load `SB_LOAD` armed is taken first if the machine is not halted: this run's first
    /// edge opens the gate (c64_core.v:385-386). The engine's events of the run go to the model after it.
    fn trx_advance(&mut self, to: u64) {
        let Some(link) = self.trx.clone() else { return };
        {
            let mut l = trx::lock(&link);
            if l.sb.ldarm != 0 && !l.sb.halted {
                self.trx_load(&mut l);
            }
        }
        let Some(b) = self.backend.as_deref_mut() else { return };
        if to > self.synced {
            b.advance_to(to);
            self.synced = to;
        }
        self.trx_events();
        self.trx_dbg_follow();
    }

    /// The staged words load into the chips, and `SB_LOAD` reads 0 again.
    fn trx_load(&mut self, l: &mut trx::TrxLink) {
        let words = l.sb.load_words(l.sb.ldarm);
        l.sb.ldarm = 0;
        if let Some(b) = self.backend.as_deref_mut().filter(|_| !words.is_empty()) {
            b.sb_load(&words);
        }
    }

    /// A write of the C64's clock at its turn (trx_sys.v:310-346).
    fn trx_op(&mut self, op: trx::SysWrite) {
        let Some(link) = self.trx.clone() else { return };
        match op.off {
            trx::GATE_CTRL => self.trx_apply(op.v & trx::GATE_FRZ != 0),
            trx::CAP_CTRL => {
                trx::lock(&link).sb.cap_every = op.v as u8;
                self.trx_engine_cfg();
            }
            trx::STOP_POS => {
                let (arm, cycle, release) = (op.v & trx::POS_ARM != 0, (op.v & 0x3F) as u8, op.v & trx::POS_RELEASE != 0);
                {
                    let mut l = trx::lock(&link);
                    (l.sb.pos_arm, l.sb.pos_cyc) = (arm, cycle);
                    if release {
                        l.sb.pos_hold = false;
                    }
                }
                if let Some(b) = self.backend.as_deref_mut() {
                    b.set_stop_pos(arm.then_some(cycle));
                    if release {
                        b.release_pos();
                    }
                }
                self.trx_update();
            }
            o if o == trx::PAGE1 + trx::SB_LOAD => trx::lock(&link).sb.ldarm = (op.v & 0x1F) as u8,
            o if o == engine::PAGE2 + engine::AP_CMD => {
                // APPLY through the RAM's second port, logged by nothing (trx_engine.v:499-523, top.v:1299).
                let mut l = trx::lock(&link);
                if let (Some(job), Some(b)) = (l.engine.ap_jobs.pop_front(), self.backend.as_deref_mut()) {
                    l.engine.apply(job, |a, v| b.apply_ram(a, v));
                }
            }
            o if o & !0xFFF == engine::PAGE2 => {
                trx::lock(&link).engine.write(o & 0xFFF, op.v);
                self.trx_engine_cfg();
            }
            o if dbg::is_dbg(o) => self.trx_dbg_op(o, op.v),
            o if o == trx::PAGE5 + trx::LK_REQ => self.trx_lens(op.v),
            // S43: `trx_apply` hands them to the backend.
            o if o == trx::PAGE7 + trx::SLOT_CTRL || o == trx::RS8_BYPASS || o == trx::RS8_BYPASS + 1 => {
                self.trx_update()
            }
            _ => {}
        }
    }

    /// S39: a debug block write at its clock (trx_dbg.v:331-381). RUN and the steps are requests the session's end
    /// comes before: its commit list runs, then the hold goes or the step runs (S39 §3.6). The backend takes the
    /// configuration; a pause stops at once where the machine stands if that boundary qualifies.
    fn trx_dbg_op(&mut self, off: u32, v: u32) {
        let Some(link) = self.trx.clone() else { return };
        let (d, shut) = {
            let l = trx::lock(&link);
            (l.dbg.clone(), l.paused)
        };
        let act = dbg::lock(&d).write(off, v, shut);
        match act {
            Act::Run => {
                self.trx_dbg_release();
                dbg::lock(&d).release();
            }
            Act::Step(step) => {
                self.trx_dbg_release();
                dbg::lock(&d).start_step(step);
                // The gate opens: the session's block clears, a load SB_LOAD armed is taken (c64_core.v:385-386).
                self.trx_update();
                {
                    let mut l = trx::lock(&link);
                    if l.sb.ldarm != 0 {
                        self.trx_load(&mut l);
                    }
                }
                if let Some(b) = self.backend.as_deref_mut() {
                    b.dbg_step();
                }
            }
            Act::DrvStep(n) => {
                if let Some(b) = self.backend.as_deref_mut() {
                    b.dbg_drive_step(n);
                }
            }
            Act::DrvHold(hold) => {
                let mut m = dbg::lock(&d);
                m.drive.hold = hold;
                m.gen += 1;
            }
            Act::Owner(_) | Act::Pause { .. } | Act::None => {}
        }
        if let Some(b) = self.backend.as_deref_mut() {
            b.dbg_changed();
        }
        self.trx_events();
        self.trx_update();
    }

    /// The debugger's session ends before RUN or a step is taken (freeze_resp.v:219 `dbg_rel`): its list is written.
    fn trx_dbg_release(&mut self) {
        let Some(link) = self.trx.clone() else { return };
        let mut l = trx::lock(&link);
        let lines = Lines { dbg_rel: true, ..self.trx_lines(&l) };
        if let Some(b) = self.backend.as_deref_mut() {
            l.session.step(lines, b);
        }
    }

    /// S39 §3.7, the lens unit (freeze_resp.v:581-618, :750-795): a look at the cartridge model, or with REAL one bus
    /// cycle with the select forced, only while the machine is halted.
    fn trx_lens(&mut self, v: u32) {
        let Some(link) = self.trx.clone() else { return };
        let (addr, class, real) = (v as u16, (v >> 16 & 3) as u8, v & 1 << 18 != 0);
        let halted = trx::lock(&link).paused;
        let res = match self.backend.as_deref_mut() {
            _ if real && !halted => trx::LK_DONE | trx::LK_REFUSED | 0xFF,
            None => trx::LK_DONE | 0xFF,
            Some(b) => match b.cart_look(addr, class, real) {
                CartPeek::Hit(d) => trx::LK_DONE | trx::LK_HIT | if real { trx::LK_REAL } else { 0 } | u32::from(d),
                CartPeek::Miss => trx::LK_DONE | 0xFF,
                CartPeek::External => trx::LK_DONE | trx::LK_EXT | 0xFF,
            },
        };
        trx::lock(&link).lk_res = res;
    }

    /// What the engine wants of the C64's run now: the boundaries while the log or the capture cadence is on
    /// (c64_core.v:665), the memory writes while the log is on.
    fn trx_engine_cfg(&mut self) {
        let Some(link) = self.trx.clone() else { return };
        let cfg = {
            let l = trx::lock(&link);
            EngineCfg {
                boundaries: l.engine.on || l.sb.cap_every != 0,
                records: l.engine.on,
                trace: l.engine.on && l.engine.tr_en,
            }
        };
        if cfg != self.engine_cfg {
            self.engine_cfg = cfg;
            if let Some(b) = self.backend.as_deref_mut() {
                b.set_engine(cfg);
            }
        }
    }

    /// The engine's events since the last look, in order: the boundaries go to the capture model and make the
    /// engine's markers and blocks, the writes its records; a position hit halts.
    fn trx_events(&mut self) {
        let Some(link) = self.trx.clone() else { return };
        let Some(b) = self.backend.as_deref_mut() else { return };
        let events = b.take_tap();
        if events.is_empty() {
            return;
        }
        let mut hit = false;
        {
            let mut l = trx::lock(&link);
            let l = &mut *l;
            for ev in events {
                match ev {
                    TapEvent::Snap(snap) => {
                        let bd = l.sb.snap(&snap);
                        // F2 counts the snap's edge: the fetch after the boundary (c64_core.v:652, trx_engine.v:360).
                        l.engine.boundary(bd, snap.cycle + 1, snap.x, snap.line, snap.intg, &l.sb);
                    }
                    TapEvent::Line16 { cycle, x } => {
                        let bd = l.sb.line16(l.engine.on);
                        l.engine.boundary(bd, cycle, x, 16, false, &l.sb);
                    }
                    TapEvent::PosHit => {
                        l.sb.pos_hit();
                        hit = true;
                    }
                    ev => l.engine.tap(&ev),
                }
            }
        }
        if hit {
            self.trx_update();
        }
    }

    /// S39: the debugger's hold changed on the run (a stop): the halt, the shadows, the session follow.
    fn trx_dbg_follow(&mut self) {
        let Some(link) = self.trx.clone() else { return };
        let held = dbg::lock(&trx::lock(&link).dbg).holds();
        if held != self.dbg_held {
            self.trx_update();
        }
    }

    /// The live words 1.3-1.5, and while the machine is halted the shadows: they follow it (c64_core.v:647).
    fn trx_live(&mut self) {
        let (Some(link), Some(b)) = (self.trx.clone(), self.backend.as_deref()) else { return };
        let mut l = trx::lock(&link);
        l.sb.live = b.sb_live();
        // IPC_SET (trx_dbg.v:301-306): the IB state the app set after a redirect, until the machine moves.
        let set = dbg::lock(&l.dbg).ipc_set;
        if let Some((ipc, op, ib)) = set {
            l.sb.live[0] = u32::from(ib) << 24 | u32::from(op) << 16 | u32::from(ipc);
        }
    }

    /// While the machine is halted the shadows follow it: after an access that may have changed a chip.
    fn trx_follow(&mut self) {
        let (Some(link), Some(b)) = (self.trx.clone(), self.backend.as_deref()) else { return };
        let mut l = trx::lock(&link);
        if l.sb.halted {
            l.sb.shadow = b.sb_shadow();
        }
        drop(l);
        self.trx_live();
    }

    /// A window access that is a bus cycle (no MEMONLY, no session): while the machine is halted it is the edge that
    /// opens the gate for one cycle, which takes a load `SB_LOAD` armed (c64_core.v:356-357, :385).
    fn trx_bus_cycle(&mut self, mem_only: bool) {
        let Some(link) = self.trx.clone().filter(|_| !mem_only) else { return };
        let mut l = trx::lock(&link);
        if l.sb.ldarm != 0 && l.sb.halted {
            self.trx_load(&mut l);
        }
    }

    /// After a window access: its engine events, and the shadows when it may have changed a chip.
    fn trx_after_window(&mut self, mem_only: bool) {
        if self.trx.is_none() {
            return;
        }
        self.trx_events();
        self.trx_dbg_follow();
        if !mem_only {
            self.trx_follow();
        }
        self.trx_slot_publish();
    }

    /// S37 phase B: the lines as the session sees them; S39: OWNER and the debugger's stop and hold.
    fn trx_lines(&self, l: &trx::TrxLink) -> Lines {
        let d = dbg::lock(&l.dbg);
        Lines {
            frz: l.frz,
            stop: self.stop,
            ultimax: self.mode & MODE_ULTIMAX != 0,
            reset: self.reset_held(),
            owner: d.own,
            dbg_stop: d.holds(),
            dbg_hold: d.hold,
            dbg_rel: false,
        }
    }

    /// S37 phase B: after the lines changed, the pause (`GATE_CTRL` FRZ with C64_STOP, no reset held) goes to the
    /// backend, and the session starts or ends (its commit list runs).
    fn trx_update(&mut self) {
        if let Some(link) = &self.trx {
            let frz = trx::lock(link).frz;
            self.trx_apply(frz);
        }
    }

    /// [`Self::trx_update`] with FRZ as `frz`. The machine is halted by the pause, the position hold or the
    /// debugger's hold (`c64_halted`): a halt start raises `IRQ_CAUSE` b0 and b3 and loads the shadows
    /// (c64_core.v:675-688, top.v:1317). OWNER masks C64_STOP for the pause and the 6510's stop (top.v:1073-1074,
    /// :1238); the mute keeps the raw bit (top.v:1059).
    fn trx_apply(&mut self, frz: bool) {
        let Some(link) = self.trx.clone() else { return };
        let mut l = trx::lock(&link);
        l.frz = frz;
        let lines = self.trx_lines(&l);
        l.fw_stop = self.stop;
        let Some(b) = self.backend.as_deref_mut() else { return };
        let cpu_stop = self.stop && !lines.owner;
        if cpu_stop != self.cpu_stopped {
            self.cpu_stopped = cpu_stop;
            b.set_stopped(cpu_stop);
        }
        if lines.paused() != self.paused {
            self.paused = lines.paused();
            b.set_paused(self.paused);
        }
        self.dbg_held = lines.dbg_stop;
        let halted = self.paused || l.sb.pos_hold || lines.dbg_stop;
        if halted != l.paused {
            l.paused = halted;
            if halted {
                l.pause_starts += 1;
            }
        }
        if l.sb.set_halted(halted) {
            l.sb.shadow = b.sb_shadow();
            l.sb.live = b.sb_live();
        }
        // top.v:1059 `c64_mute <= c64_halted | app_s2[1]`: the halt, or C64_STOP alone.
        let muted = halted || lines.stop;
        if muted != self.muted {
            self.muted = muted;
            b.set_muted(muted);
        }
        l.session.step(lines, b);
        // S43: the block's settings the backend holds, after an FPGA reset too; then the slot as it stands now.
        if self.slot_wr_en != Some(l.slot_wr_en) {
            self.slot_wr_en = Some(l.slot_wr_en);
            b.set_slot_wr_en(l.slot_wr_en);
        }
        for (u, &on) in l.rs8_bypass.iter().enumerate() {
            if self.sid_bypass[u] != Some(on) {
                self.sid_bypass[u] = Some(on);
                b.set_sid_bypass(u, on);
            }
        }
        l.slot_status = b.slot_status();
    }

    /// S43: SLOT_STATUS as the backend's slot stands now, for the block's page 7.
    fn trx_slot_publish(&self) {
        if let (Some(link), Some(b)) = (&self.trx, self.backend.as_deref()) {
            trx::lock(link).slot_status = b.slot_status();
        }
    }

    /// S37 phase B: a window access in a freeze session, answered by the session (`None` outside one, and for
    /// mem-only accesses, which go to the RAM's second port as before).
    ///
    /// S39 (t21-p4 df6d71c, ultimate_sys.vhd:918-930): in the debugger's session without C64_STOP only the D page
    /// reaches the C64 side as the session's answer; the rest of the window is the RAM's second port, as without a
    /// stop.
    fn session_access(&mut self, addr: u16, write: Option<u8>, mem_only: bool) -> Option<u8> {
        let link = self.trx.clone().filter(|_| !mem_only)?;
        let mut l = trx::lock(&link);
        if !l.session.active {
            return None;
        }
        let lines = self.trx_lines(&l);
        let b = self.backend.as_deref_mut()?;
        if l.session.dbg && !self.stop && addr >> 12 != 0xD {
            return Some(match write {
                Some(val) => {
                    b.dma_write(addr, val, true);
                    val
                }
                None => b.dma_read(addr, true),
            });
        }
        Some(match write {
            Some(val) => {
                l.session.write(addr, val, lines, b);
                val
            }
            None => l.session.read(addr, lines, b),
        })
    }

    /// C64_DMA_MEMONLY bit 0 (core config +3, a host register on the TRX bitstream).
    pub fn mem_only(&self) -> bool {
        self.latch.mem_only
    }

    fn cart_get(&self, off: u32) -> u8 {
        match (off & 0x0F, &self.backend) {
            (MODE, _) => self.mode,
            // 00 §2 C12/C17, 10 H1-H3: STOP reads req | req<<1. HAS_STOPPED follows the request at once, so
            // `hard_stop`'s `while(!(C64_STOP & 2));` (c64.cc:405) and the forced poll in `stop()`
            // (c64.cc:490-497) never spin, and a released stop reads 0 (c64.cc:1449).
            (STOP, _) => u8::from(self.stop) * 0x03,
            // 10 H4: RESET sense follows the held reset; with `--trx-io` also the ESP32's hold (`core_reset_req`, top.v
            // :562; S42).
            (CLOCK_DETECT, Some(_)) if self.reset_held() => CD_PHI2_DETECT | CD_RESET_SENSE,
            // S41 §5: an absent core has no cartridge to be active.
            (CARTRIDGE_KILL, Some(b)) if !self.core_absent => u8::from(b.cart_active()),
            (r, _) => self.cart.get(r),
        }
    }

    fn cart_write(&mut self, reg: u32, val: u8, ram: &[u8]) {
        match reg {
            // cart_slot_registers.vhd: bit2 asserts reset, else bit3 releases it, else bits 1/4 set ULTIMAX/NMI.
            MODE => {
                let (old, before) = (self.mode, self.reset_held());
                if val & MODE_RESET != 0 {
                    self.mode |= MODE_RESET;
                } else if val & MODE_UNRESET != 0 {
                    self.mode &= !MODE_RESET;
                } else {
                    self.mode = (self.mode & MODE_RESET) | (val & (MODE_ULTIMAX | MODE_NMI));
                }
                let changed = old ^ self.mode;
                self.reset_changed(before, ram);
                if let Some(b) = &mut self.backend {
                    if changed & MODE_ULTIMAX != 0 {
                        b.set_ultimax(self.mode & MODE_ULTIMAX != 0);
                    }
                }
                if changed & MODE_NMI != 0 {
                    self.apply_nmi();
                }
                self.trx_update();
            }
            STOP => {
                self.stop = val & 1 != 0;
                if let Some(b) = self.backend.as_mut().filter(|_| self.trx.is_none()) {
                    // With `--trx-io` `trx_apply` stops the 6510, OWNER masking C64_STOP (top.v:1238).
                    b.set_stopped(self.stop);
                    // A stopped C64 is silent on every bitstream (Alex, 2026-10-04); with `--trx-io` `trx_apply`
                    // does it as top.v:1059 does.
                    if self.trx.is_none() && self.stop != self.muted {
                        self.muted = self.stop;
                        b.set_muted(self.stop);
                    }
                }
                self.trx_update();
            }
            CARTRIDGE_KILL => {
                let (cart_type, rom) = (self.cart.get(CARTRIDGE_TYPE), self.cart_rom);
                if let Some(b) = &mut self.backend {
                    if val & KILL_CART != 0 {
                        b.kill_cart();
                    }
                    if val & KILL_FORCE != 0 {
                        b.set_cart(cart_type, cart_rom(ram, rom));
                    }
                }
            }
            // While the reset is held the cart logic takes the type on every clock (all_carts_v5.vhd:182-184), so a type
            // written then counts even if another follows before the release: `start_cartridge` writes 0 first
            // (c64.cc:1177-1178), which drops `freezer_ena` (213-214) and puts the freezer back to idle
            // (freezer.vhd:95-99). Without this a cart frozen before stays frozen in the next one.
            CARTRIDGE_TYPE => {
                self.cart.set(reg, val);
                let rom = self.cart_rom;
                let held = self.reset_held();
                if let Some(b) = self.backend.as_mut().filter(|_| held) {
                    b.set_cart(val, cart_rom(ram, rom));
                }
            }
            // REU: both stay the latches the FPGA reads back, and the backend gets the value the latch took — the
            // size first, which is the order the firmware writes them in (c64.cc:315-317, docs/status/reu.md).
            REU_SIZE => {
                self.cart.set(reg, val);
                self.latch.reu_size = self.cart.get(REU_SIZE);
                let size_kb = reu_size_kb(self.latch.reu_size);
                if let Some(b) = &mut self.backend {
                    b.set_reu_size_kb(size_kb);
                }
            }
            REU_ENABLE => {
                self.cart.set(reg, val);
                let on = self.cart.get(REU_ENABLE) & 0x01 != 0;
                self.latch.reu_enable = on;
                if let Some(b) = &mut self.backend {
                    b.set_reu_enabled(on);
                }
            }
            // C64_SAMPLER_ENABLE: the latch stands, because the firmware reads it back and prints it as `Sampler: %b`
            // in both cart-init lines (c64.cc:1290-1291, 1386-1387); the backend maps or unmaps the C64 window.
            SAMPLER_ENABLE => {
                self.cart.set(reg, val);
                let on = self.cart.get(SAMPLER_ENABLE) & 0x01 != 0;
                self.latch.sampler = on;
                if let Some(b) = &mut self.backend {
                    b.set_sampler_enabled(on);
                }
            }
            r => self.cart.set(r, val),
        }
    }

    fn matrix_write(&mut self, reg: u32, val: u8) {
        self.matrix.set(reg, val);
        if reg < 8 {
            let rows = std::array::from_fn(|i| self.matrix.get(i as u32));
            if let Some(b) = &mut self.backend {
                b.set_matrix_keyb(rows);
            }
        } else if reg == MATRIX_RESTORE {
            self.apply_nmi();
        } else if reg == MATRIX_FREEZE {
            if let Some(b) = &mut self.backend {
                b.set_freeze_button(val != 0);
            }
        }
    }

    fn core_write(&mut self, reg: u32, val: u8) {
        self.core.set(reg, val);
        self.core_written[reg as usize & 0xFF] = true;
        match reg {
            DMA_MEMONLY => self.latch.mem_only = val & 0x01 != 0,
            JOY1_SWOUT | JOY2_SWOUT => self.latch.swout[(reg - JOY1_SWOUT) as usize] = self.core.get(reg),
            _ => {}
        }
        // W4-SID: the SID decode (SIDx/EMUSIDx BASE, MASK, EN, WAVES, SPLIT) is the backend's (S14 §W4-SID).
        if let Some(b) = &mut self.backend {
            b.core_config_write(reg as u8, val);
        }
        match reg {
            JOY1_SWOUT | JOY2_SWOUT => self.apply_joysticks(),
            _ => {}
        }
        // S43: C64_BUS_INTERNAL/EXTERNAL take effect at once while the machine is paused or in reset.
        self.trx_slot_publish();
        // S45 §4: the MultiCore host's mode controller takes the System Mode from C64_VIDEOFORMAT (mode_ctl.v
        // `fmt_mode`; `v60`: 65 cycles per line), and the mode request follows it.
        if reg == VIDEOFORMAT {
            if let Some(link) = &self.trx {
                if let Some(m) = trx::lock(link).mode.as_mut() {
                    let (v60, ntsc) = (val & VIDEOFORMAT_65 != 0, val & VIDEOFORMAT_NTSC != 0);
                    m.set_system(v60, v60 != ntsc);
                }
            }
        }
    }

    /// Which drive a window offset belongs to (0 = A, 1 = B) and the offset in its window.
    fn drive_window_of(off: u32) -> (u8, u32) {
        let rel = off - DRIVE_A;
        ((rel / DRIVE_WINDOW) as u8, rel % DRIVE_WINDOW)
    }

    fn rom_window(off: u32) -> (C64Rom, u32) {
        match off {
            BASIC..KERNAL => (C64Rom::Basic, off - BASIC),
            KERNAL..CHAR => (C64Rom::Kernal, off - KERNAL),
            _ => (C64Rom::Char, off - CHAR),
        }
    }

    /// Wired AND of the physical stick and the firmware's software output on each port (S36).
    fn apply_joysticks(&mut self) {
        let lines = [self.latch.swout[0] & self.joysticks[0], self.latch.swout[1] & self.joysticks[1]];
        for (cell, v) in self.joy_lines.iter().zip(lines) {
            cell.store(v, Ordering::Relaxed);
        }
        if let Some(b) = &mut self.backend {
            b.set_joystick(1, lines[0]);
            b.set_joystick(2, lines[1]);
        }
    }

    /// Lend guest DDR to the backend for this access: its cartridge logic reads and writes cart ROM and RAM there
    /// (W4-CART, `C64Backend::lend_ddr`). An access that lends takes it back with [`Self::return_ddr`] before it
    /// returns and uses `ctx.ram` in between for reads only.
    fn lend_ddr(&mut self, ctx: &mut IoCtx) {
        if let Some(b) = &mut self.backend {
            b.lend_ddr(Some(&mut *ctx.ram));
        }
    }

    fn return_ddr(&mut self, ram: &mut [u8]) {
        if let Some(b) = &mut self.backend {
            b.lend_ddr(None);
        }
        // S40: the engine's records below 64 MB, the same way.
        if let Some(link) = &self.trx {
            for (a, v) in std::mem::take(&mut trx::lock(link).engine.guest_out) {
                if let Some(slot) = ram.get_mut(a as usize) {
                    *slot = v;
                }
            }
        }
        // S37: the still capture writes guest DDR, once the backend holds none of it; bytes past its end are dropped.
        if let Some((addr, bytes)) = self.still_out.take() {
            let start = (addr as usize).min(ram.len());
            let n = bytes.len().min(ram.len() - start);
            ram[start..start + n].copy_from_slice(&bytes[..n]);
        }
        // CARTSLOT: every access that lends DDR may have run the C64 or reached its cartridges.
        self.refresh_cart_detect();
    }

    fn apply_nmi(&mut self) {
        let level = self.mode & MODE_NMI != 0 || self.matrix.get(MATRIX_RESTORE) != 0 || self.restore;
        if let Some(b) = &mut self.backend {
            b.set_nmi(level);
        }
    }

    /// UCI: whether the backend serves the block. Without one the window stays the T0 table (S15).
    fn has_uci(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.has_uci())
    }

    /// S30: whether the backend has the IEC processor. Without one the window stays the T0 table.
    fn has_iec(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.has_iec())
    }

    /// Ultimate Audio: whether the backend serves the sampler. Without one the window reads 0 and swallows writes,
    /// which is what the firmware's reset writes need (S16 §3.2).
    fn has_sampler(&self) -> bool {
        self.backend.as_ref().is_some_and(|b| b.has_sampler())
    }

    /// The UCI's lines into the ITU, after anything that may have run the C64 or reached the block (S15 §3):
    /// low bit 4 is the firmware IRQ level, recomputed every time; low bit 7 is the C64-reset edge and high IRQ 6
    /// the unlock, both taken from the block's event queue. Without a UCI nothing is driven, as before.
    fn update_uci(&mut self, ctx: &mut IoCtx) {
        self.update_wd_irqs(ctx);
        let Some(b) = self.backend.as_mut().filter(|b| b.has_uci()) else { return };
        let irq = b.uci_irq();
        let events = b.uci_take_events();
        ctx.irq.set_level(UCI_IRQ_BIT, irq);
        if events.c64_reset {
            ctx.irq.pulse(C64_RESET_IRQ_BIT);
        }
        if events.unlock {
            ctx.irq.set_high(UNLOCK_IRQ_HIGH_BIT, true);
        }
    }
}

impl C64Port {
    /// S31: a 1581 controller's command FIFO is ITU high IRQ 1 (drive A) or 2 (drive B), a level (wd177x.vhd `io_irq`,
    /// wd177x.cc:63). Taken after everything that may have run the drives or popped a FIFO.
    fn update_wd_irqs(&mut self, ctx: &mut IoCtx) {
        let units = if self.trx.is_some() { 1 } else { 2 };
        for unit in 0..units {
            let irq = self.backend.as_mut().and_then(|b| b.drive(unit)).is_some_and(|d| d.wd_irq());
            ctx.irq.set_high(WD_IRQ_HIGH_BIT + unit, irq);
        }
    }
}

/// The first 16 K of the cart ROM area of DDR.
fn cart_rom(ram: &[u8], rom: CartRom) -> &[u8] {
    &ram[rom.base..rom.base + CART_ROM_SIZE]
}

impl IoDevice for C64Port {
    fn name(&self) -> &'static str {
        "c64"
    }

    fn read8(&mut self, off: u32, ctx: &mut IoCtx) -> u8 {
        match off {
            CART..=CART_END | MATRIX..=MATRIX_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let val = self.peek8(off);
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                val
            }
            // S48: C64_VOICE_ADSR, the envelopes as of this instruction: the C64 runs up to it, and the backend clocks
            // its SIDs there. 0 without a C64 and while the core is absent.
            VOICE_ADSR..=VOICE_ADSR_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let val = self.backend_mut().map_or(0, |b| b.voice_envelope((off - VOICE_ADSR) as u8));
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                val
            }
            DMA..=DMA_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let (addr, mem_only) = ((off - DMA) as u16, self.mem_only());
                let val = match self.session_access(addr, None, mem_only) {
                    Some(val) => val,
                    None => {
                        self.trx_bus_cycle(mem_only);
                        match &mut self.backend {
                            Some(b) => b.dma_read(addr, mem_only),
                            None => self.dma.read(addr),
                        }
                    }
                };
                self.trx_after_window(mem_only);
                self.return_ddr(ctx.ram);
                ctx.stall += time::DMA_BYTE_CLOCKS;
                self.update_uci(ctx);
                val
            }
            // UCI: the block is C64-side state, so the C64 runs up to this instruction first, as the cart registers
            // do. `uci_read` itself has no side effects (S15 §3).
            UCI..=UCI_END if self.has_uci() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let val = self.backend.as_ref().map_or(0, |b| b.uci_read((off - UCI) as u16));
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                val
            }
            // S30: the engine runs on the C64's clock, so the C64 runs up to this instruction first. A read of the up
            // FIFO takes the entry.
            IEC..=IEC_END if self.has_iec() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let val = self.backend.as_mut().map_or(0, |b| b.iec_read((off - IEC) as u16));
                self.return_ddr(ctx.ram);
                val
            }
            // Ultimate Audio: the voices read guest DDR, so the lease is held across the call as it is for UCI, and
            // `sampler_read` has no side effects — reading a status never clears a latch (S16 §2.1).
            SAMPLER..=SAMPLER_END if self.has_sampler() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let val = self.backend.as_ref().map_or(0, |b| b.sampler_read((off - SAMPLER) as u16));
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                val
            }
            // W4-DRIVE, S27: drives A and B.
            DRIVE_A..=DRIVES_END => {
                // W4-CART: the sync may run the C64, whose cartridge reads DDR; the lease ends before DriveRegs uses ctx.
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                let (unit, rel) = Self::drive_window_of(off);
                let drive = self.backend.as_mut().and_then(|b| b.drive(unit));
                self.drives[usize::from(unit)].read(rel, ctx, drive)
            }
            _ => self.peek8(off),
        }
    }

    fn write8(&mut self, off: u32, val: u8, ctx: &mut IoCtx) {
        match off {
            CART..=CART_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                self.cart_write(off & 0x0F, val, ctx.ram);
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
            }
            DMA..=DMA_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                let (addr, mem_only) = ((off - DMA) as u16, self.mem_only());
                if self.session_access(addr, Some(val), mem_only).is_none() {
                    self.trx_bus_cycle(mem_only);
                    match &mut self.backend {
                        Some(b) => b.dma_write(addr, val, mem_only),
                        None => self.dma.mem[usize::from(addr)] = val,
                    }
                }
                self.trx_after_window(mem_only);
                self.return_ddr(ctx.ram);
                // UCI: `unlock_irq` acks high IRQ 6 with `C64_POKE(0xD038, 0)`; the ITU has no ack register of its
                // own, so this write is the only thing that drops the source (u64_config.cc:1012-1014, 02 H8).
                if addr == UNLOCK_ACK_ADDR && val == 0 && self.has_uci() {
                    ctx.irq.set_high(UNLOCK_IRQ_HIGH_BIT, false);
                }
                ctx.stall += time::DMA_BYTE_CLOCKS;
                self.update_uci(ctx);
            }
            // UCI, when the backend has the block.
            UCI..=UCI_END if self.has_uci() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                if let Some(b) = &mut self.backend {
                    b.uci_write((off - UCI) as u16, val);
                }
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
            }
            UCI..=UCI_END => self.uci.set(off - UCI, val),
            IEC..=IEC_END if self.has_iec() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                if let Some(b) = &mut self.backend {
                    b.iec_write((off - IEC) as u16, val);
                }
                self.return_ddr(ctx.ram);
            }
            IEC..=IEC_END => self.iec.set(off - IEC, val),
            // Ultimate Audio. Without the block the window swallows the write, as the old stub did: the firmware
            // clears the voices on every C64 reset whether or not the FPGA has a sampler (12 Region A).
            SAMPLER..=SAMPLER_END if self.has_sampler() => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                if let Some(b) = &mut self.backend {
                    b.sampler_write((off - SAMPLER) as u16, val);
                }
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
            }
            MATRIX..=MATRIX_END => {
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                self.matrix_write(off - MATRIX, val);
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
            }
            EEPROM..=EEPROM_END => {
                if let Some(b) = &mut self.backend {
                    b.eeprom_write((off - EEPROM) as u16, val);
                }
            }
            // UltiSID: like the core config, the gains need no sync; they apply from the backend's next samples on.
            MIXER..=MIXER_END => {
                if let Some(b) = self.backend.as_mut().filter(|_| off - MIXER < MIXER_BYTES) {
                    b.mixer_write((off - MIXER) as u8, val);
                }
            }
            CORE..=CORE_END => self.core_write(off - CORE, val),
            PALETTE..=PALETTE_END => {
                if let Some(b) = self.backend.as_mut().filter(|_| off - PALETTE < PALETTE_RGB_SIZE) {
                    b.set_palette_byte((off - PALETTE) as u8, val);
                }
            }
            BASIC..=CHAR_END => {
                let (rom, rel) = Self::rom_window(off);
                match &mut self.backend {
                    Some(b) => b.rom_write(rom, rel as u16, val),
                    None => self.roms[rom as usize].set(rel, val),
                }
            }
            // W4-DRIVE, S27: drives A and B.
            DRIVE_A..=DRIVES_END => {
                // W4-CART: the sync may run the C64, whose cartridge reads DDR; the lease ends before DriveRegs uses ctx.
                self.lend_ddr(ctx);
                self.sync(ctx.now);
                self.return_ddr(ctx.ram);
                self.update_uci(ctx);
                let (unit, rel) = Self::drive_window_of(off);
                let drive = self.backend.as_mut().and_then(|b| b.drive(unit));
                self.drives[usize::from(unit)].write(rel, val, ctx, drive);
                self.update_wd_irqs(ctx);
            }
            _ => {}
        }
    }

    fn peek8(&self, off: u32) -> u8 {
        match off {
            CART..=CART_END => self.cart_get(off),
            DMA..=DMA_END => {
                let addr = (off - DMA) as u16;
                match &self.backend {
                    Some(b) => b.dma_peek(addr),
                    None => self.dma.peek(addr),
                }
            }
            MATRIX..=MATRIX_END => self.matrix.get(off - MATRIX),
            // S48: as the SIDs were last clocked; 0 without a C64 and while the core is absent.
            VOICE_ADSR..=VOICE_ADSR_END => {
                self.backend().map_or(0, |b| b.voice_envelope_peek((off - VOICE_ADSR) as u8))
            }
            CORE..=CORE_END => self.core.get(off - CORE),
            // Without a backend the window reads 0: EEPROM not dirty (10 T0).
            EEPROM..=EEPROM_END => self.backend.as_ref().map_or(0, |b| b.eeprom_read((off - EEPROM) as u16)),
            // UCI: `uci_read` is side-effect free, so a peek is the same read (S15 §3).
            UCI..=UCI_END => match self.backend.as_ref().filter(|b| b.has_uci()) {
                Some(b) => b.uci_read((off - UCI) as u16),
                None => self.uci.get(off - UCI),
            },
            IEC..=IEC_END => match self.backend.as_ref().filter(|b| b.has_iec()) {
                Some(b) => b.iec_peek((off - IEC) as u16),
                None => self.iec.get(off - IEC),
            },
            // Ultimate Audio: `sampler_read` is side-effect free, so a peek is the same read (S16 §3.1).
            SAMPLER..=SAMPLER_END => self.backend.as_ref().filter(|b| b.has_sampler()).map_or(0, |b| b.sampler_read((off - SAMPLER) as u16)),
            BASIC..=CHAR_END => {
                let (rom, rel) = Self::rom_window(off);
                match &self.backend {
                    Some(b) => b.rom_read(rom, rel as u16),
                    None => self.roms[rom as usize].get(rel),
                }
            }
            // W4-DRIVE, S27: drives A and B.
            DRIVE_A..=DRIVES_END => {
                let (unit, rel) = Self::drive_window_of(off);
                self.drives[usize::from(unit)].peek(rel)
            }
            // The palette (u64_config.cc:2724-2763) and the mixers (1333-1334) are write-only.
            _ => 0,
        }
    }

    /// The periodic sync; with `--trx-io` also the first register write of the C64's clock the block queued (S40
    /// §3): the port takes it before the firmware's next instruction, so a read after it sees its effect, as the
    /// block's own sequencing has it.
    fn next_event(&self) -> Option<u64> {
        self.backend.as_ref().filter(|_| !self.core_absent)?;
        let periodic = self.synced + SYNC_PERIOD;
        let op = self.trx.as_ref().and_then(|l| trx::lock(l).ops.first().map(|op| op.at));
        // S42: the ESP32's reset hold starts and ends at its clock.
        let esp = self.esp.as_ref().and_then(|e| e.reset_edge(self.esp_reset, self.synced));
        // S43: the end of the port's reset stretch.
        let port = self.port_reset.then_some(self.port_reset_until);
        Some([op, esp, port].into_iter().flatten().fold(periodic, u64::min))
    }

    fn tick(&mut self, ctx: &mut IoCtx) {
        self.lend_ddr(ctx);
        self.sync(ctx.now);
        self.follow_esp_reset(ctx.now, ctx.ram);
        self.follow_port_reset(ctx.now, ctx.ram);
        self.return_ddr(ctx.ram);
        self.update_uci(ctx);
        // W4-DRIVE, S27: carry the drives' writes into DDR.
        for unit in 0..2u8 {
            let drive = self.backend.as_mut().and_then(|b| b.drive(unit));
            self.drives[usize::from(unit)].tick(ctx, drive);
        }
    }

    /// Power-on register state; an attached backend stays attached, keys held on the keyboard stay held, and so does
    /// `--trx-io` (S37), which is the bitstream's, not a register's. The
    /// backend's own UCI block is not reset here either: only the FPGA system reset clears it
    /// (command_protocol.vhd:292-306), which on TRX64 is `Machine::new` (Spec 852 §2). An absent core stays absent
    /// (S41 §5).
    fn reset(&mut self) {
        let (backend, synced, keys, cart_detect) = (self.backend.take(), self.synced, self.dma.keys, self.cart_detect.take());
        let (link, paused, core_absent) = (self.trx.take(), self.paused, self.core_absent);
        let (esp, esp_reset, shift) = (self.esp.take(), self.esp_reset, self.shift.clone());
        *self = C64Port::new();
        // S42: the ESP32's hold is the top level's, which this reset does not touch. S48: so is the keyboard, with the
        // left SHIFT the C64 holds.
        (self.esp, self.esp_reset, self.shift) = (esp, esp_reset, shift);
        (self.backend, self.synced, self.dma.keys, self.cart_detect) = (backend, synced, keys, cart_detect);
        self.core_absent = core_absent;
        // The backend keeps a pause until the next sync takes it away (C64_STOP is 0 now).
        self.paused = paused;
        if let Some(link) = link {
            // S40: the position hold and the engine's wishes are the block's, which resets with it.
            if let Some(b) = &mut self.backend {
                b.set_stop_pos(None);
                b.release_pos();
                b.set_engine(EngineCfg::default());
            }
            self.set_trx_io(link);
        }
    }

    crate::impl_as_any!();
}

pub fn install(map: &mut IoMap, _cfg: &MachineConfig) {
    let port = map.devices.len();
    map.devices.push(Box::new(C64Port::new()));
    for (off, size) in WINDOWS {
        map.map_origin(IO_BASE + off, size, port, IO_BASE);
    }
    // Legacy U2 SID_BASE and its filter RAM at +0x800: no compiled user (12 Region C).
    add_table(map, 0x1004_2000, 0x1000, "legacy-sid", &[]);
    // CART_TIMING_BASE == COPPER_BASE (00 §1c M2): developer bus measurement only (c64.cc:1793-1852).
    add_table(map, 0x1004_6000, 0x800, "cart-timing", &[]);
    // C64_PLD_ACC: `release_ownership` reads 0x10181000/01 and writes 0x10181010/11 (00 §2 C32).
    add_table(map, 0x1018_1000, 0x100, "c64-pld", RAM_PAGE);
    // U64_DEBUG_REGISTER: REST / socket read-back (route_machine.cc:462-490).
    add_table(map, 0x1018_1800, 0x100, "u64-debug", RAM_PAGE);
    // C64_GLYPH: defined, no compiled user.
    add_table(map, 0x1018_2000, 0x200, "c64-glyph", &[]);
    // C64_SID_BASE: UltiSID filter curves at +0x1000/+0x1800, write-only (u64_config.cc:1259-1298).
    add_table(map, 0x1018_4000, 0x2000, "ultisid", &[]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::RAM_SIZE;
    use crate::c64host::mock::{self, Call, Mock};
    use crate::c64host::UciEvents;
    use crate::devices::board::rig::{cfg, Rig};
    use crate::irq::IrqState;

    const MODE_ADDR: u32 = 0x1004_0000;
    const STOP_ADDR: u32 = 0x1004_0001;
    const STOP_MODE: u32 = 0x1004_0002;
    const CLOCK_DETECT_ADDR: u32 = 0x1004_0003;
    const TYPE_ADDR: u32 = 0x1004_0005;
    const KILL_ADDR: u32 = 0x1004_0006;
    const DMA_ADDR: u32 = 0x1005_0000;
    const REU_ENABLE_ADDR: u32 = 0x1004_0008;
    const REU_SIZE_ADDR: u32 = 0x1004_0009;
    const MATRIX_ADDR: u32 = 0x1010_0300;
    const CORE_ADDR: u32 = 0x1018_0000;
    const UCI_ADDR: u32 = 0x1004_4000;

    /// Moved here from devices/iec.rs with the UCI window: without a backend that has the block, 0x10044000 is the
    /// T0 table (00 §2 A5, 11 H6/H7/H14).
    #[test]
    fn a5_uci_buffer_bases() {
        let mut rig = Rig::new(install);
        // CommandInterface ctor (command_intf.cc:44-53).
        rig.w8(UCI_ADDR, 0x47);
        rig.w8(UCI_ADDR + 2, 0x87);
        assert_eq!([4, 5, 6, 7, 8, 9].map(|o| rig.r8(UCI_ADDR + o)), [0x00, 0x6F, 0x70, 0xDF, 0xE0, 0xFF]);
        assert_eq!((rig.r8(UCI_ADDR + 2), rig.r8(UCI_ADDR + 3)), (0, 0), "11 H7/H14");
        assert_eq!(rig.r8(UCI_ADDR), 0x46);
        // C3: IRQ mask clear at UCI task start, ISR mask set (command_intf.cc:85-96,117-118).
        assert_eq!(rig.r8(UCI_ADDR + 0x0B), 0x07);
        rig.w8(UCI_ADDR + 0x05, 0x07);
        assert_eq!(rig.r8(UCI_ADDR + 0x0B), 0x00);
        rig.w8(UCI_ADDR + 0x04, 0x05);
        assert_eq!(rig.r8(UCI_ADDR + 0x0B), 0x05);
        assert_eq!(rig.r8(UCI_ADDR + 0x04), 0x00);
        // Bus ID write does not enable the slot.
        rig.w8(UCI_ADDR + 0x01, 0x8B);
        assert_eq!(rig.r8(UCI_ADDR + 0x01), 0);
        rig.w8(UCI_ADDR + 0x01, 0x01);
        assert_eq!(rig.r8(UCI_ADDR + 0x01), 1);
        rig.w32(UCI_ADDR + 0xB80, 0x1234_5678);
        assert_eq!(rig.r32(UCI_ADDR + 0xB80), 0x1234_5678);
    }

    #[test]
    fn c12_stop_ack_immediate() {
        let mut rig = Rig::new(install);
        // C64 ctor (c64.cc:147-148), then hard_stop (c64.cc:399-409).
        rig.w8(STOP_MODE, 2);
        rig.w8(MODE_ADDR, 0);
        assert_eq!(rig.r8(STOP_ADDR) & 0x02, 0);
        rig.w8(STOP_ADDR, 1);
        assert_eq!(rig.r8(STOP_ADDR), 0x03);
        assert_eq!(rig.r8(STOP_MODE), 2);
        // resume (c64.cc:589-596).
        rig.w8(STOP_ADDR, 0);
        assert_eq!(rig.r8(STOP_ADDR), 0);
        // address(3:0) decode repeats the registers.
        rig.w8(0x1004_0011, 1);
        assert_eq!(rig.r8(STOP_ADDR), 0x03);
    }

    #[test]
    fn c14_clock_detect() {
        let mut rig = Rig::new(install);
        rig.w8(MODE_ADDR, 0x08);
        assert_eq!(rig.r8(CLOCK_DETECT_ADDR), 0x01);
        assert_eq!(rig.r8(CLOCK_DETECT_ADDR) & 0x10, 0);
        rig.w8(CLOCK_DETECT_ADDR, 0xFF);
        assert_eq!(rig.r8(CLOCK_DETECT_ADDR), 0x01);
    }

    #[test]
    fn c30_cart_latches() {
        let mut rig = Rig::new(install);
        rig.w8(MODE_ADDR, 0x04);
        assert_eq!(rig.r8(MODE_ADDR), 0x04);
        rig.w8(MODE_ADDR, 0x02);
        assert_eq!(rig.r8(MODE_ADDR), 0x06, "ULTIMAX set while reset is held");
        rig.w8(MODE_ADDR, 0x08);
        assert_eq!(rig.r8(MODE_ADDR), 0x02);
        rig.w8(MODE_ADDR, 0x10);
        assert_eq!(rig.r8(MODE_ADDR), 0x10);
        rig.w8(MODE_ADDR, 0x00);
        assert_eq!(rig.r8(MODE_ADDR), 0x00);
        assert_eq!(rig.r8(0x1004_0009), 0x07, "REU_SIZE reset");
        assert_eq!(rig.r8(0x1004_000C), 0x01, "PHI2_EDGE_RECOVER reset");
        rig.w8(TYPE_ADDR, 0x41);
        rig.w8(KILL_ADDR, 0x02);
        rig.w8(0x1004_000A, 0xFF);
        rig.w8(0x1004_000D, 0x03);
        assert_eq!(rig.r8(TYPE_ADDR), 0x41);
        assert_eq!(rig.r8(KILL_ADDR), 0, "CARTRIDGE_ACTIVE");
        assert_eq!(rig.r8(0x1004_000A), 0);
        assert_eq!(rig.r8(0x1004_000D), 0x01);
    }

    /// REU: `C64_REU_SIZE` 0..7 is the firmware's `reu_size` table (c64.cc:60).
    #[test]
    fn reu_size_is_the_firmware_table() {
        assert_eq!([0, 1, 2, 3, 4, 5, 6, 7].map(reu_size_kb), [128, 256, 512, 1024, 2048, 4096, 8192, 16384]);
        assert_eq!(reu_size_kb(0xFF), 16384, "the register is three bits (CART_REGS latches it with mask 0x07)");
    }

    /// REU: both registers reach the backend, in the order `set_emulation_flags` writes them — enable cleared, size,
    /// enable set (c64.cc:309-318) — and both still read back as the latches the FPGA has (docs/status/reu.md).
    #[test]
    fn reu_enable_and_size_reach_the_backend() {
        let mut b = Bench::new();
        assert_eq!(b.r8(REU_SIZE_ADDR), 0x07, "C64_REU_SIZE resets to 16 MB");
        assert_eq!(b.r8(REU_ENABLE_ADDR), 0x00, "and the REU is off");
        assert!(!b.mock.reu_attached());

        b.w8(REU_ENABLE_ADDR, 0);
        b.w8(REU_SIZE_ADDR, 2);
        b.w8(REU_ENABLE_ADDR, 1);
        assert_eq!(b.mock.take(), [Call::Reu(false), Call::ReuSize(512), Call::Reu(true)]);
        assert_eq!(*b.mock.reu.borrow(), Some(512), "a 512 KB REU is on the port");
        assert_eq!((b.r8(REU_SIZE_ADDR), b.r8(REU_ENABLE_ADDR)), (2, 1), "read-back is the latch");

        // The size moves under a running REU without taking it off the port (TRX64 Spec 854 D4).
        b.w8(REU_SIZE_ADDR, 7);
        assert_eq!(b.mock.take(), [Call::ReuSize(16384)]);
        assert_eq!(*b.mock.reu.borrow(), Some(16384), "still attached, now 16 MB");

        // Only bits 2:0 of the size and bit 0 of the enable are latched, so those are what the backend is told.
        b.w8(REU_SIZE_ADDR, 0xF8);
        assert_eq!((b.r8(REU_SIZE_ADDR), b.mock.take()), (0, vec![Call::ReuSize(128)]));
        b.w8(REU_ENABLE_ADDR, 0xFE);
        assert_eq!((b.r8(REU_ENABLE_ADDR), b.mock.take()), (0, vec![Call::Reu(false)]));
        assert!(!b.mock.reu_attached(), "off the port again");
    }

    #[test]
    fn c16_d012_reaches_ff() {
        let mut rig = Rig::new(install);
        let reads = (1..=u32::from(RASTER_LINES)).find(|_| rig.r8(DMA_ADDR + 0xD012) == 0xFF);
        assert_eq!(reads, Some(255));
        assert_eq!(rig.r8(DMA_ADDR + 0xD011) & 0x80, 0);
        assert!((0..RASTER_LINES).map(|_| rig.r8(DMA_ADDR + 0xD012)).any(|v| v == 0xFF), "wraps and comes back");
        let port = rig.map.get::<C64Port>().unwrap();
        assert_eq!(port.peek8(DMA + 0xD012), port.peek8(DMA + 0xD012), "peek does not advance");
        // Lines 256..311 set $D011 bit7; the written low bits stay.
        rig.w8(DMA_ADDR + 0xD011, 0x1B);
        while rig.r8(DMA_ADDR + 0xD012) != 0x00 {}
        assert_eq!(rig.r8(DMA_ADDR + 0xD011), 0x9B);
        assert_eq!(rig.r8(DMA_ADDR + 0xD019), 0);
    }

    #[test]
    fn c18_dc01_stable() {
        let mut rig = Rig::new(install);
        // Boot hotkey (u64_config.cc:950-952, keyboard_c64.cc:124-125).
        rig.w8(DMA_ADDR + 0xDC02, 0xFF);
        rig.w8(DMA_ADDR + 0xDC03, 0x00);
        rig.w8(DMA_ADDR + 0xDC00, 0x00);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFF);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), rig.r8(DMA_ADDR + 0xDC01));
        rig.w8(DMA_ADDR + 0xDC00, 0xFF);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC00), 0xFF);
        // SID probes read 0; RAM elsewhere reads back.
        rig.w8(DMA_ADDR + 0xD41D, b'S');
        assert_eq!([0xD400, 0xD401, 0xD41B, 0xD41C, 0xD51B].map(|a| rig.r8(DMA_ADDR + a)), [0; 5]);
        rig.w32(DMA_ADDR + 0x0800, 0xDEAD_BEEF);
        assert_eq!(rig.r32(DMA_ADDR + 0x0800), 0xDEAD_BEEF);
    }

    #[test]
    fn c19_matrix_wasd_32bit_store() {
        let mut rig = Rig::new(install);
        rig.w32(0x1010_030B, 0x0403_0201);
        assert_eq!([0x30B, 0x30C, 0x30D, 0x30E].map(|o| rig.r8(0x1010_0000 + o)), [1, 2, 3, 4]);
    }

    #[test]
    fn h10_cia1_port_b_scans_the_keyboard() {
        let mut rig = Rig::new(install);
        // `Keyboard_C64::scan` (keyboard_c64.cc:231-243): all rows, then one row at a time.
        rig.w8(DMA_ADDR + 0xDC00, 0x00);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFF, "no key");
        // Y is matrix (3,1) (keymap_normal, keyboard_c64.cc:27-36).
        rig.map.get_mut::<C64Port>().unwrap().set_key(3, 1, true);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFD, "all rows selected");
        rig.w8(DMA_ADDR + 0xDC00, 0xF7);
        assert_eq!((rig.r8(DMA_ADDR + 0xDC01), rig.r8(DMA_ADDR + 0xDC01)), (0xFD, 0xFD), "row 3, stable");
        assert_eq!(rig.map.get::<C64Port>().unwrap().dma_peek(0xDC01), 0xFD, "dma_peek sees the same");
        rig.w8(DMA_ADDR + 0xDC00, 0xFE);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFF, "row 0");
        assert_eq!(rig.r8(DMA_ADDR + 0xDC00), 0xFF, "port A still reads no joystick (H11)");
        rig.map.get_mut::<C64Port>().unwrap().reset();
        rig.w8(DMA_ADDR + 0xDC00, 0x00);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFD, "a held key survives a reset");
        rig.map.get_mut::<C64Port>().unwrap().set_key(3, 1, false);
        rig.map.get_mut::<C64Port>().unwrap().set_key(8, 0, true);
        assert_eq!(rig.r8(DMA_ADDR + 0xDC01), 0xFF, "released; positions outside the matrix are ignored");
    }

    #[test]
    fn m8_rom_window_readback() {
        let mut rig = Rig::new(install);
        for (base, len) in [(0x1018_8000, 0x2000), (0x1018_A000, 0x2000), (0x1018_C000, 0x1000)] {
            rig.w32(base, 0x0403_0201);
            rig.w8(base + len - 1, 0xA5);
            assert_eq!(rig.r32(base), 0x0403_0201);
            assert_eq!(rig.r8(base + len - 1), 0xA5);
        }
    }

    #[test]
    fn c30_core_config_latches() {
        let mut rig = Rig::new(install);
        assert_eq!(rig.r8(0x1018_0010), CORE_VERSION);
        rig.w8(0x1018_0010, 0x77);
        assert_eq!(rig.r8(0x1018_0010), CORE_VERSION);
        // VIDEOFORMAT (u64_memory_backend.cc:241), DMA_MEMONLY save/restore (c64.cc:728,828), BUS_INTERNAL r-m-w.
        for off in [0x01, 0x03, 0x2B] {
            rig.w8(0x1018_0000 + off, 0x2B);
            assert_eq!(rig.r8(0x1018_0000 + off), 0x2B);
        }
        rig.w8(0x1018_0080, 0x33);
        assert_eq!(rig.r8(0x1018_0080), 0, "VOICE_ADSR");
        rig.w8(0x1018_1010, 0x5A);
        assert_eq!(rig.r8(0x1018_1010), 0x5A, "PLD");
        rig.w8(0x1018_0800, 0x5A);
        assert_eq!(rig.r8(0x1018_0800), 0, "palette is write-only");
    }

    /// S16: the firmware window at `SAMPLER_BASE`. Without a block it is RAZ/WI, which is what it was before — the
    /// firmware clears the voices on every C64 reset whether or not the FPGA has a sampler.
    #[test]
    fn sampler_window_follows_the_backend() {
        const SAMPLER_ADDR: u32 = 0x1004_8000;
        let mut b = Bench::new();
        b.w8(SAMPLER_ADDR, 0xFF);
        assert_eq!(b.r8(SAMPLER_ADDR), 0, "no block: the window swallows writes and reads 0");
        assert_eq!(b.r8(SAMPLER_ADDR + 1), 0, "not even a version byte");
        assert_eq!(b.mock.take(), [], "and nothing reaches the backend");

        *b.mock.sampler.borrow_mut() = Some(mock::Sampler::default());
        b.w8(SAMPLER_ADDR + 0x0E, 0x01);
        b.w8(SAMPLER_ADDR + 0x0F, 0x18);
        assert_eq!(b.mock.take(), [Call::Sampler(0x0E, 0x01), Call::Sampler(0x0F, 0x18)]);
        assert_eq!(b.mock.sampler.borrow().as_ref().unwrap().regs[0x0E], 0x01, "the rate's high byte, MSB first");

        // Only bit 0 of the offset is decoded: even is the IRQ status vector, odd the version constant.
        b.mock.sampler.borrow_mut().as_mut().unwrap().status = 0x05;
        assert_eq!(b.r8(SAMPLER_ADDR), 0x05);
        assert_eq!(b.r8(SAMPLER_ADDR + 0xE0), 0x05, "every even offset is the same vector");
        assert_eq!(b.r8(SAMPLER_ADDR + 1), 0x10, "every odd one the version");
        assert_eq!(b.r8(SAMPLER_ADDR + 0x0D), 0x10);
        // A peek is the same read: `sampler_read` clears no latch.
        assert_eq!(b.port().peek8(SAMPLER + 0x0D), 0x10);
        assert_eq!(b.port().peek8(SAMPLER + 0x0C), 0x05);
        // 256 bytes aliased over 8 K (`sampler_regs.vhd:58,90`).
        assert_eq!(b.r8(SAMPLER_ADDR + 0x1FFF), 0x10);
    }

    /// UltiSID: the first twenty bytes of the mixer page reach the backend; the rest swallows writes; all of it reads 0.
    #[test]
    fn mixer_writes_reach_the_backend() {
        const MIXER_ADDR: u32 = 0x1010_0500;
        let mut b = Bench::new();
        b.mock.take();
        b.w8(MIXER_ADDR, 0x5A);
        b.w8(MIXER_ADDR + 0x13, 0x04);
        b.w8(MIXER_ADDR + 0x14, 0x77);
        b.w8(MIXER_ADDR + 0x40, 0x55);
        let calls = [Call::Mixer(0x00, 0x5A), Call::Mixer(0x13, 0x04)];
        assert_eq!(b.mock.take(), calls, "no sync, and the speaker mixer stays a sink");
        for off in [0x00, 0x13, 0x14, 0x40, 0xFF] {
            assert_eq!(b.r8(MIXER_ADDR + off), 0, "write-only: {off:#x}");
        }
        assert_eq!(b.mock.take(), [], "a read reaches nothing");
    }

    /// C64_SAMPLER_ENABLE keeps its latch, because the firmware reads it back and prints it as `Sampler: %b`
    /// (c64.cc:1290-1291), and the backend hears every write.
    #[test]
    fn the_sampler_enable_latch_reaches_the_backend() {
        const SAMPLER_ENABLE_ADDR: u32 = 0x1004_000E;
        let mut b = Bench::new();
        assert_eq!(b.r8(SAMPLER_ENABLE_ADDR), 0, "cleared at the start of set_emulation_flags");
        b.mock.take();
        b.w8(SAMPLER_ENABLE_ADDR, 0x01);
        assert_eq!(b.r8(SAMPLER_ENABLE_ADDR), 0x01, "the read-back the firmware prints");
        assert_eq!(b.mock.take(), [Call::SamplerEnable(true)]);
        b.w8(SAMPLER_ENABLE_ADDR, 0xFE);
        assert_eq!(b.r8(SAMPLER_ENABLE_ADDR), 0, "one bit wide");
        assert_eq!(b.mock.take(), [Call::SamplerEnable(false)]);
    }

    #[test]
    fn install_maps_one_port_with_absolute_offsets() {
        let mut map = IoMap::new();
        install(&mut map, &cfg());
        let port = map.resolve(0x1004_0000).unwrap().0;
        for (off, size) in WINDOWS {
            assert_eq!(map.resolve(IO_BASE + off), Some((port, off)));
            assert_eq!(map.resolve(IO_BASE + off + size - 1), Some((port, off + size - 1)));
        }
        assert_eq!(map.devices[port].name(), "c64");
        assert_ne!(map.resolve(0x1018_1000).unwrap().0, port, "PLD stays a table");
    }

    /// The installed windows with a mock backend, a full-size DDR and a settable clock.
    struct Bench {
        map: IoMap,
        irq: IrqState,
        ram: Vec<u8>,
        console: Vec<u8>,
        now: u64,
        mock: Mock,
    }

    impl Bench {
        fn new() -> Self {
            let mut map = IoMap::new();
            install(&mut map, &cfg());
            let mock = Mock::default();
            map.get_mut::<C64Port>().unwrap().attach(Box::new(mock.clone()), 0);
            assert_eq!(mock.take(), [Call::CartRom(CartRom::LARGE), Call::Advance(0)], "attach anchors the clock");
            Bench { map, irq: IrqState::new(), ram: vec![0; RAM_SIZE], console: Vec::new(), now: 0, mock }
        }

        fn with_ctx<R>(&mut self, addr: u32, f: impl FnOnce(&mut dyn IoDevice, u32, &mut IoCtx) -> R) -> R {
            let (dev, off) = self.map.resolve(addr).expect("mapped");
            let mut ctx =
                IoCtx { stall: 0, now: self.now, pc: 0, ram: &mut self.ram, irq: &mut self.irq, console: &mut self.console };
            f(self.map.devices[dev].as_mut(), off, &mut ctx)
        }

        fn r8(&mut self, addr: u32) -> u8 {
            self.with_ctx(addr, |dev, off, ctx| dev.read8(off, ctx))
        }

        fn w8(&mut self, addr: u32, val: u8) {
            self.with_ctx(addr, |dev, off, ctx| dev.write8(off, val, ctx));
        }

        fn port(&mut self) -> &mut C64Port {
            self.map.get_mut::<C64Port>().unwrap()
        }

        /// The wait state one access charged.
        fn stall_of(&mut self, addr: u32, write: bool) -> u64 {
            self.with_ctx(addr, |dev, off, ctx| {
                if write {
                    dev.write8(off, 0, ctx);
                } else {
                    dev.read8(off, ctx);
                }
                ctx.stall
            })
        }
    }

    /// A byte through the C64 memory window is a DMA cycle on the C64's bus and costs the firmware what it costs
    /// the device (`time::DMA_BYTE_CLOCKS`, measured at 3.26 us per byte on a C64 Ultimate). The registers beside
    /// it answer in their own cycle and charge nothing.
    #[test]
    fn the_dma_window_charges_what_a_bus_cycle_costs() {
        let mut b = Bench::new();
        assert_eq!(b.stall_of(DMA_ADDR + 0x0400, false), time::DMA_BYTE_CLOCKS, "a DMA read waits");
        assert_eq!(b.stall_of(DMA_ADDR + 0x0400, true), time::DMA_BYTE_CLOCKS, "and so does a DMA write");
        assert_eq!(b.stall_of(STOP_ADDR, false), 0, "a register of the port itself does not");
        assert_eq!(b.stall_of(CORE_ADDR + 0x03, true), 0);
    }

    #[test]
    fn backend_syncs_to_the_access_clock_first() {
        let mut b = Bench::new();
        assert_eq!(b.port().next_event(), Some(SYNC_PERIOD));
        b.now = 250;
        assert_eq!(b.r8(STOP_ADDR), 0);
        b.w8(DMA_ADDR + 0xD020, 0x0E);
        assert_eq!(b.mock.take(), [Call::Advance(250), Call::DmaWrite(0xD020, 0x0E, false)], "one sync per clock");
        b.w8(CORE_ADDR + 0x03, 1);
        b.now = 300;
        assert_eq!(b.r8(DMA_ADDR + 0x0801), !0x01);
        b.w8(STOP_ADDR, 1);
        b.w8(MATRIX_ADDR + 0x20, 0);
        assert_eq!(b.mock.take(), [Call::Advance(300), Call::DmaRead(0x0801, true), Call::Stopped(true)]);
        b.now = 400;
        b.w8(MATRIX_ADDR + 0x20, 0);
        assert_eq!(b.r8(STOP_ADDR), 0x03, "HAS_STOPPED at once");
        assert_eq!(b.port().peek8(DMA + 0xD012), !0x12, "peek reaches the backend");
        assert_eq!(b.mock.take(), [Call::Advance(400)]);
        assert_eq!(b.port().next_event(), Some(400 + SYNC_PERIOD));
        b.now = 400 + SYNC_PERIOD;
        b.with_ctx(STOP_ADDR, |dev, _, ctx| dev.tick(ctx));
        assert_eq!(b.mock.take(), [Call::Advance(400 + SYNC_PERIOD)]);
        b.w8(CORE_ADDR + 0x03, 0);
        b.w8(0x1018_8001, 0xA9);
        assert_eq!(b.r8(0x1018_A123), 0x23, "ROM windows read the backend");
        assert_eq!(b.mock.take(), [Call::RomWrite(C64Rom::Basic, 1, 0xA9)], "no sync for core config and ROMs");
    }

    /// W4-SID: core config writes reach the backend, unsynced, and stay latched.
    #[test]
    fn core_config_writes_reach_the_backend() {
        let mut b = Bench::new();
        b.w8(CORE_ADDR + 0x08, 0x40);
        b.w8(CORE_ADDR + 0x11, 1);
        assert_eq!(*b.mock.core.borrow(), [(0x08, 0x40), (0x11, 1)]);
        assert_eq!(b.r8(CORE_ADDR + 0x08), 0x40, "still a latch");
        assert!(b.mock.take().is_empty(), "no sync");
    }

    #[test]
    fn mode_edges_drive_reset_ultimax_and_nmi() {
        let mut b = Bench::new();
        b.w8(TYPE_ADDR, 0x41);
        (b.ram[CartRom::LARGE.base], b.ram[CartRom::LARGE.base + CART_ROM_SIZE - 1]) = (0x09, 0xC3);
        b.w8(MODE_ADDR, 0x04);
        assert_eq!(b.r8(CLOCK_DETECT_ADDR), 0x11, "RESET sense while held");
        b.w8(MODE_ADDR, 0x04);
        b.w8(MODE_ADDR, 0x02);
        assert_eq!(b.mock.take(), [Call::Reset(true), Call::Ultimax(true)]);
        b.w8(MODE_ADDR, 0x08);
        assert_eq!(b.r8(CLOCK_DETECT_ADDR), 0x01);
        assert_eq!(b.mock.take(), [Call::Cart(0x41, 0x09, 0xC3, CART_ROM_SIZE), Call::Reset(false)]);
        b.w8(MODE_ADDR, 0x10);
        b.w8(MODE_ADDR, 0x00);
        assert_eq!(b.mock.take(), [Call::Ultimax(false), Call::Nmi(true), Call::Nmi(false)]);
        // MATRIX_KEYB[9] and the host RESTORE key share the line.
        b.w8(MATRIX_ADDR + 9, 1);
        b.port().set_restore(true);
        b.w8(MATRIX_ADDR + 9, 0);
        b.port().set_restore(false);
        assert_eq!(b.mock.take(), [Call::Nmi(true), Call::Nmi(true), Call::Nmi(true), Call::Nmi(false)]);
    }

    /// `start_cartridge` writes type 0 under the reset, then the new type (c64.cc:1177-1178, 1281): both reach the
    /// cart logic, so type 0 can idle the freezer (freezer.vhd:95-99) before the new cart comes up.
    #[test]
    fn a_type_written_under_reset_reaches_the_cart_logic() {
        let mut b = Bench::new();
        (b.ram[CartRom::LARGE.base], b.ram[CartRom::LARGE.base + CART_ROM_SIZE - 1]) = (0x09, 0xC3);
        b.w8(TYPE_ADDR, 0x1B);
        assert!(b.mock.take().is_empty(), "no reset held: the type waits for the release");
        b.w8(MODE_ADDR, 0x04);
        b.w8(TYPE_ADDR, 0x00);
        b.w8(TYPE_ADDR, 0x1C);
        b.w8(MODE_ADDR, 0x08);
        assert_eq!(
            b.mock.take(),
            [
                Call::Reset(true),
                Call::Cart(0x00, 0x09, 0xC3, CART_ROM_SIZE),
                Call::Cart(0x1C, 0x09, 0xC3, CART_ROM_SIZE),
                Call::Cart(0x1C, 0x09, 0xC3, CART_ROM_SIZE),
                Call::Reset(false),
            ]
        );
    }

    #[test]
    fn kill_strobes_and_active() {
        let mut b = Bench::new();
        b.ram[CartRom::LARGE.base] = 0x55;
        b.w8(TYPE_ADDR, 0x01);
        b.w8(KILL_ADDR, 0x02);
        b.w8(KILL_ADDR, 0x01);
        assert_eq!(b.mock.take(), [Call::Cart(0x01, 0x55, 0x00, CART_ROM_SIZE), Call::Kill]);
        assert_eq!(b.r8(KILL_ADDR), 0);
        *b.mock.active.borrow_mut() = true;
        assert_eq!(b.r8(KILL_ADDR), 1, "CARTRIDGE_ACTIVE from the backend");
        assert_eq!(b.r8(TYPE_ADDR), 0x01);
    }

    /// Firmware before 3.15 keeps the cartridge ROM at 0x00F00000 (docs/status/carts.md, "Cartridge ROM in DDR").
    #[test]
    fn the_cart_rom_is_read_where_this_firmware_puts_it() {
        let mut b = Bench::new();
        b.port().set_cart_rom(CartRom::SMALL);
        (b.ram[CartRom::SMALL.base], b.ram[CartRom::SMALL.base + CART_ROM_SIZE - 1]) = (0x09, 0xC3);
        b.w8(TYPE_ADDR, 0x41);
        b.w8(KILL_ADDR, 0x02);
        assert_eq!(b.mock.take(), [Call::CartRom(CartRom::SMALL), Call::Cart(0x41, 0x09, 0xC3, CART_ROM_SIZE)]);
    }

    #[test]
    fn ddr_is_lent_per_access_and_eeprom_and_freeze_reach_the_backend() {
        let mut b = Bench::new();
        b.w8(TYPE_ADDR, 0x48);
        b.w8(MODE_ADDR, 0x04);
        b.w8(DMA_ADDR + 0x8000, 1);
        assert_eq!(b.r8(DMA_ADDR + 0x8000), 0xFF);
        b.w8(MATRIX_ADDR + MATRIX_FREEZE, 1);
        b.now = SYNC_PERIOD;
        b.with_ctx(STOP_ADDR, |dev, _, ctx| dev.tick(ctx));
        b.w8(0x1004_C800, 0x12);
        assert_eq!((b.r8(0x1004_C801), b.r8(0x1004_CFFF)), (0x01 ^ 0xA5, 0xFF ^ 0xA5), "offsets from 0x1004C000");
        assert_eq!(
            b.mock.take(),
            [
                Call::Reset(true),
                Call::DmaWrite(0x8000, 1, false),
                Call::DmaRead(0x8000, false),
                Call::Freeze(true),
                Call::Advance(SYNC_PERIOD),
                Call::Eeprom(0x800, 0x12),
            ]
        );
        let lent = Some(RAM_SIZE);
        assert_eq!(b.mock.leases.borrow()[2..], [lent, lent, lent, lent, lent, None], "EEPROM needs no DDR");
        assert_eq!(*b.mock.ddr.borrow(), None, "taken back after every access");
        assert_eq!(C64Port::new().peek8(EEPROM), 0, "T0: not dirty");
    }

    /// UCI (S15 §3): with a block behind the backend the firmware window is the backend's, and its lines drive ITU
    /// low bit 4 (the firmware IRQ, a level), low bit 7 (C64 reset, an edge) and high IRQ 6 (unlock).
    #[test]
    fn uci_window_and_itu_bits_follow_the_backend() {
        let mut b = Bench::new();
        assert_eq!(b.r8(UCI_ADDR + 0x06), 0x70, "no block: the T0 table still answers");
        *b.mock.uci.borrow_mut() = Some(mock::Uci::default());

        // Registers and the 2 K RAM go to the block; a peek is the same read, because `uci_read` has no side effects.
        b.w8(UCI_ADDR + 0x01, 0x47);
        b.w8(UCI_ADDR + 0x800, 0x5A);
        assert_eq!((b.r8(UCI_ADDR + 0x01), b.r8(UCI_ADDR + 0x800)), (0x47, 0x5A));
        assert_eq!(b.port().peek8(UCI + 0x800), 0x5A);
        assert_eq!(b.r8(UCI_ADDR + 0x06), 0, "the T0 table is out of the way");
        assert_eq!(b.mock.take(), [Call::Uci(0x01, 0x47), Call::Uci(0x800, 0x5A)]);

        // Low bit 4 is a level, recomputed after every access.
        b.irq.mask = 0x90;
        b.mock.uci.borrow_mut().as_mut().unwrap().irq = true;
        b.r8(UCI_ADDR + 0x03);
        assert_eq!(b.irq.active() & 0x10, 0x10);
        b.mock.uci.borrow_mut().as_mut().unwrap().irq = false;
        b.r8(UCI_ADDR + 0x03);
        assert_eq!(b.irq.active() & 0x10, 0, "a level source follows its line");

        // The events reach the ITU on the next sync, here the periodic tick.
        b.mock.uci.borrow_mut().as_mut().unwrap().events = UciEvents { c64_reset: true, unlock: true };
        b.now = SYNC_PERIOD;
        b.with_ctx(STOP_ADDR, |dev, _, ctx| dev.tick(ctx));
        assert_eq!(b.irq.active() & 0x80, 0x80, "low bit 7 latched by the C64 reset edge");
        assert_eq!(b.irq.high_src & 1 << 6, 1 << 6, "high IRQ 6 on the unlock");
        assert_eq!(b.mock.take(), [Call::Advance(SYNC_PERIOD)]);
        // `unlock_irq` acks the source with `C64_POKE(0xD038, 0)` (u64_config.cc:1012-1014); the ITU has none.
        b.w8(DMA_ADDR + 0xD038, 0);
        assert_eq!(b.irq.high_src & 1 << 6, 0);
        b.irq.clear(0x80);
        assert_eq!(b.irq.active(), 0, "one edge per reset");

        // Without a block nothing is driven and the T0 table is back.
        *b.mock.uci.borrow_mut() = None;
        b.r8(UCI_ADDR + 0x03);
        assert_eq!(b.r8(UCI_ADDR + 0x06), 0x70);
    }

    #[test]
    fn palette_matrix_keys_and_joysticks_reach_the_backend() {
        let mut b = Bench::new();
        b.w8(0x1018_0805, 0xEF);
        b.w8(0x1018_0C05, 0x12);
        b.w8(MATRIX_ADDR + 3, 0x10);
        for (i, byte) in 0x0403_0201u32.to_le_bytes().into_iter().enumerate() {
            b.w8(MATRIX_ADDR + 0x0B + i as u32, byte);
        }
        b.port().set_key(7, 7, true);
        b.port().set_joystick(2, 0xEF);
        b.w8(CORE_ADDR + JOY2_SWOUT, 0xFE);
        b.w8(CORE_ADDR + JOY1_SWOUT, 0xE0 | 0x0B);
        b.port().set_joystick(1, 0xF7);
        b.port().set_joystick(3, 0x00);
        let mut rows = [0; 8];
        rows[3] = 0x10;
        assert_eq!(
            b.mock.take(),
            [
                Call::Palette(5, 0xEF),
                Call::Matrix(rows),
                Call::Key(7, 7, true),
                Call::Joystick(1, 0xFF),
                Call::Joystick(2, 0xEF),
                Call::Joystick(1, 0xFF),
                Call::Joystick(2, 0xEE),
                Call::Joystick(1, 0xEB),
                Call::Joystick(2, 0xEE),
                Call::Joystick(1, 0xE3),
                Call::Joystick(2, 0xEE),
            ],
            "port 3 ignored"
        );
        let lines = b.port().joy_lines();
        assert_eq!([0, 1].map(|i| lines[i].load(Ordering::Relaxed)), [0xE3, 0xEE], "the wired AND, shared");
        assert_eq!(b.port().frame().map(|f| f.indices), Some(vec![1, 2]));
        assert_eq!(C64Port::new().frame(), None);
    }

    // ---- S37 phase B: the pause, the session and the still with `--trx-io` ----

    const TRX_ADDR: u32 = crate::devices::trx::BASE;

    impl Bench {
        /// The port and the TRX block, linked, with a mock C64 attached.
        fn trx() -> Self {
            let mut cfg = cfg();
            cfg.trx_io = crate::machine::TrxIo::On;
            let mut map = IoMap::new();
            install(&mut map, &cfg);
            crate::devices::trx::install(&mut map, &cfg);
            let mock = Mock::default();
            map.get_mut::<C64Port>().unwrap().attach(Box::new(mock.clone()), 0);
            mock.take();
            Bench { map, irq: IrqState::new(), ram: vec![0; RAM_SIZE], console: Vec::new(), now: 0, mock }
        }

        fn w32(&mut self, addr: u32, val: u32) {
            for (i, b) in val.to_le_bytes().into_iter().enumerate() {
                self.w8(addr + i as u32, b);
            }
        }

        fn r32(&mut self, addr: u32) -> u32 {
            u32::from_le_bytes(std::array::from_fn(|i| self.r8(addr + i as u32)))
        }

        /// The port's periodic sync at `now`.
        fn tick_at(&mut self, now: u64) {
            self.now = now;
            self.with_ctx(STOP_ADDR, |dev, _, ctx| dev.tick(ctx));
        }

        fn link(&mut self) -> Link {
            self.port().trx.clone().expect("linked")
        }
    }

    /// S39 phase A1: CAP_CTRL reads back at once and reaches the run at its clock; a capture at the snap loads the
    /// shadows the state bus reads, counts in CAP_STAT and raises IRQ_CAUSE b3; SB_DATA reads move SB_ADDR on.
    #[test]
    fn captures_load_the_state_bus() {
        use crate::c64host::{EngineCfg, Snap, TapEvent};
        use crate::devices::trx::{CAP_CTRL, CAP_STAT, IRQ_CAUSE, PAGE1, SB_ADDR, SB_DATA};
        let mut b = Bench::trx();
        b.w32(TRX_ADDR + CAP_CTRL, 1);
        assert_eq!(b.r32(TRX_ADDR + CAP_CTRL), 1, "reads back at once");
        assert!(b.mock.engine.borrow().is_empty(), "the run takes it at the next sync");
        b.tick_at(10);
        assert_eq!(*b.mock.engine.borrow(), [EngineCfg { boundaries: true, records: false, trace: false }]);
        let mut snap = Snap { cycle: 5, x: 103, line: 0, ..Snap::default() };
        snap.shadow.cpu = [0x0403_0201, 0x0122_E5CF, 0x0037_372F];
        snap.live = [0x0185_E5CF, 0x0403_0201, 0x22];
        b.mock.tap.borrow_mut().extend([TapEvent::Line16 { cycle: 1, x: 7 }, TapEvent::Snap(Box::new(snap))]);
        b.tick_at(20);
        assert_eq!(b.r32(TRX_ADDR + CAP_STAT), 1, "CAP_GEN 1, no frame without its snap");
        assert_eq!(b.r8(TRX_ADDR + IRQ_CAUSE) & 0x08, 0x08, "b3");
        b.w32(TRX_ADDR + PAGE1 + SB_ADDR, 1 << 7);
        let words: Vec<u32> = (0..6).map(|_| b.r32(TRX_ADDR + PAGE1 + SB_DATA)).collect();
        assert_eq!(words, [0x0403_0201, 0x0122_E5CF, 0x0037_372F, 0, 0, 0], "words 1.3-1.5 are the machine's now");
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_ADDR), 1 << 7 | 6, "a block read moved SB_ADDR on");
        b.w32(TRX_ADDR + CAP_CTRL, 0);
        b.tick_at(30);
        assert_eq!(b.mock.engine.borrow().last(), Some(&EngineCfg::default()), "no cadence: no boundaries");
    }

    /// S40 §6.3: STOP_POS arms the run; the hit holds the machine (GATE_CTRL b8/b9, IRQ_CAUSE b0, b3, the shadows
    /// follow it); staging is taken while it stands; SB_LOAD loads at the release; staging refused while running.
    #[test]
    fn the_stop_position_holds_and_the_load_comes_at_the_release() {
        use crate::c64host::TapEvent;
        use crate::devices::trx::{
            CAUSE_CAPTURE, CAUSE_STOP, GATE_CTRL, IRQ_CAUSE, PAGE1, POS_ARM, POS_RELEASE, SB_ADDR, SB_DATA, SB_LOAD,
            SB_STATUS, STOP_POS,
        };
        let mut b = Bench::trx();
        b.w32(TRX_ADDR + PAGE1 + SB_ADDR, 1 << 7 | 8);
        b.w32(TRX_ADDR + PAGE1 + SB_DATA, 0x11);
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_STATUS), 2, "refused while the machine runs");
        b.w32(TRX_ADDR + PAGE1 + SB_STATUS, 0);
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_STATUS), 0);
        b.w32(TRX_ADDR + STOP_POS, POS_ARM | 12);
        b.tick_at(10);
        assert_eq!(*b.mock.pos.borrow(), [Ok(Some(12))]);
        assert_eq!(b.r32(TRX_ADDR + STOP_POS), 0x10C, "armed at cycle 12");
        b.mock.shadow.borrow_mut().cpu[1] = 0x0122_E5D1;
        b.mock.tap.borrow_mut().push(TapEvent::PosHit);
        b.tick_at(20);
        assert_eq!(b.r32(TRX_ADDR + STOP_POS), 0x1_000C, "holding, the arm gone");
        assert_eq!(b.r32(TRX_ADDR + GATE_CTRL), 0x300, "halted, the gate shut");
        assert_eq!(b.r8(TRX_ADDR + IRQ_CAUSE) & (CAUSE_STOP | CAUSE_CAPTURE), CAUSE_STOP | CAUSE_CAPTURE);
        assert_eq!(b.mock.mutes.borrow().last(), Some(&true), "the halt mutes (top.v:1059)");
        b.w32(TRX_ADDR + PAGE1 + SB_ADDR, 1 << 7 | 1);
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_DATA), 0x0122_E5D1, "the shadows follow the halt");
        b.w32(TRX_ADDR + PAGE1 + SB_ADDR, 1 << 7 | 8);
        for k in 0..7 {
            b.w32(TRX_ADDR + PAGE1 + SB_DATA, 0x100 + k);
        }
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_STATUS), 1, "taken: frozen, no error");
        b.w32(TRX_ADDR + PAGE1 + SB_LOAD, 0x1A);
        b.tick_at(30);
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_LOAD), 0x1A, "armed until the gate opens");
        assert!(b.mock.loads.borrow().is_empty());
        b.w32(TRX_ADDR + STOP_POS, POS_RELEASE);
        b.tick_at(40);
        assert_eq!(b.mock.pos.borrow().last(), Some(&Err(())), "released");
        assert_eq!(b.r32(TRX_ADDR + GATE_CTRL), 0);
        assert_eq!(b.r32(TRX_ADDR + PAGE1 + SB_LOAD), 0, "the load is taken");
        let loads = b.mock.loads.borrow();
        assert_eq!(loads.len(), 1);
        assert_eq!(loads[0].cpu, Some([0x100, 0x101, 0x102, 0x103, 0x104, 0x105, 0x106]));
        assert_eq!(loads[0].cia, [Some([0; 12]), Some([0; 12])]);
    }

    /// S40: the app's start (`start_locked`): the log on asks the run for boundaries and records; the bridge's events
    /// become records and markers in order; COPY reads them into guest DDR at once; APPLY waits for the C64 side,
    /// which writes the old bytes through the RAM's second port, and raises IRQ_CAUSE b1.
    #[test]
    fn the_engine_logs_copies_and_applies() {
        use crate::c64host::{EngineCfg, Snap, TapEvent};
        use crate::devices::trx::{CAP_CTRL, CAUSE_ENGINE, IRQ_CAUSE};
        use crate::devices::trx_engine::*;
        let mut b = Bench::trx();
        let p2 = TRX_ADDR + PAGE2;
        b.w32(p2 + LOG_CTRL, 0);
        for s in 0..3u32 {
            b.w32(p2 + LOG_BASE + 0x10 * s, [0x700_0000, 0x600_0000, 0x5C0_0000][s as usize]);
            b.w32(p2 + LOG_MASK + 0x10 * s, [0xFF_FFFF, 0x7F_FFFF, 0x3F_FFFF][s as usize]);
        }
        b.w32(TRX_ADDR + CAP_CTRL, 1);
        b.w32(p2 + LOG_CTRL, 0x10F);
        assert_eq!(b.r32(p2 + LOG_STAT), 0, "the log goes on at the next sync");
        b.tick_at(10);
        assert_eq!(b.r32(p2 + LOG_STAT), 1);
        assert_eq!(b.mock.engine.borrow().last(), Some(&EngineCfg { boundaries: true, records: true, trace: false }));
        let ram = |addr: u16, old: u8, new: u8| TapEvent::Ram { addr, old, new, outside: false, cycle: 0 };
        let mut snap = Snap { cycle: 1000, x: 103, line: 0, ..Snap::default() };
        snap.shadow.cpu[1] = 0x0122_E5CF;
        b.mock.tap.borrow_mut().extend([
            TapEvent::Line16 { cycle: 10, x: 7 },
            ram(0x400, 0x20, 0x21),
            TapEvent::Snap(Box::new(snap)),
            ram(0x400, 0x21, 0x22),
            ram(0x401, 0x20, 0x01),
        ]);
        b.tick_at(20);
        assert_eq!([b.r32(p2 + LOG_CNT), b.r32(p2 + LOG_CNT + 0x10), b.r32(p2 + LOG_CNT + 0x20)], [3, 0, 35]);
        assert_eq!(b.r32(p2 + FRAME), 1);
        for off in [LOG_CTRL, LOG_BASE, LOG_MASK + 0x10, LOG_PUT_LO, CAP_TAB_LEN, ENG_SRC, ENG_ARG, AP_COUNT] {
            assert_eq!(b.r32(p2 + off), 0, "write-only {off:#05x} reads 0");
        }
        // The app's fetch of stream 2 into its bounce buffer.
        b.w32(p2 + ENG_SRC, 0x5C0_0000);
        b.w32(p2 + ENG_DST, 0x1000);
        b.w32(p2 + ENG_LEN, 0x40);
        b.w32(p2 + ENG_CMD, 1);
        assert_eq!(b.r32(p2 + ENG_CMD), 0, "done at once");
        let rec = |b: &Bench, n: usize| u64::from_le_bytes(b.ram[0x1000 + 8 * n..][..8].try_into().unwrap());
        assert_eq!(rec(&b, 0) >> 56, 0xF1);
        assert_eq!(rec(&b, 1), 0xF2 << 56 | 1001, "the count after the snap's edge");
        assert_eq!(rec(&b, 3), 0xF4 << 56 | 1, "one write before the snap");
        assert_eq!(rec(&b, 6) as u32, 0x0122_E5CF, "the block's third word: the PC");
        assert_eq!(b.r8(TRX_ADDR + IRQ_CAUSE) & CAUSE_ENGINE, CAUSE_ENGINE);
        // Undo of the two writes after the snap: newest first, old bytes, through the second port.
        b.mock.take();
        b.w32(p2 + AP_START, 2);
        b.w32(p2 + AP_COUNT, 2);
        b.w32(p2 + AP_CMD, 1);
        assert_eq!(b.r32(p2 + AP_CMD), 1, "busy until the C64 side applies it");
        b.tick_at(30);
        assert_eq!(b.r32(p2 + AP_CMD), 0);
        let writes: Vec<Call> = b.mock.take().into_iter().filter(|c| matches!(c, Call::DmaWrite(..))).collect();
        assert_eq!(writes, [Call::DmaWrite(0x401, 0x20, true), Call::DmaWrite(0x400, 0x21, true)]);
    }

    /// S40 §0: a C64 on TRX64-Ultimate's bitstream is told so on attach; without `--trx-io` it is not.
    #[test]
    fn the_trx_bitstream_reaches_the_backend() {
        let b = Bench::trx();
        assert!(*b.mock.trx_bitstream.borrow(), "--trx-io: no turbo");
        let plain = Bench::new();
        assert!(!*plain.mock.trx_bitstream.borrow());
        // A link given after the attach reaches the backend too.
        let mut late = Bench::new();
        late.port().set_trx_io(crate::devices::trx::link());
        assert!(*late.mock.trx_bitstream.borrow());
    }

    /// S43 S3: an RS8 bypass write reaches the backend at the C64's clock, for its UltiSID; an FPGA reset's power-on
    /// values reach it too.
    #[test]
    fn rs8_bypass_reaches_the_backend() {
        let mut b = Bench::trx();
        b.w8(TRX_ADDR + 0x04D, 1);
        assert!(b.mock.take().is_empty(), "the block queued it");
        b.tick_at(10);
        let calls = b.mock.take();
        assert!(calls.contains(&Call::SidBypass(1, true)) && !calls.contains(&Call::SidBypass(0, true)), "{calls:?}");
        b.w8(TRX_ADDR + 0x04D, 0);
        b.tick_at(20);
        assert!(b.mock.take().contains(&Call::SidBypass(1, false)));
    }

    /// S43 S6: page 7 reads the backend's slot status, published after a sync and at once after a bus-mask write;
    /// SLOT_CTRL reaches the backend at the C64's clock.
    #[test]
    fn the_slot_block_reports_through_page_7() {
        use crate::devices::trx::{PAGE7, SLOT_CTRL, SLOT_STATUS};
        let mut b = Bench::trx();
        *b.mock.slot.borrow_mut() = 0x0001_0704;
        b.tick_at(10);
        assert_eq!(b.r32(TRX_ADDR + PAGE7 + SLOT_STATUS), 0x8001_0704);
        *b.mock.slot.borrow_mut() = 0x0000_F01F;
        b.w8(CORE_ADDR + 0x2C, 0x00);
        assert_eq!(b.r32(TRX_ADDR + PAGE7 + SLOT_STATUS), 0x8000_F01F, "after C64_BUS_EXTERNAL, without a sync");
        b.mock.take();
        b.w32(TRX_ADDR + PAGE7 + SLOT_CTRL, 0x02);
        assert_eq!(b.r32(TRX_ADDR + PAGE7 + SLOT_STATUS), 0x8004_F01F, "b18 at once");
        b.tick_at(20);
        assert!(b.mock.take().contains(&Call::SlotWrEn(true)));
    }

    /// S43 S11: with `--trx-io` the C64 leaves reset 32 µs after C64_MODE lets go (the port's RESET stretch), and the
    /// reset sense sees it; without the block at once.
    #[test]
    fn the_port_holds_the_reset_32_us() {
        let mut b = Bench::trx();
        b.w8(MODE_ADDR, MODE_RESET);
        assert!(b.mock.take().contains(&Call::Reset(true)));
        b.w8(MODE_ADDR, MODE_UNRESET);
        assert!(!b.mock.take().contains(&Call::Reset(false)), "the stretch holds it");
        assert_eq!(b.r8(CLOCK_DETECT_ADDR) & CD_RESET_SENSE, CD_RESET_SENSE);
        assert_eq!(b.r8(MODE_ADDR) & MODE_RESET, 0, "C64_MODE reads its own bit");
        b.tick_at(PORT_RESET_STRETCH - 1);
        assert!(!b.mock.take().contains(&Call::Reset(false)));
        b.tick_at(PORT_RESET_STRETCH);
        assert!(b.mock.take().contains(&Call::Reset(false)));
        assert_eq!(b.r8(CLOCK_DETECT_ADDR) & CD_RESET_SENSE, 0);
        let mut plain = Bench::new();
        plain.w8(MODE_ADDR, MODE_RESET);
        plain.w8(MODE_ADDR, MODE_UNRESET);
        assert!(plain.mock.take().contains(&Call::Reset(false)));
    }

    /// top.v:1059 `c64_mute <= c64_halted | app_s2[1]`: with `--trx-io` C64_STOP mutes, alone or as the pause, and its
    /// release unmutes; without it C64_STOP mutes as well (Alex, 2026-10-04: a stopped C64 is silent).
    #[test]
    fn c64_stop_mutes() {
        use crate::devices::trx::GATE_CTRL;
        let mut b = Bench::trx();
        b.w8(STOP_ADDR, 1);
        b.w8(STOP_ADDR, 0);
        assert_eq!(*b.mock.mutes.borrow(), [true, false], "C64_STOP alone");
        b.w32(TRX_ADDR + GATE_CTRL, 1);
        b.w8(STOP_ADDR, 1);
        assert_eq!(b.mock.mutes.borrow().last(), Some(&true), "the pause");
        b.w8(MODE_ADDR, MODE_RESET);
        b.w8(MODE_ADDR, MODE_UNRESET);
        b.w8(STOP_ADDR, 0);
        assert_eq!(*b.mock.mutes.borrow(), [true, false, true, false], "one cut while C64_STOP stands, reset or not");
        let mut b = Bench::new();
        b.w8(STOP_ADDR, 1);
        b.w8(STOP_ADDR, 0);
        assert_eq!(*b.mock.mutes.borrow(), [true, false], "no --trx-io: C64_STOP mutes too");
    }

    /// S39 §3.1, §3.6, §3.7, §1.5 (t21-p4 df6d71c): OWNER masks C64_STOP (no 6510 stop, no pause; it still reads 3
    /// and mutes); a debugger stop holds the machine and is a session (`SH_STATUS` b0 | b2, IRQ_CAUSE b0, STATUS b0 |
    /// b1); the window's D page goes to the session without C64_STOP, the rest to the RAM; RUN writes the list before
    /// the release; the lens refuses REAL while the machine runs.
    #[test]
    fn the_debugger_owns_c64_stop_and_its_stop_is_a_session() {
        use crate::devices::trx::{self, CAUSE_STOP, GATE_CTRL, IRQ_CAUSE, LK_REQ, LK_RES, PAGE5, SH_STATUS};
        use crate::devices::trx_dbg as td;
        let mut b = Bench::trx();
        let status = |b: &mut Bench| b.r32(TRX_ADDR + td::PAGE3 + td::STATUS);
        b.w32(TRX_ADDR + td::OWNER, 1);
        b.w32(TRX_ADDR + GATE_CTRL, 1);
        b.w32(TRX_ADDR + PAGE5 + LK_REQ, 0x4_8000);
        b.tick_at(0);
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + LK_RES), trx::LK_DONE | trx::LK_REFUSED | 0xFF, "REAL while running");
        b.mock.take();
        b.w8(STOP_ADDR, 1);
        let calls = b.mock.take();
        assert!(!calls.iter().any(|c| matches!(c, Call::Stopped(true) | Call::Paused(true))), "{calls:?}");
        assert_eq!(b.r8(STOP_ADDR), 3);
        assert_eq!(b.mock.mutes.borrow().last(), Some(&true), "C64_STOP still mutes");
        assert_eq!(status(&mut b) & 0x10_0021, 0x10_0020, "OWNER, C64_STOP, the gate open");
        b.w8(STOP_ADDR, 0);
        // A debugger stop, as the backend makes it on its run.
        let d = trx::lock(b.port().trx.as_ref().unwrap()).dbg.clone();
        td::lock(&d).stop(td::Record { reason: td::R_PAUSE, ipc: 0xC000, flags: td::F_IB, ..td::Record::default() }, false);
        b.tick_at(1000);
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + SH_STATUS) & 7, 0b101, "the debugger's session");
        assert_eq!(status(&mut b) & 0x0B, 0x0B, "shut, a debugger stop, STOP_NEW");
        assert_eq!(b.r8(TRX_ADDR + IRQ_CAUSE) & CAUSE_STOP, CAUSE_STOP);
        b.mock.take();
        b.w8(DMA_ADDR + 0xD020, 0x05);
        assert_eq!(b.r8(DMA_ADDR + 0xD020), 0xF5, "the session's overlay, unused bits 1");
        b.r8(DMA_ADDR + 0x0400);
        assert_eq!(b.mock.take(), [Call::DmaRead(0x0400, true)], "the D page answered by the session, the rest the RAM");
        b.w32(TRX_ADDR + PAGE5 + LK_REQ, 0x4_8000);
        b.tick_at(1000);
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + LK_RES), trx::LK_DONE | 0xFF, "REAL while halted: the cartridge (none here)");
        b.w32(TRX_ADDR + td::PAGE3 + td::CMD, u32::from(td::CMD_RUN));
        b.tick_at(1000);
        assert!(b.mock.take().contains(&Call::DmaWrite(0xD020, 0x05, false)), "the list before the release");
        assert_eq!((status(&mut b) & 0x0B, b.r32(TRX_ADDR + PAGE5 + SH_STATUS) & 1), (0, 0));
    }

    #[test]
    fn c64_stop_pauses_the_whole_machine_only_with_frz() {
        use crate::devices::trx::{CAUSE_STOP, GATE_CTRL, IRQ_CAUSE};
        let mut b = Bench::trx();
        b.w8(STOP_ADDR, 1);
        assert_eq!(b.mock.take().last(), Some(&Call::Stopped(true)), "C64_STOP alone: the CPU");
        b.w8(STOP_ADDR, 0);
        b.w32(TRX_ADDR + GATE_CTRL, 1);
        b.mock.take();
        b.now = 500;
        b.w8(STOP_ADDR, 1);
        let calls = b.mock.take();
        assert_eq!(calls[calls.len() - 2..], [Call::Stopped(true), Call::Paused(true)]);
        assert_eq!(b.r32(TRX_ADDR + GATE_CTRL), 0x301);
        assert_eq!(b.r8(TRX_ADDR + IRQ_CAUSE) & CAUSE_STOP, CAUSE_STOP, "b0: the pause came into effect");
        // A held reset wins: Hold::Reset, no pause.
        b.w8(MODE_ADDR, MODE_RESET);
        assert!(b.mock.take().contains(&Call::Paused(false)));
        b.w8(MODE_ADDR, MODE_UNRESET);
        // S43: the port's RESET holds the C64 32 µs longer; the pause comes when it lets go.
        assert!(!b.mock.take().contains(&Call::Paused(true)));
        b.tick_at(500 + PORT_RESET_STRETCH);
        assert!(b.mock.take().contains(&Call::Paused(true)));
        b.w8(STOP_ADDR, 0);
        assert!(b.mock.take().ends_with(&[Call::Stopped(false), Call::Paused(false)]));
        assert_eq!(b.r32(TRX_ADDR + GATE_CTRL), 0x001);
        // FRZ written while C64_STOP stands: each write takes effect at its clock, the C64 running up to it first.
        b.w8(STOP_ADDR, 1);
        b.w32(TRX_ADDR + GATE_CTRL, 0);
        b.mock.take();
        b.now = 10_000;
        b.w32(TRX_ADDR + GATE_CTRL, 1);
        b.tick_at(10_500);
        assert_eq!(
            b.mock.take()[..4],
            [Call::Paused(false), Call::Advance(10_000), Call::Paused(true), Call::Advance(10_500)]
        );
    }

    #[test]
    fn the_session_answers_the_window_and_mem_only_goes_to_ram() {
        use crate::devices::trx::{GATE_CTRL, PAGE5, SH_STATUS};
        let mut b = Bench::trx();
        b.w32(TRX_ADDR + GATE_CTRL, 1);
        b.w8(STOP_ADDR, 1);
        b.w8(MODE_ADDR, MODE_ULTIMAX);
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + SH_STATUS), 0x0001_0001);
        b.mock.take();
        b.w8(DMA_ADDR + 0xD3D8, 0x13);
        b.w8(DMA_ADDR + 0x0400, 0x01);
        assert_eq!(b.r8(DMA_ADDR + 0xD018), 0x13, "the overlay");
        assert_eq!(b.mock.take(), [Call::DmaWrite(0x0400, 0x01, true)], "VIC writes never reach the chip; RAM is real");
        // Mem-only: the RAM's second port, outside the session.
        b.w8(CORE_ADDR + DMA_MEMONLY, 1);
        b.w8(DMA_ADDR + 0xD018, 0x77);
        b.w8(CORE_ADDR + DMA_MEMONLY, 0);
        assert_eq!(b.mock.take().into_iter().filter(|c| matches!(c, Call::DmaWrite(..))).collect::<Vec<_>>(), [Call::DmaWrite(0xD018, 0x77, true)]);
        assert_eq!(trx::lock(&b.link()).session.vic_view().d018, 0x12, "mem-only writes do not count");
        // C64_STOP falls: the list runs as real bus cycles, the session ends.
        b.w8(MODE_ADDR, 0);
        b.w8(STOP_ADDR, 0);
        let calls = b.mock.take();
        assert!(calls.contains(&Call::DmaWrite(0xD3D8, 0x13, false)), "at the address as written: {calls:?}");
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + SH_STATUS), 0x0001_0000);
        // A reset in a session writes the VIC registers for real, ends the session and goes on.
        b.w8(STOP_ADDR, 1);
        b.w8(MODE_ADDR, MODE_ULTIMAX);
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + SH_STATUS), 0x0002_0001);
        b.w8(DMA_ADDR + 0xD020, 0x05);
        b.mock.take();
        b.w8(MODE_ADDR, MODE_RESET);
        let calls = b.mock.take();
        let commit = calls.iter().position(|c| *c == Call::DmaWrite(0xD020, 0x05, false)).expect("replayed");
        assert!(commit < calls.iter().position(|c| *c == Call::Reset(true)).expect("reset"), "{calls:?}");
        assert_eq!(b.r32(TRX_ADDR + PAGE5 + SH_STATUS), 0x0002_0000);
    }

    #[test]
    fn the_still_lands_in_ddr_at_the_frame_end() {
        use crate::devices::trx::{PAGE6, STILL_BASE, STILL_CTRL, STILL_STATUS};
        let mut b = Bench::trx();
        let frame = |b: &mut Bench, n: u64, at: u64| {
            *b.mock.frames.borrow_mut() = n;
            b.tick_at(at);
        };
        frame(&mut b, 1, 100);
        frame(&mut b, 2, 200);
        assert_eq!(b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), 1 << 8 | 1, "counted; the default base is past 64 MB");
        assert!(b.ram.iter().all(|&v| v == 0), "and nothing written");
        b.w32(TRX_ADDR + PAGE6 + STILL_BASE, 0x10_0000);
        frame(&mut b, 3, 300);
        // The mock's 2 x 1 frame of colours 1 and 2: window columns 0-8 show canvas column 0, the rest column 1.
        assert_eq!(b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), 2 << 8 | 1 << 1 | 1);
        assert_eq!(b.ram[0x11_0000..0x11_0006], [0x11, 0x11, 0x11, 0x11, 0x21, 0x22], "slot 1");
        assert_eq!(b.ram[0x11_0000 + 53_999], 0x22, "270 lines");
        frame(&mut b, 4, 400);
        assert_eq!((b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), b.ram[0x10_0004]), (3 << 8 | 1, 0x21), "slot 0");
        // STILL_CTRL 0: nothing written, the status kept.
        b.w32(TRX_ADDR + PAGE6 + STILL_CTRL, 0);
        b.ram[0x11_0004] = 0;
        frame(&mut b, 5, 500);
        assert_eq!((b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), b.ram[0x11_0004]), (3 << 8 | 1, 0));
    }

    #[test]
    fn a_60_hz_still_completes_with_400_x_240_and_b2() {
        use crate::devices::trx::{PAGE6, STILL_BASE, STILL_STATUS};
        let mut b = Bench::trx();
        let frame = |b: &mut Bench, n: u64, at: u64| {
            *b.mock.frames.borrow_mut() = n;
            b.tick_at(at);
        };
        b.w32(TRX_ADDR + PAGE6 + STILL_BASE, 0x10_0000);
        *b.mock.lines.borrow_mut() = 263;
        b.ram[0x10_0000 + 48_000] = 0xEE;
        frame(&mut b, 1, 100);
        frame(&mut b, 2, 200);
        assert_eq!(b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), 1 << 8 | 1 << 2 | 1, "complete in slot 0, b2: 60 Hz");
        assert_eq!(b.ram[0x10_0000 + 47_999], 0x22, "240 rows");
        assert_eq!(b.ram[0x10_0000 + 48_000], 0xEE, "and not one more");
        // Back to 50 Hz: b2 goes with the next complete frame.
        *b.mock.lines.borrow_mut() = 312;
        frame(&mut b, 3, 300);
        assert_eq!(b.r32(TRX_ADDR + PAGE6 + STILL_STATUS), 2 << 8 | 1 << 1 | 1);
        assert_eq!(b.ram[0x11_0000 + 53_999], 0x22, "270 rows");
    }
}
