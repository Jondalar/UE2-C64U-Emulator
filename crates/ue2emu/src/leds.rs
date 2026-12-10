//! S48: the machine's lights for people and tools (docs/specs/S48-leds.md §7): the LED window's picture (`--leds`,
//! and `leds-png` without a window), the control command `leds` as one line, and its JSON for the MCP tool.
//!
//! The picture follows mock "b" of D1: on a dark ground the C64U keyboard with translucent keys, its 70 LEDs glowing
//! through them, the lamp (LED 71) beside POWER, case LEDs 1-3 as labelled dots and the case strip as a row. `--board
//! u64ii` has no keyboard: case LEDs and strip only (D4). Every colour comes from the [`LedSnapshot`].
//!
//! Drawn in software at an integer scale of a fixed base size, so `leds-png` and the window give the same picture. LED
//! colours are shown as the light they give ([`shown`]); the line and the JSON keep the bytes the LEDs received.
//! Text uses the firmware's overlay font (`chars.bin`, ASCII order) with a few glyphs of its own for the key legends
//! it lacks.

use std::collections::HashMap;

use serde_json::{json, Value};
use ue2_core::devices::board::Board;
use ue2_core::host::{LedSnapshot, Rgb, KEYBOARD_LEDS, STRIP_LEDS};

/// ESTIMATE, not measured (D1): where the 70 keyboard LEDs sit, taken from the firmware's left-to-right effect map
/// (bling_board.cc `MapLeftToRight`): 17 columns from left to right, each 5 bands from top to bottom, column-major;
/// the entry is the LED's index, -1 where the map has none. The real places are to be measured or read off a photo of
/// the board; this table is the one place to change then.
pub const ESTIMATED_LED_GRID: [i8; GRID_COLUMNS * GRID_BANDS] = [
    -1, 5, 36, -1, -1, //
    -1, 6, 35, 37, 69, //
    4, 7, 34, 38, 68, //
    -1, 8, 33, 39, 67, //
    3, 9, 32, 40, 66, //
    -1, 10, 31, 41, 65, //
    2, 11, 30, 42, 64, //
    -1, 12, 29, 43, 63, //
    1, 13, 28, 44, 62, //
    -1, 14, 27, 45, 61, //
    0, 15, 26, 46, 60, //
    -1, 16, 25, 47, 59, //
    -1, 17, 24, 48, 58, //
    -1, -1, 23, 49, 57, //
    -1, 18, 22, 50, 56, //
    -1, 19, 51, 54, 55, //
    -1, 20, 21, 52, 53, //
];
pub const GRID_COLUMNS: usize = 17;
pub const GRID_BANDS: usize = 5;

/// The lamp next to POWER: the keyboard lighting's last LED.
pub const LAMP: usize = KEYBOARD_LEDS - 1;

/// The firmware's names of the 16 case LED sources (u64_config.cc `ledselects[]`).
pub const SOURCES: [&str; 16] = [
    "On",
    "Off",
    "Drive A Pwr",
    "DrvAPwr + DrvBPwr",
    "Drive A Act",
    "DrvAAct + DrvBAct",
    "DrvAPwr ^ DrvAAct",
    "USB Activity",
    "Any Activity",
    "!(DrvAAct)",
    "!(DrvAAct+DrvBAct)",
    "!(USB Act)",
    "!(Any Act)",
    "IRQ Line",
    "!(IRQ Line)",
    "Drive B Act",
];

pub fn board_name(board: Board) -> &'static str {
    match board {
        Board::U64II => "u64ii",
        Board::C64U => "c64u",
    }
}

fn hex(c: Rgb) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// "70/70 lit in 1 colour, most 7F3FFD (70)", "dark", for a row of LEDs.
fn colour_summary(leds: &[Rgb]) -> String {
    let mut counts: Vec<(Rgb, usize)> = Vec::new();
    for &c in leds.iter().filter(|&&c| c != [0; 3]) {
        match counts.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n += 1,
            None => counts.push((c, 1)),
        }
    }
    let lit: usize = counts.iter().map(|(_, n)| n).sum();
    // The first of the most frequent: stable for equal counts.
    let Some(&(top, n)) = counts.iter().rev().max_by_key(|(_, n)| *n) else { return "dark".into() };
    let colours = counts.len();
    let s = if colours == 1 { "" } else { "s" };
    format!("{lit}/{} lit in {colours} colour{s}, most {} ({n})", leds.len(), hex(top))
}

/// The control command `leds`: one line with case LEDs 1-3 and the selector, the lamp, SHIFT LOCK and `lock_off`, and
/// a colour summary of the keyboard and the strip.
pub fn summary(s: &LedSnapshot) -> String {
    let on = |b: bool| if b { "on" } else { "off" };
    let select = match s.case_select {
        Some(sel) => format!("select {sel:#04x}: {}, {}", SOURCES[usize::from(sel & 15)], SOURCES[usize::from(sel >> 4)]),
        None => "select unset".into(),
    };
    let mut line = format!("case 1 {}, 2 {}, 3 {} ({select})", on(s.case[0]), on(s.case[1]), on(s.case[2]));
    match &s.keyboard {
        Some(k) => {
            let lamp = if k[LAMP] == [0; 3] { "dark".into() } else { hex(k[LAMP]) };
            line += &format!("; lamp {lamp}; SHIFT LOCK {}, lock_off {}", locked(s), u8::from(s.lock_off));
            line += &format!("; keyboard {}", colour_summary(&k[..LAMP]));
        }
        None => line += &format!("; no keyboard; SHIFT LOCK {}", locked(s)),
    }
    match &s.strip {
        Some(strip) => line += &format!("; strip {}", colour_summary(strip)),
        None => line += "; strip off",
    }
    line
}

fn locked(s: &LedSnapshot) -> &'static str {
    if s.shift_locked {
        "locked"
    } else {
        "unlocked"
    }
}

/// The control command `leds json` and the MCP tool `emu_leds`: every LED, colours as `[r, g, b]`.
pub fn json(s: &LedSnapshot) -> Value {
    let rgb = |leds: &[Rgb]| leds.iter().map(|c| json!(c)).collect::<Vec<_>>();
    json!({
        "board": board_name(s.board),
        "now_ms": s.now_ms,
        "case": s.case,
        "case_select": s.case_select,
        "shift_locked": s.shift_locked,
        "lock_off": s.lock_off,
        "keyboard": s.keyboard.as_ref().map(|k| rgb(k)),
        "strip": s.strip.as_ref().map(|k| rgb(k)),
    })
}

// ---------------------------------------------------------------------------------------------------------
// The picture. Coordinates are base pixels; the renderer multiplies them by its integer scale.

/// Base size: 900 wide, as the mock.
const W: f32 = 900.0;
/// Height with the keyboard (`--board c64u`) and without.
const H_KEYBOARD: f32 = 392.0;
const H_PLAIN: f32 = 82.0;
/// The row of case LEDs: dot centres, dot radius, left edge.
const CASE_Y: f32 = 25.0;
const CASE_R: f32 = 7.0;
const MARGIN: f32 = 24.0;
/// The keyboard panel.
const PANEL: (f32, f32, f32, f32) = (MARGIN, 48.0, W - 2.0 * MARGIN, 300.0);
/// Key pitch, the keyboard's origin in the panel, key height and corner.
const U: f32 = 44.0;
const X0: f32 = 30.0;
const Y0: f32 = 52.0;
const KEY_H: f32 = 38.0;
const KEY_R: f32 = 5.0;
/// LED dot radius and the glow that shines through the keys (CSS `box-shadow: 0 0 26px 12px`).
const LED_R: f32 = 7.0;
const GLOW: Glow = Glow { solid: 19.0 - 13.0 * 1.5, fade: 13.0 * 3.0 };
/// The lamp's dot and glow (`0 0 16px 5px`), its place in the panel (top left).
const LAMP_R: f32 = 8.0;
const LAMP_AT: (f32, f32) = (790.0, 14.0);
const LAMP_GLOW: Glow = Glow { solid: 13.0 - 8.0 * 1.5, fade: 8.0 * 3.0 };
/// The case strip: dot radius and glow.
const STRIP_R: f32 = 3.5;
const STRIP_GLOW: Glow = Glow { solid: 2.0, fade: 9.0 };

const BACKGROUND: u32 = 0x15171B;
const PANEL_FILL: u32 = 0x0B0C0E;
const PANEL_BORDER: u32 = 0x2C3037;
const TEXT: u32 = 0xC9CDD2;
const DIM_TEXT: u32 = 0x9AA3AD;
const KEY_TEXT: u32 = 0xF4F1EC;
const CASE_ON: [u32; 3] = [0x3DDC84, 0x3DDC84, 0x6CC6FF];
const CASE_OFF: u32 = 0x2A2E35;

/// Key legends of the four rows with their widths in key units, as on the C64U (mock b). `\x01` ← `\x02` ↑ `\x03` £
/// `\x04` ↕ `\x05` ↔ are glyphs the overlay font lacks ([`EXTRA_GLYPHS`]).
const ROWS: [&[(&str, f32)]; 4] = [
    &[
        ("\x01", 1.0),
        ("1", 1.0),
        ("2", 1.0),
        ("3", 1.0),
        ("4", 1.0),
        ("5", 1.0),
        ("6", 1.0),
        ("7", 1.0),
        ("8", 1.0),
        ("9", 1.0),
        ("0", 1.0),
        ("+", 1.0),
        ("-", 1.0),
        ("\x03", 1.0),
        ("HOME", 1.0),
        ("DEL", 1.0),
    ],
    &[
        ("CTRL", 1.5),
        ("Q", 1.0),
        ("W", 1.0),
        ("E", 1.0),
        ("R", 1.0),
        ("T", 1.0),
        ("Y", 1.0),
        ("U", 1.0),
        ("I", 1.0),
        ("O", 1.0),
        ("P", 1.0),
        ("@", 1.0),
        ("*", 1.0),
        ("\x02", 1.0),
        ("RESTORE", 1.5),
    ],
    &[
        ("RUN STOP", 1.0),
        ("SHIFT LOCK", 1.0),
        ("A", 1.0),
        ("S", 1.0),
        ("D", 1.0),
        ("F", 1.0),
        ("G", 1.0),
        ("H", 1.0),
        ("J", 1.0),
        ("K", 1.0),
        ("L", 1.0),
        (":", 1.0),
        (";", 1.0),
        ("=", 1.0),
        ("RETURN", 2.0),
    ],
    &[
        ("C=", 1.0),
        ("SHIFT", 1.5),
        ("Z", 1.0),
        ("X", 1.0),
        ("C", 1.0),
        ("V", 1.0),
        ("B", 1.0),
        ("N", 1.0),
        ("M", 1.0),
        (",", 1.0),
        (".", 1.0),
        ("/", 1.0),
        ("SHIFT", 1.5),
        ("CRSR \x04", 1.0),
        ("CRSR \x05", 1.0),
    ],
];

/// 8 × 8 glyphs for `\x01`-`\x05`, drawn like the font's (columns 1-7).
const EXTRA_GLYPHS: [[u8; 8]; 5] = [
    [0x00, 0x10, 0x30, 0x7E, 0x30, 0x10, 0x00, 0x00], // ←
    [0x10, 0x38, 0x54, 0x10, 0x10, 0x10, 0x10, 0x00], // ↑
    [0x1C, 0x22, 0x20, 0x78, 0x20, 0x22, 0x7E, 0x00], // £
    [0x10, 0x38, 0x7C, 0x10, 0x10, 0x7C, 0x38, 0x10], // ↕
    [0x00, 0x14, 0x36, 0x7E, 0x36, 0x14, 0x00, 0x00], // ↔
];
/// Text advance: the font's glyphs sit in columns 1-7.
const ADVANCE: f32 = 7.0;

/// A glow: full colour out to `solid`, then a smooth fall to nothing over `fade` (a blurred disc).
#[derive(Clone, Copy)]
struct Glow {
    solid: f32,
    fade: f32,
}

impl Glow {
    fn alpha(self, d: f32) -> f32 {
        let t = ((d - self.solid) / self.fade).clamp(0.0, 1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    }

    fn reach(self) -> f32 {
        self.solid.max(0.0) + self.fade
    }
}

/// The picture's size in base pixels for `board`.
pub fn base_size(board: Board) -> (usize, usize) {
    let h = if board == Board::C64U { H_KEYBOARD } else { H_PLAIN };
    (W as usize, h as usize)
}

/// Centre of keyboard LED `i` (0-69 under the keys, [`LAMP`] the lamp), in base pixels; None for an index the
/// estimated grid does not place.
pub fn keyboard_led_place(i: usize) -> Option<(f32, f32)> {
    let (px, py) = (PANEL.0, PANEL.1);
    if i == LAMP {
        return Some((px + LAMP_AT.0 + LAMP_R, py + LAMP_AT.1 + LAMP_R));
    }
    let at = ESTIMATED_LED_GRID.iter().position(|&n| usize::try_from(n).ok() == Some(i))?;
    let (col, band) = ((at / GRID_BANDS) as f32, (at % GRID_BANDS) as f32);
    let x = X0 + 10.0 + col * (16.0 * U - 34.0) / 16.0 + LED_R;
    let y = Y0 - 12.0 + band * U + LED_R;
    Some((px + x, py + y))
}

/// Centre of case LED `n` (0-2), in base pixels; its label follows at `x + CASE_R * 2`.
pub fn case_led_place(n: usize, snap: &LedSnapshot) -> (f32, f32) {
    let mut x = MARGIN;
    for i in 0..n {
        x += 2.0 * CASE_R + 7.0 + case_label(i, snap).len() as f32 * ADVANCE + 22.0;
    }
    (x + CASE_R, CASE_Y)
}

fn case_label(n: usize, snap: &LedSnapshot) -> String {
    let what = match (n, snap.case_select) {
        (2, _) => "Cartridge",
        (_, None) => "not set",
        (n, Some(sel)) => SOURCES[usize::from(sel >> (4 * n) & 15)],
    };
    format!("LED {}: {what}", n + 1)
}

/// Centre of case strip LED `i`, in base pixels.
pub fn strip_led_place(i: usize, board: Board) -> (f32, f32) {
    let y = if board == Board::C64U { PANEL.1 + PANEL.3 + 18.0 } else { CASE_Y + 32.0 };
    let x0 = MARGIN + 5.0 * ADVANCE + 14.0;
    let pitch = (W - MARGIN - x0) / STRIP_LEDS as f32;
    (x0 + pitch * (i as f32 + 0.5), y)
}

/// Draws [`LedSnapshot`]s; keeps the font and the glow masks per scale.
pub struct LedRenderer {
    font: Vec<u8>,
    masks: HashMap<(usize, u32, u32), Mask>,
}

/// A glow as alpha per pixel around a centre, at one scale.
struct Mask {
    reach: i32,
    alpha: Vec<u8>,
}

impl LedRenderer {
    /// `font`: the overlay font, 8 bytes per character in ASCII order (`chars.bin`).
    pub fn new(font: &[u8]) -> Self {
        LedRenderer { font: font.to_vec(), masks: HashMap::new() }
    }

    /// Render `snap` at `scale` (at least 1) into `out` as 0x00RRGGBB; returns the size.
    pub fn render(&mut self, snap: &LedSnapshot, scale: usize, out: &mut Vec<u32>) -> (usize, usize) {
        let k = scale.max(1);
        let (bw, bh) = base_size(snap.board);
        let (w, h) = (bw * k, bh * k);
        out.clear();
        out.resize(w * h, BACKGROUND);
        let mut c = Canvas { w, h, k: k as f32, px: out };
        self.case_leds(&mut c, snap);
        if snap.board == Board::C64U {
            self.keyboard(&mut c, snap);
        }
        self.strip(&mut c, snap);
        (w, h)
    }

    fn case_leds(&mut self, c: &mut Canvas, snap: &LedSnapshot) {
        for (n, &on) in CASE_ON.iter().enumerate() {
            let (x, y) = case_led_place(n, snap);
            if snap.case[n] {
                self.glow(c, (x, y), on, Glow { solid: 3.0, fade: 10.0 });
                c.disc((x, y), CASE_R, on, 1.0);
            } else {
                c.disc((x, y), CASE_R, CASE_OFF, 1.0);
            }
            self.text(c, (x + CASE_R + 7.0, y - 4.0), &case_label(n, snap), TEXT);
        }
        if snap.shift_locked {
            let label = "SHIFT LOCK";
            self.text(c, (W - MARGIN - label.len() as f32 * ADVANCE, CASE_Y - 4.0), label, TEXT);
        }
    }

    fn keyboard(&mut self, c: &mut Canvas, snap: &LedSnapshot) {
        let (px, py, pw, ph) = PANEL;
        c.rrect((px, py, pw, ph), 10.0, PANEL_FILL, 1.0);
        c.rrect_border((px, py, pw, ph), 10.0, 1.0, PANEL_BORDER, 1.0);
        let leds = snap.keyboard.unwrap_or([[0; 3]; KEYBOARD_LEDS]);
        // The glows first, then the dots, then the keys over them.
        for (i, &rgb) in leds.iter().enumerate().take(LAMP) {
            if let (Some(at), true) = (keyboard_led_place(i), rgb != [0; 3]) {
                self.glow(c, at, shown(rgb), GLOW);
            }
        }
        for (i, &rgb) in leds.iter().enumerate().take(LAMP) {
            if let Some(at) = keyboard_led_place(i) {
                led_dot(c, at, LED_R, rgb);
            }
        }
        let mut keys = Vec::new();
        for (r, row) in ROWS.iter().enumerate() {
            let mut x = X0;
            for &(label, units) in row.iter() {
                keys.push((label, x, Y0 + r as f32 * U, units * U - 6.0));
                x += units * U;
            }
        }
        keys.push(("", X0 + 3.5 * U, Y0 + 4.0 * U, 9.0 * U - 6.0));
        for (r, label) in ["F1", "F3", "F5", "F7"].into_iter().enumerate() {
            keys.push((label, X0 + 16.0 * U + 26.0, Y0 + r as f32 * U, 60.0));
        }
        for (label, x, y, w) in keys {
            let rect = (px + x, py + y, w, KEY_H);
            c.rrect(rect, KEY_R, 0xEBE8E2, 0.14);
            c.rrect_border(rect, KEY_R, 1.0, 0xFFFFFF, 0.22);
            c.fill((rect.0 + KEY_R, rect.1 + 1.0, w - 2.0 * KEY_R, 1.0), 0xFFFFFF, 0.18);
            self.key_label(c, rect, label);
        }
        // The lamp beside POWER.
        let lamp = keyboard_led_place(LAMP).expect("the lamp has a place");
        if leds[LAMP] != [0; 3] {
            self.glow(c, lamp, shown(leds[LAMP]), LAMP_GLOW);
            c.disc(lamp, LAMP_R, shown(leds[LAMP]), 1.0);
        } else {
            c.disc(lamp, LAMP_R, CASE_OFF, 1.0);
        }
        let power = "POWER";
        self.text(c, (lamp.0 - power.len() as f32 * ADVANCE / 2.0, py + 38.0), power, DIM_TEXT);
    }

    fn strip(&mut self, c: &mut Canvas, snap: &LedSnapshot) {
        let (_, y) = strip_led_place(0, snap.board);
        self.text(c, (MARGIN, y - 4.0), "STRIP", DIM_TEXT);
        // Off (U64_LEDSTRIP_EN 0, or no engine): the pins are low and every LED is dark.
        let leds = snap.strip.unwrap_or([[0; 3]; STRIP_LEDS]);
        for (i, &rgb) in leds.iter().enumerate() {
            if rgb != [0; 3] {
                self.glow(c, strip_led_place(i, snap.board), shown(rgb), STRIP_GLOW);
            }
        }
        for (i, &rgb) in leds.iter().enumerate() {
            led_dot(c, strip_led_place(i, snap.board), STRIP_R, rgb);
        }
    }

    /// A legend centred on its key: one line, or two at the space when one does not fit.
    fn key_label(&self, c: &mut Canvas, (x, y, w, h): (f32, f32, f32, f32), label: &str) {
        let width = |s: &str| s.len() as f32 * ADVANCE;
        let lines: Vec<&str> = match label.split_once(' ') {
            Some((a, b)) if width(label) > w - 4.0 => vec![a, b],
            _ => vec![label],
        };
        let top = y + (h - lines.len() as f32 * 10.0 + 2.0) / 2.0;
        for (i, line) in lines.iter().enumerate() {
            self.text(c, (x + (w - width(line)) / 2.0, top + i as f32 * 10.0), line, KEY_TEXT);
        }
    }

    /// `text` with its top left at `at`; each font pixel is a `k × k` block.
    fn text(&self, c: &mut Canvas, at: (f32, f32), text: &str, colour: u32) {
        let k = c.k as usize;
        let (x0, y0) = ((at.0 * c.k).round() as i64, (at.1 * c.k).round() as i64);
        for (n, ch) in text.bytes().enumerate() {
            let glyph: [u8; 8] = match ch {
                1..=5 => EXTRA_GLYPHS[usize::from(ch - 1)],
                _ => std::array::from_fn(|r| self.font.get(usize::from(ch) * 8 + r).copied().unwrap_or(0)),
            };
            for (r, bits) in glyph.iter().enumerate() {
                for col in 1..8 {
                    if bits & (0x80 >> col) == 0 {
                        continue;
                    }
                    let gx = x0 + ((n * 7 + col - 1) * k) as i64;
                    let gy = y0 + (r * k) as i64;
                    c.block(gx, gy, k, colour);
                }
            }
        }
    }

    /// A glow of `colour` around `at`, screen-blended so overlapping glows mix like light.
    fn glow(&mut self, c: &mut Canvas, at: (f32, f32), colour: u32, glow: Glow) {
        let k = c.k as usize;
        let mask = self.masks.entry((k, glow.solid.to_bits(), glow.fade.to_bits())).or_insert_with(|| {
            let reach = (glow.reach() * k as f32).ceil() as i32;
            let side = (2 * reach + 1) as usize;
            let alpha = (0..side * side)
                .map(|i| {
                    let (dx, dy) = ((i % side) as f32 - reach as f32, (i / side) as f32 - reach as f32);
                    let d = (dx * dx + dy * dy).sqrt() / k as f32;
                    (glow.alpha(d) * 255.0).round() as u8
                })
                .collect();
            Mask { reach, alpha }
        });
        let (cx, cy) = ((at.0 * c.k) as i32, (at.1 * c.k) as i32);
        let side = 2 * mask.reach + 1;
        for my in 0..side {
            let y = cy - mask.reach + my;
            if y < 0 || y >= c.h as i32 {
                continue;
            }
            for mx in 0..side {
                let x = cx - mask.reach + mx;
                if x < 0 || x >= c.w as i32 {
                    continue;
                }
                let a = mask.alpha[(my * side + mx) as usize];
                if a != 0 {
                    let p = &mut c.px[y as usize * c.w + x as usize];
                    *p = screen(*p, colour, a);
                }
            }
        }
    }
}

/// An LED's dot: its colour when lit, a faint mark of its place when dark.
fn led_dot(c: &mut Canvas, at: (f32, f32), r: f32, rgb: Rgb) {
    if rgb == [0; 3] {
        c.disc(at, r, 0xFFFFFF, 0.06);
    } else {
        c.disc(at, r, shown(rgb), 1.0);
    }
}

/// An LED's colour as the screen shows it. The LED's PWM byte is linear light; a screen value is sRGB-encoded, so the
/// byte goes through the sRGB transfer function: an LED at 0x30 (19 % duty) shows as 0x78, as bright as it looks.
fn shown(c: Rgb) -> u32 {
    let encode = |v: u8| {
        let l = f32::from(v) / 255.0;
        let s = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (s * 255.0).round() as u32
    };
    encode(c[0]) << 16 | encode(c[1]) << 8 | encode(c[2])
}

/// `1 - (1 - dst)(1 - src · a)` per channel.
fn screen(dst: u32, src: u32, a: u8) -> u32 {
    let ch = |shift: u32| {
        let (d, s) = (dst >> shift & 0xFF, (src >> shift & 0xFF) * u32::from(a) / 255);
        (d + s - d * s / 255).min(255) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// `src` over `dst` with alpha `a` (0-1).
fn over(dst: u32, src: u32, a: f32) -> u32 {
    let ch = |shift: u32| {
        let (d, s) = ((dst >> shift & 0xFF) as f32, (src >> shift & 0xFF) as f32);
        ((d + (s - d) * a).round().clamp(0.0, 255.0) as u32) << shift
    };
    ch(16) | ch(8) | ch(0)
}

/// The pixels being drawn and the scale from base pixels.
struct Canvas<'a> {
    w: usize,
    h: usize,
    k: f32,
    px: &'a mut Vec<u32>,
}

impl Canvas<'_> {
    /// Every pixel whose centre lies in the scaled base rectangle, with `cover` deciding each pixel's share.
    fn shade(&mut self, (x, y, w, h): (f32, f32, f32, f32), colour: u32, a: f32, cover: impl Fn(f32, f32) -> f32) {
        let k = self.k;
        let x0 = ((x * k).floor().max(0.0)) as usize;
        let y0 = ((y * k).floor().max(0.0)) as usize;
        let x1 = (((x + w) * k).ceil() as usize).min(self.w);
        let y1 = (((y + h) * k).ceil() as usize).min(self.h);
        for py in y0..y1 {
            for px in x0..x1 {
                // The pixel centre in base pixels.
                let (bx, by) = ((px as f32 + 0.5) / k, (py as f32 + 0.5) / k);
                let share = cover(bx, by).clamp(0.0, 1.0) * a;
                if share > 0.0 {
                    let p = &mut self.px[py * self.w + px];
                    *p = over(*p, colour, share);
                }
            }
        }
    }

    fn fill(&mut self, rect: (f32, f32, f32, f32), colour: u32, a: f32) {
        self.shade(rect, colour, a, |_, _| 1.0);
    }

    fn disc(&mut self, (cx, cy): (f32, f32), r: f32, colour: u32, a: f32) {
        let k = self.k;
        self.shade((cx - r - 1.0, cy - r - 1.0, 2.0 * r + 2.0, 2.0 * r + 2.0), colour, a, |x, y| {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            (r - d) * k + 0.5
        });
    }

    fn rrect(&mut self, rect: (f32, f32, f32, f32), r: f32, colour: u32, a: f32) {
        let k = self.k;
        self.shade(rect, colour, a, |x, y| 0.5 - rrect_sdf(rect, r, x, y) * k);
    }

    /// A border `bw` base pixels wide inside the rounded rectangle's edge.
    fn rrect_border(&mut self, rect: (f32, f32, f32, f32), r: f32, bw: f32, colour: u32, a: f32) {
        let k = self.k;
        self.shade(rect, colour, a, |x, y| {
            let d = rrect_sdf(rect, r, x, y) * k;
            (0.5 - d).clamp(0.0, 1.0) - (0.5 - d - bw * k).clamp(0.0, 1.0)
        });
    }

    /// A `k × k` block at pixel `(x, y)`.
    fn block(&mut self, x: i64, y: i64, k: usize, colour: u32) {
        for py in y.max(0)..(y + k as i64).min(self.h as i64) {
            for px in x.max(0)..(x + k as i64).min(self.w as i64) {
                self.px[py as usize * self.w + px as usize] = colour;
            }
        }
    }
}

/// Signed distance from `(x, y)` to a rounded rectangle, negative inside.
fn rrect_sdf((rx, ry, rw, rh): (f32, f32, f32, f32), r: f32, x: f32, y: f32) -> f32 {
    let (cx, cy) = (rx + rw / 2.0, ry + rh / 2.0);
    let qx = (x - cx).abs() - (rw / 2.0 - r);
    let qy = (y - cy).abs() - (rh / 2.0 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A font whose every glyph is a full block, so text shows wherever it is drawn.
    fn font() -> Vec<u8> {
        vec![0xFF; 2048]
    }

    fn c64u() -> LedSnapshot {
        LedSnapshot { board: Board::C64U, keyboard: Some([[0; 3]; KEYBOARD_LEDS]), ..LedSnapshot::default() }
    }

    fn at(px: &[u32], w: usize, (x, y): (f32, f32), k: usize) -> u32 {
        px[(y * k as f32) as usize * w + (x * k as f32) as usize]
    }

    fn rgb(p: u32) -> [u32; 3] {
        [p >> 16 & 0xFF, p >> 8 & 0xFF, p & 0xFF]
    }

    /// The estimated grid places all 70 LEDs once, in 17 columns of 5 bands, left to right as MapLeftToRight numbers
    /// them: LED 0 in column 10, LED 5 in column 0, LED 53 in the last.
    #[test]
    fn the_estimated_grid_places_each_led_once() {
        let mut seen = [0; LAMP];
        for &n in ESTIMATED_LED_GRID.iter().filter(|&&n| n >= 0) {
            seen[n as usize] += 1;
        }
        assert!(seen.iter().all(|&n| n == 1), "{seen:?}");
        let col = |i: usize| ESTIMATED_LED_GRID.iter().position(|&n| n == i as i8).unwrap() / GRID_BANDS;
        assert_eq!((col(0), col(5), col(53), col(69)), (10, 0, 16, 1));
        let (x5, _) = keyboard_led_place(5).unwrap();
        let (x53, _) = keyboard_led_place(53).unwrap();
        assert!(x5 < x53);
        assert_eq!(keyboard_led_place(70), keyboard_led_place(LAMP));
        assert!(keyboard_led_place(71).is_none());
    }

    /// Pixel checks at LED places: a lit LED shows its colour at its centre and lights the key glass around it, a
    /// dark one stays dark; the lamp; case LEDs 1-3; the strip; the whole picture scales.
    #[test]
    fn renders_leds_at_their_places() {
        let mut r = LedRenderer::new(&font());
        let mut snap = c64u();
        let leds = snap.keyboard.as_mut().unwrap();
        leds[5] = [0xFF, 0, 0];
        leds[53] = [0, 0, 0xFF];
        leds[LAMP] = [0xC0, 0xA0, 0x00];
        snap.case = [true, false, true];
        snap.case_select = Some(0x40);
        let mut strip = [[0; 3]; STRIP_LEDS];
        strip[0] = [0, 0xFF, 0];
        snap.strip = Some(strip);
        let mut px = Vec::new();
        for k in [1, 2] {
            let (w, h) = r.render(&snap, k, &mut px);
            assert_eq!((w, h), (900 * k, 392 * k));
            let p = |place| rgb(at(&px, w, place, k));
            let red = p(keyboard_led_place(5).unwrap());
            assert!(red[0] > 0xE0 && red[1] < 0x40 && red[2] < 0x40, "LED 5 red: {red:x?}");
            let blue = p(keyboard_led_place(53).unwrap());
            assert!(blue[2] > 0xE0 && blue[0] < 0x40, "LED 53 blue: {blue:x?}");
            let dark = p(keyboard_led_place(36).unwrap());
            assert!(dark.iter().all(|&c| c < 0x40), "LED 36 dark: {dark:x?}");
            // The glow reaches the neighbouring key's glass, 20 px right of LED 5.
            let (x, y) = keyboard_led_place(5).unwrap();
            let near = p((x + 20.0, y));
            assert!(near[0] > near[2] + 0x30, "glow through the keys: {near:x?}");
            let lamp = p(keyboard_led_place(LAMP).unwrap());
            assert!(lamp[0] > 0xA0 && lamp[1] > 0x80 && lamp[2] < 0x30, "the lamp: {lamp:x?}");
            assert_eq!(p(case_led_place(0, &snap)), [0x3D, 0xDC, 0x84], "case LED 1 lit");
            assert_eq!(p(case_led_place(1, &snap)), [0x2A, 0x2E, 0x35], "case LED 2 dark");
            assert_eq!(p(case_led_place(2, &snap)), [0x6C, 0xC6, 0xFF], "case LED 3 lit");
            let g = p(strip_led_place(0, Board::C64U));
            assert!(g[1] > 0xE0 && g[0] < 0x40, "strip LED 1 green: {g:x?}");
            let off = p(strip_led_place(1, Board::C64U));
            assert!(off[1] < 0x80, "strip LED 2 dark: {off:x?}");
        }
    }

    /// The LED bytes are linear light: shown sRGB-encoded, the ends unchanged.
    #[test]
    fn led_bytes_are_shown_as_light() {
        assert_eq!(shown([0, 0xFF, 0x30]), 0x00FF78);
        assert_eq!(shown([0xC0, 0xA0, 0x01]), 0xE1D00D);
    }

    /// D4: `--board u64ii` has no keyboard: a low picture with case LEDs and strip; a missing strip is drawn dark.
    #[test]
    fn u64ii_has_no_keyboard() {
        let mut r = LedRenderer::new(&font());
        let snap = LedSnapshot { case: [false, true, false], case_select: Some(0x00), ..LedSnapshot::default() };
        let mut px = Vec::new();
        let (w, h) = r.render(&snap, 1, &mut px);
        assert_eq!((w, h), (900, 82));
        assert_eq!(rgb(at(&px, w, case_led_place(1, &snap), 1)), [0x3D, 0xDC, 0x84]);
        let (sx, sy) = strip_led_place(0, Board::U64II);
        assert!(sy + STRIP_R < h as f32);
        assert!(rgb(at(&px, w, (sx, sy), 1)).iter().all(|&c| c < 0x40), "no strip: dark");
    }

    /// The `leds` line: case LEDs with the selector's names, the lamp, SHIFT LOCK, colour summaries.
    #[test]
    fn summary_line() {
        let mut snap = c64u();
        assert_eq!(
            summary(&snap),
            "case 1 off, 2 off, 3 off (select unset); lamp dark; SHIFT LOCK unlocked, lock_off 0; keyboard dark; strip off"
        );
        let k = snap.keyboard.as_mut().unwrap();
        k[..60].fill([0x7F, 0x3F, 0xFD]);
        k[60..LAMP].fill([0x10, 0, 0]);
        k[LAMP] = [0x60, 0x50, 0x00];
        (snap.case, snap.case_select, snap.shift_locked, snap.lock_off) = ([true, false, true], Some(0x40), true, true);
        let mut strip = [[0; 3]; STRIP_LEDS];
        strip[..40].fill([0xFF, 0, 0]);
        snap.strip = Some(strip);
        assert_eq!(
            summary(&snap),
            "case 1 on, 2 off, 3 on (select 0x40: On, Drive A Act); lamp 605000; SHIFT LOCK locked, lock_off 1; \
             keyboard 70/70 lit in 2 colours, most 7F3FFD (60); strip 40/84 lit in 1 colour, most FF0000 (40)"
        );
        let u64ii = LedSnapshot { shift_locked: true, ..LedSnapshot::default() };
        assert_eq!(summary(&u64ii), "case 1 off, 2 off, 3 off (select unset); no keyboard; SHIFT LOCK locked; strip off");
        assert!(!summary(&snap).contains('\n'));
    }

    /// `leds json`: board, case, selector, SHIFT LOCK, 71 keyboard and 84 strip colours as [r, g, b], or null.
    #[test]
    fn json_has_every_led() {
        let mut snap = c64u();
        snap.keyboard.as_mut().unwrap()[LAMP] = [0xC0, 0xA0, 0];
        snap.case_select = Some(0x40);
        let v = json(&snap);
        assert_eq!(v["board"], "c64u");
        assert_eq!(v["case"], json!([false, false, false]));
        assert_eq!(v["case_select"], 64);
        assert_eq!(v["keyboard"].as_array().unwrap().len(), 71);
        assert_eq!(v["keyboard"][70], json!([192, 160, 0]));
        assert_eq!(v["strip"], Value::Null);
        let v = json(&LedSnapshot { strip: Some([[1, 2, 3]; STRIP_LEDS]), ..LedSnapshot::default() });
        assert_eq!((v["board"].as_str(), v["keyboard"].is_null(), v["case_select"].is_null()), (Some("u64ii"), true, true));
        assert_eq!(v["strip"].as_array().unwrap().len(), 84);
        assert_eq!(v["strip"][83], json!([1, 2, 3]));
    }
}
