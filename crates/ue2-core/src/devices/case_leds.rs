//! The case LEDs (S48, docs/specs/S48-leds.md §1). LEDs 1 and 2 each show one of 16 sources, chosen by
//! U64_CASELED_SELECT (low nibble LED 1, high nibble LED 2; u64_config.cc:1440-1448); LED 3 follows the cartridge
//! logic, `CART_LEDn <= not cart_en` (all_carts_v5.vhd:667).
//!
//! The sources, their order (u64_config.cc `ledselects[]`) and the 50 ms stretch of USB and "any" activity are those of
//! TRX64-Ultimate's `case_leds.v` (designs/c64_basic), a reimplementation from measurements: Gideon's top level is not
//! public. Until the firmware writes the selector both LEDs are off (Alex, 2026-12-10). Evaluated when a snapshot asks,
//! from the levels as they stand and the clocks the stretched ones last fell; nothing runs per cycle.

use crate::devices::itu::Busy;
use crate::time::CLOCK_HZ;

/// USB and "any" activity stay lit this long after they fall: case_leds.v `HOLD = CLK_HZ / 20`, 50 ms.
pub const HOLD: u64 = CLOCK_HZ / 20;

/// The levels the sources read at one instant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    /// Drive A and B are on (drive POWER bit 0).
    pub a_pwr: bool,
    pub b_pwr: bool,
    /// Drive A and B activity: the drive's LED, lit only while it is powered (mm_drive_cpu.vhd:746).
    pub a_act: bool,
    pub b_act: bool,
    /// ITU USB busy, stretched.
    pub usb: bool,
    /// itu.vhd's `busy_led` (USB | SD | printer busy), stretched.
    pub any: bool,
    /// The C64 CPU's IRQ input.
    pub irq: bool,
}

impl Inputs {
    /// USB and "any" from the ITU's flags at clock `now`, with the stretch; the other levels stay as given.
    pub fn with_busy(self, busy: Busy, now: u64) -> Self {
        Inputs { usb: stretched(busy.usb, busy.usb_fell, now), any: stretched(busy.any, busy.any_fell, now), ..self }
    }
}

/// case_leds.v's `usb_act || hu != 0`: the level, or less than [`HOLD`] since it last fell.
pub fn stretched(level: bool, fell: Option<u64>, now: u64) -> bool {
    level || fell.is_some_and(|t| now.saturating_sub(t) < HOLD)
}

/// Source `sel` (0-15) of case_leds.v's `src`.
pub fn source(sel: u8, i: &Inputs) -> bool {
    match sel & 0x0F {
        0 => true,
        1 => false,
        2 => i.a_pwr,
        3 => i.a_pwr | i.b_pwr,
        4 => i.a_act,
        5 => i.a_act | i.b_act,
        6 => i.a_pwr ^ i.a_act,
        7 => i.usb,
        8 => i.any,
        9 => !i.a_act,
        10 => !(i.a_act | i.b_act),
        11 => !i.usb,
        12 => !i.any,
        13 => i.irq,
        14 => !i.irq,
        _ => i.b_act,
    }
}

/// LEDs 1-3, true = lit: 1 and 2 from the selector (`None`: not written yet, both off), 3 while the cartridge is
/// enabled (`cart_en`).
pub fn leds(select: Option<u8>, i: &Inputs, cart_en: bool) -> [bool; 3] {
    match select {
        Some(sel) => [source(sel, i), source(sel >> 4, i), cart_en],
        None => [false, false, cart_en],
    }
}

/// `--trx-io`: the LEDs as TRX64-Ultimate's top.v wires `case_leds` (designs/c64_basic, the LEDs section). Drive A is
/// the app's 1541, always powered; there is no drive B and no IRQ source (`a_pwr` 1, `b_pwr`, `b_act`, `irq_line` 0);
/// "any" is `busy_any` or drive A's activity, stretched together. Before the selector is written LEDs 1 and 2 show
/// `defaults`: the C64 out of reset, and the HDMI transmitters and video clock locked. LED 3 is tied off
/// (`LED_CASE3n = 0`). `i.any` comes stretched from the ITU's flags; drive A's share of it is not.
pub fn leds_trx(select: Option<u8>, i: &Inputs, defaults: [bool; 2]) -> [bool; 3] {
    let i = Inputs { a_pwr: true, b_pwr: false, b_act: false, irq: false, any: i.any || i.a_act, ..*i };
    match select {
        Some(sel) => [source(sel, &i), source(sel >> 4, &i), false],
        None => [defaults[0], defaults[1], false],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T1: each of the 16 sources against case_leds.v's `src`, over every combination of the seven levels.
    #[test]
    fn t1_the_sixteen_sources() {
        for bits in 0u8..128 {
            let b = |n: u8| bits & (1 << n) != 0;
            let i = Inputs { a_pwr: b(0), b_pwr: b(1), a_act: b(2), b_act: b(3), usb: b(4), any: b(5), irq: b(6) };
            let want = [
                true,
                false,
                i.a_pwr,
                i.a_pwr || i.b_pwr,
                i.a_act,
                i.a_act || i.b_act,
                i.a_pwr != i.a_act,
                i.usb,
                i.any,
                !i.a_act,
                !i.a_act && !i.b_act,
                !i.usb,
                !i.any,
                i.irq,
                !i.irq,
                i.b_act,
            ];
            for (sel, &w) in want.iter().enumerate() {
                assert_eq!(source(sel as u8, &i), w, "source {sel} with {i:?}");
            }
        }
    }

    /// T1: low nibble LED 1, high nibble LED 2; unset, both off; LED 3 is `cart_en` alone.
    #[test]
    fn t1_selector_nibbles_and_led_3() {
        let i = Inputs { a_act: true, ..Inputs::default() };
        // The menu's defaults as measured on 1.1.0: LED 1 On, LED 2 Drive A Act (S48 §5).
        assert_eq!(leds(Some(0x40), &i, false), [true, true, false]);
        assert_eq!(leds(Some(0x40), &Inputs::default(), false), [true, false, false]);
        assert_eq!(leds(Some(0x14), &i, true), [true, false, true]);
        assert_eq!(leds(None, &i, false), [false, false, false], "before the firmware writes the selector");
        assert_eq!(leds(None, &i, true), [false, false, true], "LED 3 needs no selector");
    }

    /// `--trx-io` (TRX64-Ultimate top.v): the defaults until the selector is written; drive A always powered, no
    /// drive B, no IRQ; "any" includes drive A's activity; LED 3 off even with a cartridge.
    #[test]
    fn trx_wiring() {
        let idle = Inputs { b_pwr: true, b_act: true, irq: true, ..Inputs::default() };
        assert_eq!(leds_trx(None, &idle, [true, false]), [true, false, false], "the defaults, LED 3 tied off");
        assert_eq!(leds_trx(None, &idle, [false, true]), [false, true, false]);
        // 2 A power, 3 A|B power, 15 B activity, 13 IRQ, 14 !IRQ.
        let pick = |sel: u8, i: &Inputs| leds_trx(Some(sel), i, [false; 2])[0];
        assert_eq!([2, 3, 15, 13, 14].map(|s| pick(s, &idle)), [true, true, false, false, true]);
        let loading = Inputs { a_act: true, ..Inputs::default() };
        assert_eq!([4, 8, 12, 6].map(|s| pick(s, &loading)), [true, true, false, false], "any includes drive A");
        assert_eq!(leds_trx(Some(0x84), &loading, [false; 2]), [true, true, false]);
    }

    /// T1: USB and "any" stay lit for 50 ms after they fall, not a clock longer; the level itself always lights.
    #[test]
    fn t1_the_stretch_is_50_ms() {
        let t = 1_000_000;
        assert!(!stretched(false, None, t));
        assert!(stretched(true, None, t));
        assert!(stretched(false, Some(t), t));
        assert!(stretched(false, Some(t), t + HOLD - 1));
        assert!(!stretched(false, Some(t), t + HOLD));
        assert_eq!(HOLD, crate::time::ms_to_clocks(50));
        let busy = Busy { usb: false, any: true, usb_fell: Some(t), any_fell: None };
        let i = Inputs::default().with_busy(busy, t + HOLD / 2);
        assert!(i.usb && i.any);
        let i = Inputs::default().with_busy(busy, t + HOLD);
        assert!(!i.usb && i.any);
        assert_eq!([source(7, &i), source(8, &i), source(11, &i), source(12, &i)], [false, true, true, false]);
    }
}
