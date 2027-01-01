//! Overlay renderer and text dump. Spec: docs/specs/S07-overlay-u64io-render.md
//!
//! Pixel semantics follow the open chargen IP as summarised in docs/hw/05-ui-overlay-input.md §B
//! (char_generator_regs.vhd, char_generator_slave12.vhd).
//!
//! The image is the output mode the firmware programmed into the HDMI timing registers: the C64 picture cropped,
//! scaled and placed where the cropper and the two scalers put it, and the text grid on top where the chargen
//! registers put it — X_ON/Y_ON for the corner,
//! CHARS_PER_LINE and ACTIVE_LINES for the size (05 OQ 4, answered). Nothing here is centred and no size is
//! assumed: `DetermineOverlaySettings` (u64_config.cc) writes a different box per screen and per video mode, so a
//! full-height panel flush to the right edge and a small floating submenu window are the same code path with
//! different registers.

use anyhow::{bail, Result};

use crate::c64host::{C64Charset, C64Frame};
use crate::devices::overlay::{
    REG_ACTIVE_LINES, REG_CHARS_PER_LINE, REG_CHAR_HEIGHT, REG_CHAR_WIDTH, REG_POINTER_HI, REG_POINTER_LO,
    REG_TRANSPARENCY, REG_X_ON_HI, REG_X_ON_LO, REG_Y_ON_HI, REG_Y_ON_LO, TEXT_RAM_SIZE,
};
use crate::host::{DisplaySnapshot, TrxLayer, TrxMode, TrxOutput, TrxText};

/// Colour of transparent pixels and of the whole image while the overlay is hidden, where no C64 frame shows
/// through.
pub const BACKDROP: u32 = 0x0010_1010;

/// Half the overlay colour over half of what is under it, per channel: the whole window is drawn at 50 %, its
/// background included. The cells' background is colour 0, which is black, so the panel is black at half strength
/// over the C64 picture and the picture stays visible through it. The open chargen IP would leave a pixel of the
/// transparent index fully see-through (`pixel_opaque = '0'`, char_generator_slave12.vhd:161-172), which is a text
/// layer with no panel behind it; the mixer that makes it a panel is in the closed U64 part of the FPGA.
fn blend_half(over: u32, under: u32) -> u32 {
    let mix = |shift: u32| (((over >> shift) & 0xFF) + ((under >> shift) & 0xFF)) / 2;
    (mix(16) << 16) | (mix(8) << 8) | mix(0)
}

/// An overlay layer pixel the text grid does not cover. Pixels are 0x00RRGGBB, so this is never a colour.
const CLEAR: u32 = u32::MAX;

/// Image size while the chargen registers are unprogrammed: 40×25 cells of 8×9, the default SD geometry
/// (u64_config.cc:2984-2986).
const DEFAULT_SIZE: (usize, usize) = (320, 225);
/// Both fonts: 128 glyphs of 8 rows, addressed by the 7-bit screen code (slave12.vhd:188-191).
const FONT_ROWS: usize = 128 * 8;

/// The video mode the firmware programmed into the HDMI timing registers (`t_video_timing_regs`, u64.h:172-203;
/// `SetScanModeRegisters`, hdmi_scan.cc:6-27, which stores the low bits of the horizontal values in
/// VID_HREPETITION). This is the picture the device puts out: the C64 frame scaled into it, with the overlay
/// window on top where X_ON/Y_ON put it. The chargen's counters restart on the sync pulse
/// (char_generator_timing.vhd:108-113), so the active area begins `sync + back porch` in.
struct Output {
    width: usize,
    height: usize,
    /// Counter value where the active area starts.
    x0: usize,
    y0: usize,
}

/// The horizontal scaler's ratio per `hscaler` code, and the vertical one per `vscaler` code, as numerator and
/// denominator (hdmi_scan.cc:118-155, the tables in the comment above `SetVideoMode1080p`).
///
/// The firmware's table lists output widths for a 384-pixel and a 400-pixel crop, and heights for 240 and 270 —
/// every pair is one ratio, so a crop of any other size scales by the same factor. The four entries whose 384/240
/// column is rounded (533, 686, 1067, 1371) are taken from the 400/270 column, where the fraction comes out
/// exact: 20/9, 20/7, 40/9, 40/7.
const HSCALE: [(u8, u32, u32); 10] = [
    (0x00, 1, 1),
    (0x01, 5, 4),
    (0x02, 4, 3),
    (0x03, 5, 3),
    (0x04, 15, 8),
    (0x08, 2, 1),
    (0x09, 5, 2),
    (0x0A, 8, 3),
    (0x0B, 10, 3),
    (0x0C, 15, 4),
];
const VSCALE: [(u8, u32, u32); 18] = [
    (0x00, 2, 1),
    (0x10, 20, 9),
    (0x11, 9, 4),
    (0x12, 5, 2),
    (0x13, 8, 3),
    (0x14, 20, 7),
    (0x15, 3, 1),
    (0x16, 16, 5),
    (0x17, 18, 5),
    (0x08, 4, 1),
    (0x18, 40, 9),
    (0x19, 9, 2),
    (0x1A, 5, 1),
    (0x1B, 16, 3),
    (0x1C, 40, 7),
    (0x1D, 6, 1),
    (0x1E, 32, 5),
    (0x1F, 36, 5),
];

/// Where the C64 picture lands in the output, and which part of the VIC frame goes there.
///
/// The device does not stretch the picture over the whole screen: `SetVicCrop` takes a window out of the VIC
/// frame, the two scalers blow it up by a fixed ratio each, and `x_offset` places the result
/// (hdmi_scan.cc:111-163). At 1080p PAL that is a 384x270 crop at (8, 9), scaled 15/4 by 4/1 to 1440x1080 and put
/// at x 240 — pillarboxed in the 1920-wide active area, not stretched across it.
#[derive(Debug, PartialEq, Eq)]
struct Picture {
    /// Source rectangle in the FPGA's video stream. Only its size is used; see `draw_c64`.
    crop: (usize, usize, usize, usize),
    /// Destination in the active area: left edge, then the size after both scalers.
    x: usize,
    width: usize,
    height: usize,
}

impl Picture {
    /// `None` when the scaler codes are ones this firmware never writes, which is also the unprogrammed state.
    fn new(hdmi: &[u8; 0x1E], cropper: &[u8; 4]) -> Option<Picture> {
        let ratio = |table: &[(u8, u32, u32)], code: u8| {
            table.iter().find(|(c, _, _)| *c == code).map(|&(_, n, d)| (n, d))
        };
        let (hn, hd) = ratio(&HSCALE, hdmi[19])?;
        let (vn, vd) = ratio(&VSCALE, hdmi[20])?;
        // `SetVicCrop` stores the size halved (hdmi_scan.cc:58-59).
        let (cw, ch) = (usize::from(cropper[2]) * 2, usize::from(cropper[3]) * 2);
        if cw == 0 || ch == 0 {
            return None;
        }
        Some(Picture {
            crop: (usize::from(cropper[0]), usize::from(cropper[1]), cw, ch),
            x: usize::from(hdmi[16]),
            width: cw * hn as usize / hd as usize,
            height: ch * vn as usize / vd as usize,
        })
    }
}

impl Output {
    fn new(hdmi: &[u8; 0x1E]) -> Option<Output> {
        let (v, rep) = (|i: usize| hdmi[i] as usize, hdmi[5] as usize);
        let width = (v(3) << 3) | ((rep >> 1) & 6);
        let height = v(11) << 3;
        let x0 = ((v(1) << 1) | ((rep >> 1) & 1)) + ((v(2) << 2) | ((rep >> 4) & 3));
        let y0 = v(9) + v(10);
        (width != 0 && height != 0).then_some(Output { width, height, x0, y0 })
    }
}

/// Chargen register latches decoded as in 05 §B (char_generator_regs.vhd:43-75).
struct Geometry {
    cols: usize,
    rows: usize,
    char_width: usize,
    char_height: usize,
    big: bool,
    stretch: bool,
    pointer: usize,
    /// X_ON/Y_ON: where the window starts, in the chargen's own counters (chargen.h:19-22).
    x_on: usize,
    y_on: usize,
    transparent: u8,
    visible: bool,
}

impl Geometry {
    fn new(regs: &[u8; 16]) -> Self {
        let height = regs[REG_CHAR_HEIGHT];
        let transparency = regs[REG_TRANSPARENCY];
        Geometry {
            cols: regs[REG_CHARS_PER_LINE] as usize,
            rows: (regs[REG_ACTIVE_LINES] & 0x3F) as usize,
            char_width: (regs[REG_CHAR_WIDTH] & 0x0F) as usize,
            char_height: (height & 0x1F) as usize,
            big: height & 0x40 != 0,
            stretch: height & 0x80 != 0,
            pointer: (((regs[REG_POINTER_HI] & 0x7F) as usize) << 8) | regs[REG_POINTER_LO] as usize,
            x_on: ((regs[REG_X_ON_HI] as usize) << 8) | regs[REG_X_ON_LO] as usize,
            y_on: ((regs[REG_Y_ON_HI] as usize) << 8) | regs[REG_Y_ON_LO] as usize,
            transparent: transparency & 0x0F,
            visible: transparency & 0x80 != 0,
        }
    }

    /// Cell scanlines `y` that are drawn; the big font skips `y & 3 == 3` (slave12.vhd:114-119).
    fn lines(&self) -> Vec<usize> {
        (0..self.char_height).filter(|y| !self.big || y & 3 != 3).collect()
    }

    /// Screen/colour RAM index of cell (row, col): the 12-bit `pointer + char_x` (slave12.vhd:111, :186).
    fn cell(&self, row: usize, col: usize) -> usize {
        (self.pointer + row * self.cols + col) % TEXT_RAM_SIZE
    }
}

pub struct Renderer {
    /// 8×8 font: glyph g row y = byte `g * 8 + y`, bit 7 leftmost (`roms/chars.bin`, 05 §B Fonts).
    pub font: Vec<u8>,
    /// 12×24 font: glyph g row y = word `g * 8 + y`, sub-row s = bits `12s+11..12s`, bit 11 leftmost.
    /// `new` fills it with the 8×8 font widened to 12 px and tripled per row; assign
    /// `parse_font_pkg` output for the real `c_font`.
    pub big_font: Vec<u64>,
    /// The overlay drawn at canvas size, [`CLEAR`] where it shows nothing; kept between frames for its allocation.
    layer: Vec<u32>,
    /// S37: the TRX composite at its own size, when the image is made at another; kept for its allocation.
    composite: Vec<u32>,
}

impl Renderer {
    /// `font`: bytes of `roms/chars.bin` (layout per docs/hw/05-ui-overlay-input.md).
    pub fn new(font: &[u8]) -> Self {
        let big_font = (0..FONT_ROWS)
            .map(|i| {
                let byte = font.get(i).copied().unwrap_or(0);
                let wide = (0..12).fold(0u64, |w, x| (w << 1) | ((byte >> (7 - x * 8 / 12)) & 1) as u64);
                wide | (wide << 12) | (wide << 24)
            })
            .collect();
        Renderer { font: font.to_vec(), big_font, layer: Vec::new(), composite: Vec::new() }
    }

    /// Render the overlay into 0x00RRGGBB pixels; returns (width, height).
    ///
    /// Size = CHARS_PER_LINE × CHAR_WIDTH by ACTIVE_LINES × drawn scanlines per cell. Unprogrammed
    /// registers (any of those 0) give `DEFAULT_SIZE`. Hidden (TRANSPARENCY bit 7 = 0) and transparent
    /// pixels are `BACKDROP`.
    ///
    /// Once the firmware has programmed the HDMI timing ([`Output`]) the image is that output: the C64 frame
    /// (`snap.c64`, docs/specs/S14-c64-trx64.md §9) scaled into the active area, and the overlay window 1:1 where
    /// X_ON/Y_ON put it — a 40×25 window right of centre, not a full screen (u64_config.cc:2979-3002). Hidden and
    /// transparent overlay pixels show the C64 through, as the chargen's `pixel_opaque` does (05 §B, OQ 3).
    ///
    /// Before that, and without a C64, the canvas covers frame and grid, both centred, as it always did.
    ///
    /// While the TRX pixel layer is on or the machine pause stands (`snap.trx`, S37) the image is the TRX output
    /// instead: 1920 × 1080 or half that ([`trx_canvas`]).
    pub fn render(&mut self, snap: &DisplaySnapshot, out: &mut Vec<u32>) -> (usize, usize) {
        let canvas = Self::canvas(snap);
        self.render_scaled(snap, out, canvas);
        canvas
    }

    /// The size of the image [`Renderer::render`] makes for `snap`: the TRX composite while its pixel layer is on or
    /// the pause stands (S37), else the output mode once the firmware has programmed one, else frame and grid covered.
    pub fn canvas(snap: &DisplaySnapshot) -> (usize, usize) {
        match &snap.trx {
            Some(trx) => trx_canvas(snap, trx),
            None => Self::output_canvas(snap),
        }
    }

    /// The size of the output picture: the TRX output frame (1920 × 1080, or the MultiCore host's active area, S45),
    /// even where [`Renderer::canvas`] builds it at half size; else the canvas. `png` writes this size, so a picture of
    /// the output always has the output's size.
    pub fn output_size(snap: &DisplaySnapshot) -> (usize, usize) {
        match &snap.trx {
            Some(trx) => trx_frame(trx),
            None => Self::output_canvas(snap),
        }
    }

    /// [`Renderer::canvas`] without the TRX layer: the canvas the overlay window is placed on.
    fn output_canvas(snap: &DisplaySnapshot) -> (usize, usize) {
        let geo = Geometry::new(&snap.regs);
        let (w, h) = (geo.cols * geo.char_width, geo.rows * geo.lines().len());
        let (gw, gh) = if w == 0 || h == 0 { DEFAULT_SIZE } else { (w, h) };
        match Output::new(&snap.hdmi) {
            Some(o) => (o.width, o.height),
            None => snap.c64.as_ref().map_or((gw, gh), |f| (f.width.max(gw), f.height.max(gh))),
        }
    }

    /// [`Renderer::render`]'s image resampled to `size` in one step: each target pixel goes straight to the C64 pixel
    /// and the overlay pixel under it, so every C64 pixel is rounded once, as trx64-cli does. Scaling `render`'s
    /// image instead rounds twice, through the output mode's own non-integer ratios, and the C64 font comes out
    /// uneven. At `size` = [`Renderer::canvas`] it is `render`.
    pub fn render_scaled(&mut self, snap: &DisplaySnapshot, out: &mut Vec<u32>, size: (usize, usize)) {
        if let Some(trx) = &snap.trx {
            self.render_trx(snap, trx, out, size);
            return;
        }
        let output = Output::new(&snap.hdmi);
        let picture = Picture::new(&snap.hdmi, &snap.cropper);
        let canvas = Self::output_canvas(snap);
        let (tw, th) = size;
        out.clear();
        out.resize(tw * th, BACKDROP);
        if tw == 0 || th == 0 {
            return;
        }
        if let Some(frame) = &snap.c64 {
            draw_c64(frame, output.is_some().then_some(picture.as_ref()), out, canvas, size);
        }
        self.blend_overlay(snap, out, size);
    }

    /// S37: the TRX output picture (docs/specs/S37-trx-pixel-layer.md §1, §5.7), made at [`trx_canvas`] and resampled
    /// to `size`: the C64 as vic_scaler.v places it (black while paused), the overlay box over it as overlay.v puts it
    /// ([`Renderer::draw_overlay_trx`], §5.10), the pixel layer, and the text layer on top (top.v: each takes the one
    /// before as its picture below).
    fn render_trx(&mut self, snap: &DisplaySnapshot, trx: &TrxOutput, out: &mut Vec<u32>, size: (usize, usize)) {
        let canvas = trx_canvas(snap, trx);
        let frame_size = trx_frame(trx);
        let (cw, ch) = canvas;
        let (tw, th) = size;
        let direct = canvas == size;
        let mut comp = if direct { std::mem::take(out) } else { std::mem::take(&mut self.composite) };
        comp.clear();
        comp.resize(cw * ch, 0);
        // S45 §5: vic_scaler draws the C64 on the 1080p rows only.
        let c64_shown = trx.mode.is_none_or(|m| m.c64);
        if let Some(frame) = snap.c64.as_ref().filter(|_| !trx.paused && c64_shown) {
            draw_c64_trx(frame, &mut comp, canvas);
        }
        self.draw_overlay_trx(snap, trx, &mut comp, canvas);
        if let Some(layer) = &trx.layer {
            draw_layer(layer, &mut comp, canvas, frame_size);
        }
        if let Some(text) = &trx.text {
            draw_text_trx(text, &mut comp, canvas, frame_size);
        }
        if direct {
            *out = comp;
            return;
        }
        out.clear();
        out.resize(tw * th, BACKDROP);
        if tw != 0 && th != 0 {
            let xs: Vec<usize> = (0..tw).map(|x| x * cw / tw).collect();
            for y in 0..th {
                let row = &comp[(y * ch / th) * cw..][..cw];
                for (px, &x) in out[y * tw..][..tw].iter_mut().zip(&xs) {
                    *px = row[x];
                }
            }
        }
        self.composite = comp;
    }

    /// S37 B3: the menu box as overlay.v draws it over `out`, a `canvas` of the output (1920 × 1080, or the MultiCore
    /// host's active area, S45 §5) or of half its size (output pixel (x·k, y·k) for canvas pixel (x, y)). X_ON/Y_ON are
    /// not read; the box is centred and scaled ([`TrxBox`]). A pixel of the transparent colour index shows the C64 at
    /// half brightness, every other one is the overlay palette's colour; outside the box the picture stays
    /// (overlay.v:255-277). The line and pixel counters run as overlay.v's do, so every register combination ends where
    /// the RTL's does.
    fn draw_overlay_trx(&self, snap: &DisplaySnapshot, trx: &TrxOutput, out: &mut [u32], canvas: (usize, usize)) {
        let geo = Geometry::new(&snap.regs);
        let bx = TrxBox::new(&snap.regs, trx.mode.as_ref());
        let (cw, ch) = canvas;
        if cw == 0 || ch == 0 || !bx.on || bx.w == 0 {
            return;
        }
        let k = trx_frame(trx).0 / cw;
        let palette: [u32; 16] = std::array::from_fn(|i| {
            let c = |n: usize| snap.palette.get(i * 4 + n).copied().unwrap_or(0) as u32;
            (c(0) << 16) | (c(1) << 8) | c(2)
        });
        let ram = |mem: &[u8], i: usize| mem.get(i).copied().unwrap_or(0);
        for (vy, line) in bx.lines().into_iter().enumerate().filter(|(vy, _)| vy % k == 0) {
            let Some((row_ptr, char_y)) = line else { continue };
            let y = vy / k;
            if y >= ch {
                break;
            }
            // Stage A: pixel n of the run is sh = n mod sx of bit cw - 1 - (n / sx) mod cw of character n / (sx·cw).
            for x in (bx.x0.div_ceil(k)..cw).take_while(|&x| x * k < bx.x0 + bx.ws && x * k < bx.aw) {
                let n = x * k - bx.x0;
                let (char_x, bit) = (n / bx.sx / bx.cw, bx.cw - 1 - n / bx.sx % bx.cw);
                let i = (row_ptr + char_x) % TEXT_RAM_SIZE;
                let (code, attr) = (ram(&snap.screen, i), ram(&snap.color, i));
                // Stage C/D: the glyph row (Gideon's font rules), bit `bit`, reverse, colour.
                let glyph = self.glyph_row(&geo, usize::from(code & 0x7F), char_y);
                let fg = ((glyph >> bit) & 1 != 0) != (code & 0x80 != 0);
                let idx = if fg { attr & 0x0F } else { attr >> 4 };
                let px = &mut out[y * cw + x];
                *px = if idx != bx.tr { palette[usize::from(idx)] } else { (*px >> 1) & 0x7F_7F7F };
            }
        }
    }

    /// The overlay window at half strength over `out`, a `size` image of the output canvas.
    fn blend_overlay(&mut self, snap: &DisplaySnapshot, out: &mut [u32], size: (usize, usize)) {
        let geo = Geometry::new(&snap.regs);
        let lines = geo.lines();
        let (w, h) = (geo.cols * geo.char_width, geo.rows * lines.len());
        let output = Output::new(&snap.hdmi);
        let (cw, ch) = Self::output_canvas(snap);
        let (tw, th) = size;
        if w != 0 && h != 0 && geo.visible {
            let origin = match &output {
                Some(o) => (geo.x_on.saturating_sub(o.x0), geo.y_on.saturating_sub(o.y0)),
                None => ((cw - w) / 2, (ch - h) / 2),
            };
            let mut layer = std::mem::take(&mut self.layer);
            layer.clear();
            layer.resize(cw * ch, CLEAR);
            self.draw_text(snap, &geo, &lines, &mut layer, (cw, ch), origin);
            let xs: Vec<usize> = (0..tw).map(|x| x * cw / tw).collect();
            for y in 0..th {
                let row = &layer[(y * ch / th) * cw..][..cw];
                for (px, &ox) in out[y * tw..][..tw].iter_mut().zip(&xs) {
                    if row[ox] != CLEAR {
                        *px = blend_half(row[ox], *px);
                    }
                }
            }
            self.layer = layer;
        }
    }

    /// Draw the opaque pixels of the text grid into the overlay layer with its top-left corner at `origin`, clipped
    /// to the canvas: a window placed near the right edge can reach past it (u64_config.cc:2993, 1080p X_ON 1438 +
    /// 480). The layer is blended over the C64 afterwards, at whatever size the image is made.
    fn draw_text(
        &self,
        snap: &DisplaySnapshot,
        geo: &Geometry,
        lines: &[usize],
        out: &mut [u32],
        canvas: (usize, usize),
        origin: (usize, usize),
    ) {
        let (canvas_w, canvas_h) = canvas;
        let palette: [u32; 16] = std::array::from_fn(|i| {
            let c = |k: usize| snap.palette.get(i * 4 + k).copied().unwrap_or(0) as u32;
            (c(0) << 16) | (c(1) << 8) | c(2)
        });
        for row in 0..geo.rows {
            for col in 0..geo.cols {
                let i = geo.cell(row, col);
                let code = snap.screen.get(i).copied().unwrap_or(0);
                let attr = snap.color.get(i).copied().unwrap_or(0);
                let reverse = code & 0x80 != 0;
                for (ly, &y) in lines.iter().enumerate() {
                    let bits = self.glyph_row(geo, (code & 0x7F) as usize, y);
                    let (px_y, px_x) = (origin.1 + row * lines.len() + ly, origin.0 + col * geo.char_width);
                    if px_y >= canvas_h || px_x >= canvas_w {
                        continue;
                    }
                    let width = geo.char_width.min(canvas_w - px_x);
                    let start = px_y * canvas_w + px_x;
                    for (x, px) in out[start..start + width].iter_mut().enumerate() {
                        // slave12.vhd:159-173: foreground where the glyph bit differs from reverse.
                        let fg = ((bits >> (geo.char_width - 1 - x)) & 1 != 0) != reverse;
                        let idx = if fg { attr & 0x0F } else { attr >> 4 };
                        *px = palette[idx as usize];
                    }
                }
            }
        }
    }

    /// Glyph `g` on cell scanline `y` as pixel bits, bit `char_width - 1` leftmost (05 §B).
    fn glyph_row(&self, geo: &Geometry, g: usize, y: usize) -> u32 {
        let rom8 = |row: usize| self.font.get(g * 8 + row).copied().unwrap_or(0) as u32;
        if geo.big {
            // slave12.vhd:141-148, :191
            let word = self.big_font.get(g * 8 + (y >> 2)).copied().unwrap_or(0);
            ((word >> (12 * (y & 3))) & 0xFFF) as u32
        } else if geo.stretch {
            rom8((y >> 1) & 7) // slave12.vhd:188
        } else if (y & 8) == 0 {
            rom8(y & 7) // slave12.vhd:189
        } else {
            // slave12.vhd:151-153, :190: lines 8+ repeat row 7 only to continue a vertical bar.
            match rom8(7) {
                0x18 => 0x18,
                _ => 0,
            }
        }
    }
}

/// Palettize the C64 frame into a `size` image of the `canvas`, rounding each target pixel to a C64 pixel once.
///
/// With a `Picture`, the cropped VIC picture goes into the rectangle the cropper and the two scalers put it in
/// (nearest neighbour; the hardware filters). Everything outside it keeps the backdrop, which is what the device
/// sends where the picture is not. Only the crop's size is taken over: its origin counts in the FPGA's video stream,
/// which starts elsewhere than the TRX64 canvas; laid on the canvas as is, 480p put 35 border lines above the text
/// and 5 below it (issue #3). The device shows a centred C64, so the crop is centred on the canvas, which has
/// symmetric borders.
///
/// With an output mode but no `Picture` — the scaler registers unprogrammed, which is every machine before the
/// firmware sets a video mode — the frame goes over the whole canvas. Without an output mode (`picture` None) the
/// frame sits 1:1 in the middle of the canvas.
fn draw_c64(
    frame: &C64Frame,
    picture: Option<Option<&Picture>>,
    out: &mut [u32],
    canvas: (usize, usize),
    size: (usize, usize),
) {
    let ((cw, ch), (tw, th)) = (canvas, size);
    if frame.width == 0 || frame.height == 0 {
        return;
    }
    // Per axis: the part of the canvas the picture covers (offset, length) and the source span it shows.
    let (x_axis, y_axis) = match picture {
        Some(Some(p)) => ((p.x, p.width, p.crop.2), (0, p.height, p.crop.3)),
        Some(None) => ((0, cw, frame.width), (0, ch, frame.height)),
        None => (
            ((cw - frame.width) / 2, frame.width, frame.width),
            ((ch - frame.height) / 2, frame.height, frame.height),
        ),
    };
    let xs = axis(tw, cw, x_axis, frame.width);
    let ys = axis(th, ch, (y_axis.0, y_axis.1.min(ch), y_axis.2), frame.height);
    for (y, row) in ys.iter().enumerate() {
        let Some(row) = row else { continue };
        let src = &frame.indices[row * frame.width..][..frame.width];
        for (px, col) in out[y * tw..][..tw].iter_mut().zip(&xs) {
            if let Some(col) = col {
                *px = frame.palette[usize::from(src[*col] & 0x0F)];
            }
        }
    }
}

/// For each of `target` pixels along one axis of a `canvas`-long image, the frame pixel it shows, or None: the
/// picture covers `len` canvas pixels from `off` and shows `span` frame pixels centred in the frame's `have`
/// (negative when the span is larger, and those stay backdrop). One division per pixel, from the target straight
/// to the frame.
fn axis(target: usize, canvas: usize, (off, len, span): (usize, usize, usize), have: usize) -> Vec<Option<usize>> {
    let start = (have as isize - span as isize) / 2;
    (0..target)
        .map(|t| {
            // The target pixel's position on the canvas is t * canvas / target, kept as a fraction.
            let at = t * canvas;
            if len == 0 || span == 0 || at < off * target || at >= (off + len) * target {
                return None;
            }
            let col = start + ((at - off * target) * span / (target * len)) as isize;
            (0..have as isize).contains(&col).then_some(col as usize)
        })
        .collect()
}

/// S37, S45 §5: the output frame: TRX64's host is always 1920 × 1080, the MultiCore host's is the running mode's
/// active area.
fn trx_frame(trx: &TrxOutput) -> (usize, usize) {
    trx.mode.map_or((TRX_W, TRX_H), |m| (m.hact, m.vact))
}

/// S37: the size the TRX composite is made at: the output frame ([`trx_frame`]), or half of it when every picture in
/// it halves exactly: overlay.v's box is off (its scale per axis is 1 to 4 and its corner is centred to the pixel, so
/// it does not halve), the pixel layer is off or each of its pixels is a 2 × 2 block on even output coordinates
/// (nearest, OW = 2 W, OH = 2 H, x0 and y0 even: LVGL's case), and the text layer's pixels are an even number of
/// output pixels from an even corner (TRX64's 4 × 4 from (320, 140)).
fn trx_canvas(snap: &DisplaySnapshot, trx: &TrxOutput) -> (usize, usize) {
    let (fw, fh) = trx_frame(trx);
    let bx = TrxBox::new(&snap.regs, trx.mode.as_ref());
    // overlay.v:176: no line is drawn without `on`, a non-zero width and a row.
    let overlay = bx.on && bx.w != 0 && bx.nl != 0;
    let layer = trx.layer.as_ref().is_none_or(|l| {
        !l.smooth_h && !l.smooth_v && l.ow == 2 * l.w && l.oh == 2 * l.h && l.x0 % 2 == 0 && l.y0 % 2 == 0
    });
    let text = trx.text.is_none() || {
        let t = TextArea::new((fw, fh));
        t.st.is_multiple_of(2) && t.x.is_multiple_of(2) && t.y.is_multiple_of(2)
    };
    if fw % 2 == 0 && fh % 2 == 0 && layer && text && !overlay {
        (fw / 2, fh / 2)
    } else {
        (fw, fh)
    }
}

/// S37 B3: overlay.v's box for one frame, from the chargen registers it latches at the frame start (overlay.v:84-93,
/// :119-123): CHAR_WIDTH, CHAR_HEIGHT (5 bits, big font b6, stretch b7), CHARS_PER_LINE, ACTIVE_LINES (6 bits), the
/// pointer's 12 low bits, TRANSPARENCY (index b3:0, on b7). X_ON/Y_ON and the line clocks are not read.
#[derive(Debug, PartialEq, Eq)]
struct TrxBox {
    on: bool,
    cw: usize,
    ch: usize,
    big: bool,
    cpl: usize,
    nl: usize,
    ptr: usize,
    tr: u8,
    /// The box in character pixels: cpl · cw by nl · output lines per character row (overlay.v:135-137).
    w: usize,
    h: usize,
    /// Output pixels per character pixel, each the largest of 4, 3, 2, 1 that keeps the box inside 1280 × 800
    /// (overlay.v:138-139). S45 §5, the MultiCore host: inside the active area, SX at most 2 · SY.
    sx: usize,
    sy: usize,
    /// The box in output pixels, and its first pixel and line in the output frame: centred, 0 when it does not fit
    /// (overlay.v:140-143; the first pixel is cx xs_m1 + 1, cx 768 the frame's first).
    ws: usize,
    hs: usize,
    x0: usize,
    y0: usize,
    /// The output frame: the box is drawn inside it only (cut at its right and bottom).
    aw: usize,
    ah: usize,
}

impl TrxBox {
    fn new(regs: &[u8; 16], mode: Option<&TrxMode>) -> Self {
        let cw = usize::from(regs[REG_CHAR_WIDTH] & 0x0F);
        let ch = usize::from(regs[REG_CHAR_HEIGHT] & 0x1F);
        let big = regs[REG_CHAR_HEIGHT] & 0x40 != 0;
        let cpl = usize::from(regs[REG_CHARS_PER_LINE]);
        let nl = usize::from(regs[REG_ACTIVE_LINES] & 0x3F);
        let ptr = (usize::from(regs[REG_POINTER_HI]) << 8 | usize::from(regs[REG_POINTER_LO])) & 0xFFF;
        let lpr = if big { ch - (ch >> 2) } else { ch };
        let (w, h) = (cpl * cw, nl * lpr);
        let scale = |len: usize, room: usize| (1..=4).rev().find(|s| s * len <= room).unwrap_or(1);
        let (aw, ah) = mode.map_or((TRX_W, TRX_H), |m| (m.hact, m.vact));
        let (sx, sy) = match mode {
            None => (scale(w, 1280), scale(h, 800)),
            Some(_) => {
                let sy = scale(h, ah);
                (scale(w, aw).min(2 * sy), sy)
            }
        };
        let (ws, hs) = (w * sx, h * sy);
        Self {
            on: regs[REG_TRANSPARENCY] & 0x80 != 0,
            cw,
            ch,
            big,
            cpl,
            nl,
            ptr,
            tr: regs[REG_TRANSPARENCY] & 0x0F,
            w,
            h,
            sx,
            sy,
            ws,
            hs,
            x0: aw.saturating_sub(ws) / 2,
            y0: ah.saturating_sub(hs) / 2,
            aw,
            ah,
        }
    }

    /// For each of the frame's output lines, the screen RAM row and character line drawn there, or None: overlay.v's line
    /// counters (:153-179). Each character line repeats sy times, the big font skips every fourth, a row ends at
    /// line ch - 1 (5 bits), and the box starts at line y0 and ends after nl rows.
    fn lines(&self) -> Vec<Option<(usize, usize)>> {
        let (mut row_ptr, mut char_y, mut sv, mut rows_left) = (self.ptr, 0usize, 0usize, self.nl);
        let (mut started, mut line_on) = (false, false);
        let last = self.ch.wrapping_sub(1) & 0x1F;
        (0..self.ah)
            .map(|vy| {
                // cx 16: the previous line's line_on moves the counters on.
                if line_on {
                    if sv != self.sy - 1 {
                        sv += 1;
                    } else {
                        sv = 0;
                        if char_y == last {
                            char_y = 0;
                            row_ptr = (row_ptr + self.cpl) & 0xFFF;
                            rows_left = (rows_left + 0x3F) & 0x3F;
                        } else if self.big && char_y & 3 == 2 {
                            char_y = (char_y + 2) & 0x1F;
                        } else {
                            char_y = (char_y + 1) & 0x1F;
                        }
                    }
                }
                // cx 32: this line's line_on.
                started |= vy == self.y0;
                line_on = self.on && self.w != 0 && rows_left != 0 && started;
                line_on.then_some((row_ptr, char_y))
            })
            .collect()
    }
}

/// The TRX output frame (vic_scaler.v).
const TRX_W: usize = 1920;
const TRX_H: usize = 1080;
/// vic_scaler.v: the C64 window's first raster column and line (50 Hz `X0`, `Y0`; 60 Hz `Y0_60`), the raster column
/// of the first text-area pixel (its `x_text` calibration, T40: 136 in PAL and NTSC), and where its 1600 output
/// pixels start (`X_WIN0`).
pub(crate) const TRX_X0: usize = 96;
const TRX_Y0: usize = 16;
const TRX_Y0_60: usize = 31;
pub(crate) const TRX_X_TEXT: usize = 136;
const TRX_X_WIN0: usize = 160;
/// vic_scaler.v: the 400 VIC columns of the window, and the line where a 60 Hz window wraps to line 0.
const TRX_WIN_W: usize = 400;
const TRX_WRAP_60: usize = 263;
/// vic_scaler.v `palette`: the bitstream's own colours, whatever the firmware writes to C64_PALETTE.
const TRX_PALETTE: [u32; 16] = [
    0x000000, 0xFFFFFF, 0x813338, 0x75CEC8, 0x8E3C97, 0x56AC4D, 0x2E2C9B, 0xEDF171, 0x8E5029, 0x553800, 0xC46C71,
    0x4A4A4A, 0x7B7B7B, 0xA9FF9F, 0x706DEB, 0xB2B2B2,
];

/// S37: the C64 frame as vic_scaler.v puts it into the 1920 × 1080 output, on a `canvas` of that or half its size:
/// a window of 400 VIC columns from raster column 96, four output pixels each, from x 160 (black bars of 160 left and
/// right); 270 lines from raster line 16 at four output lines each, or at 60 Hz (a frame of fewer than 300 lines) 240
/// lines from line 31 at 5, 4, 5, 4 output lines (`acc` += 2 per line, the next VIC line at 9).
///
/// The frame is TRX64's canvas, which starts elsewhere in the raster and is narrower than the window: columns map
/// through the text area's first pixel, lines through the frame's first line, and the window's columns beyond the
/// canvas repeat its edge pixel.
fn draw_c64_trx(frame: &C64Frame, out: &mut [u32], canvas: (usize, usize)) {
    let (cw, ch) = canvas;
    if frame.width == 0 || frame.height == 0 {
        return;
    }
    let k = TRX_W / cw;
    let (text_x, first, lines) = match frame.raster_lines {
        0 => (32, 16, 312),
        n => (frame.text_x, frame.first_line, n),
    };
    let v60 = lines < 300;
    let cols: Vec<Option<usize>> = (0..cw)
        .map(|x| {
            let fx = (x * k).checked_sub(TRX_X_WIN0).filter(|&fx| fx < TRX_WIN_W * 4)?;
            let col = (TRX_X0 + fx / 4 + text_x).saturating_sub(TRX_X_TEXT);
            Some(col.min(frame.width - 1))
        })
        .collect();
    for y in 0..ch {
        let fy = y * k;
        let line = if v60 {
            let ln = fy / 9 * 2 + usize::from(fy % 9 >= 5);
            (TRX_Y0_60 + ln) % TRX_WRAP_60
        } else {
            TRX_Y0 + fy / 4
        };
        let row = if line < first { line + lines } else { line } - first;
        let src = &frame.indices[row.min(frame.height - 1) * frame.width..][..frame.width];
        for (px, col) in out[y * cw..][..cw].iter_mut().zip(&cols) {
            if let Some(col) = col {
                *px = TRX_PALETTE[usize::from(src[*col] & 0x0F)];
            }
        }
    }
}

/// S37, S45 §6: the pixel layer over `out`, a `canvas` of the output `frame` or of half its size (pix_layer.v): output
/// pixel x0 + x of the picture's ow × oh shows source pixel ⌊x · w / ow⌋, line y0 + y source line ⌊y · h / oh⌋, clipped
/// at the frame's edge; with smoothing an axis blends the two samples its position falls between ([`smooth_pixel`]). A
/// pixel equal to the key is transparent, every other one is blended with the global alpha.
fn draw_layer(layer: &TrxLayer, out: &mut [u32], canvas: (usize, usize), frame: (usize, usize)) {
    let (cw, ch) = canvas;
    let k = frame.0 / cw;
    let (w, h, ow, oh) = (layer.w, layer.h, layer.ow.max(1), layer.oh.max(1));
    let colour = |v: u32| if layer.wide { v & 0xFF_FFFF } else { widen_565(v as u16) };
    let (sv, sh) = (layer.smooth_v, layer.smooth_h);
    for y in layer.y0.div_ceil(k)..ch {
        let oy = y * k - layer.y0;
        if oy >= oh {
            break;
        }
        let (m, qv) = (oy * h / oh, (oy * h % oh) * 1024 / oh);
        if m >= h {
            break;
        }
        let src = &layer.pixels[m * w..][..w];
        let below = &layer.pixels[(m + 1).min(h - 1) * w..][..w];
        for x in layer.x0.div_ceil(k)..cw {
            let ox = x * k - layer.x0;
            if ox >= ow {
                break;
            }
            let (i, qh) = (ox * w / ow, (ox * w % ow) * 1024 / ow);
            if i >= w {
                break;
            }
            if !layer.wide && layer.key == Some(src[i] as u16) {
                continue;
            }
            let fg = if sv || sh {
                let col = |j: usize| {
                    let j = j.min(w - 1);
                    [colour(src[j]), colour(if sv { below[j] } else { src[j] })]
                };
                let a = col(i);
                let b = if sh { col(i + 1) } else { a };
                smooth_pixel(a, b, if sv { qv } else { 0 }, if sh { qh } else { 0 })
            } else {
                colour(src[i])
            };
            let px = &mut out[y * cw + x];
            *px = trx_blend(fg, *px, layer.alpha);
        }
    }
}

/// S45 §6: pix_layer.v's bilinear pixel. `a` and `b` are the two source columns, [top, bottom] each, and `qv`, `qh`
/// the vertical and horizontal weights in 1/1024 (0 on an axis that is not smoothed, whose second sample is then the
/// first). Per channel the vertical blend V = (T · 2048 + (B − T)(2 qv + 1)) >> 5 keeps 6 fractional bits; the
/// horizontal one rounds (A · 2048 + (B − A)(2 qh + 1) + 65536) >> 17 to 8 bits (pix_layer.v edges 6-12).
pub fn smooth_pixel(a: [u32; 2], b: [u32; 2], qv: usize, qh: usize) -> u32 {
    let (wv, wh) = (2 * qv as i64 + 1, 2 * qh as i64 + 1);
    let mut out = 0;
    for shift in [16, 8, 0] {
        let ch = |c: u32| i64::from((c >> shift) & 0xFF);
        let v = |[t, bt]: [u32; 2]| (ch(t) * 2048 + (ch(bt) - ch(t)) * wv) >> 5;
        let (va, vb) = (v(a), v(b));
        let tot = va * 2048 + (vb - va) * wh + 65536;
        out |= (((tot >> 17) & 0xFF) as u32) << shift;
    }
    out
}

/// c64_text.v's text area in an output `frame` (S45 §5): each C64 pixel is ST × ST output pixels, ST = min(st_h, st_v)
/// of the frame's size, and the 320 ST × 200 ST area is centred (`XS`, `YS` less the active area's start). At 1080p:
/// 4 × 4 from (320, 140), TRX64's fixed place.
struct TextArea {
    st: usize,
    x: usize,
    y: usize,
}

impl TextArea {
    fn new((fw, fh): (usize, usize)) -> Self {
        let st_h = match fw {
            1280.. => 4,
            960.. => 3,
            640.. => 2,
            _ => 1,
        };
        let st_v = match fh {
            800.. => 4,
            600.. => 3,
            400.. => 2,
            _ => 1,
        };
        let st: usize = st_h.min(st_v);
        TextArea { st, x: fw.saturating_sub(320 * st) / 2, y: fh.saturating_sub(200 * st) / 2 }
    }
}

/// S37: the C64 text layer over `out`, a `canvas` of the output `frame` or of half its size (c64_text.v:281-297): a
/// set glyph bit is its cell's colour RAM colour, a clear one `$D021` when opaque and the picture below otherwise, in
/// vic_scaler.v's palette.
fn draw_text_trx(text: &TrxText, out: &mut [u32], canvas: (usize, usize), frame: (usize, usize)) {
    let (cw, ch) = canvas;
    let k = frame.0 / cw;
    let t = TextArea::new(frame);
    for y in t.y.div_ceil(k)..((t.y + 200 * t.st) / k).min(ch) {
        let line = (y * k - t.y) / t.st;
        for x in t.x.div_ceil(k)..((t.x + 320 * t.st) / k).min(cw) {
            let p = (x * k - t.x) / t.st;
            let (col, bit) = (p / 8, p % 8);
            let glyph = text.glyphs.get(line * 40 + col).copied().unwrap_or(0);
            let px = &mut out[y * cw + x];
            if glyph & 0x80 >> bit != 0 {
                let colour = text.colours.get(line / 8 * 40 + col).copied().unwrap_or(0);
                *px = TRX_PALETTE[usize::from(colour & 0x0F)];
            } else if text.opaque {
                *px = TRX_PALETTE[usize::from(text.background & 0x0F)];
            }
        }
    }
}

/// RGB565 to 0x00RRGGBB, each channel widened by repeating its top bits (pix_layer.v `fg888`), so 0 and full scale
/// stay 0 and 255.
pub fn widen_565(c: u16) -> u32 {
    let c = u32::from(c);
    let (r, g, b) = (c >> 11, (c >> 5) & 0x3F, c & 0x1F);
    (r << 3 | r >> 2) << 16 | (g << 2 | g >> 4) << 8 | (b << 3 | b >> 2)
}

/// `fg` over `bg` per channel with the blend factor `a` (0-256): `bg + ((fg - bg) · a) >> 8`, the shift arithmetic
/// (pix_layer.v E5-E8). The result never leaves 0-255: it lies between bg and fg.
pub fn trx_blend(fg: u32, bg: u32, a: u16) -> u32 {
    let mix = |shift: u32| {
        let (f, b) = (((fg >> shift) & 0xFF) as i32, ((bg >> shift) & 0xFF) as i32);
        ((b + (((f - b) * i32::from(a)) >> 8)) as u32) << shift
    };
    mix(16) | mix(8) | mix(0)
}

/// Whether `font` is a C64 character ROM rather than the firmware's overlay font (issue #3). The overlay font
/// (`roms/chars.bin`, 2 KB) has its glyphs at their ASCII codes, so 'A' is glyph 0x41; the C64 ROM (4 KB) puts 'A'
/// at screen code 1 and a graphics symbol at 0x41. A roms directory built from C64 ROMs therefore draws the whole
/// menu in graphics symbols, which is worth saying rather than drawing.
pub fn looks_like_c64_char_rom(font: &[u8]) -> bool {
    /// 'A' in both fonts, at different places (chars.bin 0x41, character ROM 0x01).
    const A: [u8; 8] = [0x18, 0x3C, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00];
    font.len() >= 0x41 * 8 + 8 && font[8..16] == A && font[0x41 * 8..0x41 * 8 + 8] != A
}

/// Parse `fpga/ip/video/vhdl_gen/font_pkg.vhd` into `Renderer::big_font`: the 1024 36-bit `X"…"`
/// words of `c_font` in order (font_pkg.vhd:5-8).
pub fn parse_font_pkg(src: &str) -> Result<Vec<u64>> {
    let words = src
        .split("X\"")
        .skip(1)
        .map(|s| u64::from_str_radix(s.split('"').next().unwrap_or(""), 16))
        .collect::<Result<Vec<_>, _>>()?;
    if words.len() != FONT_ROWS {
        bail!("font_pkg.vhd: {} font words, expected {FONT_ROWS}", words.len());
    }
    Ok(words)
}

/// chars.bin glyphs 0x00-0x1F as ASCII: line graphics (screen.h:6-24) → `+ - |`, solid bars and logo
/// fragments `#`, alpha/beta `a b`, diamond `*`, ball `o`, blank glyphs (0x00, 0x1B) space.
const LOW_GLYPHS: &[u8; 32] = b" +-+|++++++#++++ab#*######o ####";

/// Whether the overlay is on the picture, as `Renderer::render_scaled` draws it: the chargen's enable bit
/// (`REG_TRANSPARENCY` bit 7), or with the TRX block its overlay box. The text RAM keeps a closed menu's text, so
/// [`text_dump`] alone does not say whether it shows (S50 `the menu shows`).
pub fn overlay_shown(snap: &DisplaySnapshot) -> bool {
    match &snap.trx {
        Some(trx) => TrxBox::new(&snap.regs, trx.mode.as_ref()).on,
        None => Geometry::new(&snap.regs).visible,
    }
}

/// Active text area as ASCII lines (screen codes mapped, trailing spaces trimmed).
///
/// One `\n`-terminated line per ACTIVE_LINES row, starting at POINTER like the chargen. Reverse (bit 7)
/// and colour are dropped, so a selection drawn only with colour (default scheme 1, userinterface.cc:203-208;
/// tree_browser_state.cc:158-159) does not show here. The dump ignores TRANSPARENCY: the firmware keeps
/// the RAM populated while the overlay is hidden (05 Init step 9).
pub fn text_dump(snap: &DisplaySnapshot) -> String {
    let geo = Geometry::new(&snap.regs);
    let mut text = String::with_capacity(geo.rows * (geo.cols + 1));
    for row in 0..geo.rows {
        let line: String = (0..geo.cols)
            .map(|col| match snap.screen.get(geo.cell(row, col)).copied().unwrap_or(0x20) & 0x7F {
                c @ 0x20..=0x7E => c as char,
                c @ 0x00..=0x1F => LOW_GLYPHS[c as usize] as char,
                _ => '#',
            })
            .collect();
        text.push_str(line.trim_end_matches(' '));
        text.push('\n');
    }
    text
}

/// The C64 text screen as ASCII lines: 25 rows of 40, trailing spaces trimmed; empty without a C64.
///
/// Bit 7 (reverse video, the cursor) is dropped, then per character set (docs/specs/S14-c64-trx64.md §9):
/// - `Upper` screen codes: 0x00 `@`, 0x01-0x1A `A`-`Z`, 0x1B-0x1F `[\]^_`, 0x20-0x3F as ASCII, graphics `#`;
/// - `Lower` screen codes: 0x01-0x1A `a`-`z`, 0x41-0x5A `A`-`Z`, the rest as `Upper`;
/// - `Ram`: the Freeze UI's `chars.bin`, read like the overlay (`text_dump`): 0x20-0x7E as ASCII, line graphics.
pub fn c64_text_dump(snap: &DisplaySnapshot) -> String {
    let Some(frame) = &snap.c64 else { return String::new() };
    let glyph = |code: u8| match (frame.charset, code & 0x7F) {
        (C64Charset::Ram, c @ 0x00..=0x1F) => char::from(LOW_GLYPHS[usize::from(c)]),
        (C64Charset::Ram, c @ 0x20..=0x7E) => char::from(c),
        (C64Charset::Lower, c @ 0x01..=0x1A) => char::from(b'`' + c),
        (C64Charset::Lower, c @ 0x41..=0x5A) => char::from(c),
        (C64Charset::Upper | C64Charset::Lower, c @ 0x00..=0x1F) => char::from(b'@' + c),
        (C64Charset::Upper | C64Charset::Lower, c @ 0x20..=0x3F) => char::from(c),
        _ => '#',
    };
    let mut text = String::with_capacity(25 * 41);
    for row in frame.screen.chunks(40).take(25) {
        let line: String = row.iter().map(|&code| glyph(code)).collect();
        text.push_str(line.trim_end_matches(' '));
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    const PAL: [u32; 3] = [0x000000, 0x112233, 0x445566];

    fn firmware_file(rel: &str) -> Option<PathBuf> {
        let root = std::env::var_os("UE2_FIRMWARE")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../firmware/1541ultimate"));
        let path = root.join(rel);
        if path.is_file() {
            Some(path)
        } else {
            eprintln!("skipping: {} not found (set UE2_FIRMWARE)", path.display());
            None
        }
    }

    /// Snapshot with `cols` × `rows` cells, CHAR_WIDTH 8, the given CHAR_HEIGHT and TRANSPARENCY,
    /// blank cells (0x20, attr 0x00) and palette entries 0..3 = `PAL`.
    fn snap(cols: u8, rows: u8, height: u8, transparency: u8) -> DisplaySnapshot {
        let mut regs = [0u8; 16];
        regs[REG_CHARS_PER_LINE] = cols;
        regs[REG_ACTIVE_LINES] = rows;
        regs[REG_CHAR_WIDTH] = 8;
        regs[REG_CHAR_HEIGHT] = height;
        regs[REG_TRANSPARENCY] = transparency;
        let mut palette = vec![0u8; 64];
        for (i, rgb) in PAL.iter().enumerate() {
            palette[i * 4..i * 4 + 3].copy_from_slice(&rgb.to_be_bytes()[1..]);
        }
        DisplaySnapshot { regs, screen: vec![0x20; 4096], color: vec![0; 4096], palette, hdmi: [0; 0x1E], cropper: [0; 4], now_ms: 0, c64: None, trx: None }
    }

    /// A `w` × `h` C64 frame of colour index 3 = `C64_BLUE`.
    fn c64_frame(w: usize, h: usize) -> C64Frame {
        let mut palette = [0; 16];
        palette[3] = C64_BLUE;
        C64Frame { width: w, height: h, indices: vec![3; w * h], palette, screen: vec![0x20; 1000], ..C64Frame::default() }
    }

    const C64_BLUE: u32 = 0x0000_00FF;

    /// An overlay pixel of palette index `i` over `under`: the window is drawn at 50 % ([`blend_half`]).
    fn over(i: usize, under: u32) -> u32 {
        blend_half(PAL[i], under)
    }

    #[test]
    fn overlay_pixels_are_drawn_at_half() {
        assert_eq!(blend_half(0x00FF_FFFF, BACKDROP), 0x0087_8787, "white over the backdrop");
        assert_eq!(blend_half(0x0000_0000, 0x00FF_FFFF), 0x007F_7F7F, "black over white");
        assert_eq!(blend_half(0x0000_00FF, 0x0000_00FF), 0x0000_00FF, "a colour over itself is itself");
    }

    #[test]
    fn render_overlay_over_c64_frame() {
        let mut s = snap(2, 1, 0x09, 0x80); // 16×9 grid, transparent index 0
        s.screen[0] = 0x41;
        s.color[0] = 0x21; // fg 1, bg 2; cell 1 is attr 0x00, all transparent
        s.c64 = Some(c64_frame(20, 11));
        let mut out = Vec::new();
        let mut r = Renderer::new(&font());
        assert_eq!(r.render(&s, &mut out), (20, 11), "canvas covers the frame");
        let px = |out: &[u32], x: usize, y: usize| out[y * 20 + x];
        assert_eq!((px(&out, 0, 0), px(&out, 19, 10)), (C64_BLUE, C64_BLUE), "frame around the grid");
        assert_eq!((px(&out, 2, 1), px(&out, 3, 1)), (over(1, C64_BLUE), over(2, C64_BLUE)), "grid centred at (2, 1), row 80");
        assert!((10..18).all(|x| px(&out, x, 1) == over(0, C64_BLUE)), "a bg-0 cell is the panel: black at half over the C64");

        s.regs[REG_TRANSPARENCY] = 0x00;
        r.render(&s, &mut out);
        assert!(out.iter().all(|&p| p == C64_BLUE), "hidden overlay shows the C64");

        s.c64 = Some(c64_frame(4, 2));
        assert_eq!(r.render(&s, &mut out), (16, 9), "canvas covers the grid");
        let px = |x: usize, y: usize| out[y * 16 + x];
        assert_eq!((px(5, 3), px(6, 3), px(9, 4), px(10, 4)), (BACKDROP, C64_BLUE, C64_BLUE, BACKDROP), "frame centred");
    }

    /// PAL SD as the firmware programs it: `SetVideoMode` (hdmi_scan.cc:34) 720×576 with hsync 64, back porch 68,
    /// vsync 5, back porch 39, and the overlay at X_ON 386 / Y_ON 307 (u64_config.cc:2982).
    fn pal_sd(regs: &mut [u8; 16], hdmi: &mut [u8; 0x1E]) {
        hdmi[1] = 64 / 2;
        hdmi[2] = 68 / 4;
        hdmi[3] = (720 / 8) as u8;
        hdmi[9] = 5;
        hdmi[10] = 39;
        hdmi[11] = (576 / 8) as u8;
        (regs[REG_X_ON_HI], regs[REG_X_ON_LO]) = ((386u16 >> 8) as u8, 386u16 as u8);
        (regs[REG_Y_ON_HI], regs[REG_Y_ON_LO]) = ((307u16 >> 8) as u8, 307u16 as u8);
    }

    /// With the HDMI timing programmed the canvas is the output, the C64 fills it, and the overlay window sits
    /// where X_ON/Y_ON put it: 386 - (64 + 68) = 254 across, 307 - (5 + 39) = 263 down.
    #[test]
    fn render_places_the_window_where_the_output_mode_puts_it() {
        let mut s = snap(40, 25, 0x09, 0x80);
        pal_sd(&mut s.regs, &mut s.hdmi);
        s.screen[0] = 0x41;
        s.color[0] = 0x21; // fg 1, bg 2
        s.c64 = Some(c64_frame(384, 272));
        let mut out = Vec::new();
        let mut r = Renderer::new(&font());
        assert_eq!(r.render(&s, &mut out), (720, 576), "the canvas is the output mode");
        let px = |x: usize, y: usize| out[y * 720 + x];
        assert_eq!((px(0, 0), px(719, 575)), (C64_BLUE, C64_BLUE), "the C64 fills the output");
        assert_eq!((px(254, 263), px(255, 263)), (over(1, C64_BLUE), over(2, C64_BLUE)), "the window starts at (254, 263)");
        assert_eq!(px(253, 263), C64_BLUE, "and not a pixel earlier");
        assert!((262..270).all(|x| px(x, 264) == over(0, C64_BLUE)), "a bg-0 cell is the panel over the C64");

        // A window that reaches past the right edge is clipped, not a panic (1080p: X_ON 1438 + 480 of 1920).
        (s.regs[REG_X_ON_HI], s.regs[REG_X_ON_LO]) = ((700u16 >> 8) as u8, 700u16 as u8);
        assert_eq!(r.render(&s, &mut out), (720, 576));
    }

    #[test]
    fn c64_text_dump_maps_screen_codes() {
        let mut s = DisplaySnapshot::default();
        assert_eq!(c64_text_dump(&s), "");
        let mut frame = c64_frame(1, 1);
        frame.screen[..11].copy_from_slice(&[0x08, 0x05, 0x0C, 0x0C, 0x0F, 0x20, 0x00, 0x1B, 0x1F, 0xB1, 0x40]);
        frame.screen[999] = 0x2E;
        s.c64 = Some(frame);
        let dump = c64_text_dump(&s);
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 25);
        assert_eq!(lines[0], "HELLO @[_1#");
        assert!(lines[1..24].iter().all(|l| l.is_empty()));
        assert_eq!(lines[24], format!("{}.", " ".repeat(39)));

        let frame = s.c64.as_mut().unwrap();
        frame.screen[..11].copy_from_slice(&[0x05, 0x41, 0xDA, 0x5B, 0x31, 0x40, 0x02, 0x20, 0x20, 0x20, 0x20]);
        frame.charset = C64Charset::Lower;
        assert_eq!(c64_text_dump(&s).lines().next(), Some("eAZ#1#b"));
        let frame = s.c64.as_mut().unwrap();
        frame.screen[..11].copy_from_slice(b"SD Card\x02\x06\x7F~");
        frame.charset = C64Charset::Ram;
        assert_eq!(c64_text_dump(&s).lines().next(), Some("SD Card-+#~"), "Freeze UI font");
    }

    /// S07/issue #3: the C64 picture is cropped, scaled by the two scaler ratios and placed by `x_offset` — the
    /// device does not stretch it across the screen. 1080p PAL is the case the firmware's own numbers cover.
    #[test]
    fn the_picture_is_cropped_scaled_and_placed_like_the_device() {
        let mut hdmi = [0u8; 0x1E];
        // hdmi_scan.cc:145-151, e_1920x1080 PAL: SetVicCrop(8, 9, 384, 270), hscaler 0x0C, vscaler 0x08,
        // x_offset 240.
        hdmi[16] = 240;
        hdmi[19] = 0x0C;
        hdmi[20] = 0x08;
        // The firmware writes the size halved, so these are the bytes the register holds.
        let cropper: [u8; 4] = [8, 9, 192, 135];
        let picture = Picture::new(&hdmi, &cropper).expect("the firmware programmed both scalers");
        assert_eq!(picture.crop, (8, 9, 384, 270), "the size registers hold half the size");
        assert_eq!((picture.x, picture.width, picture.height), (240, 1440, 1080));
        assert_eq!(picture.x + picture.width + 240, 1920, "pillarboxed, not stretched across the active area");

        // 720p60: SetVicCrop(8, 0, 384, 240), hscaler 0x09, vscaler 0x15 (SetVideoModeTester, hdmi_scan.cc:106).
        hdmi[19] = 0x09;
        hdmi[20] = 0x15;
        let picture = Picture::new(&hdmi, &[8, 0, 192, 120]).expect("a picture");
        assert_eq!((picture.width, picture.height), (960, 720), "5/2 by 3/1");

        // A code this firmware never writes leaves the picture unplaced, and so does an empty crop.
        hdmi[19] = 0x7F;
        assert_eq!(Picture::new(&hdmi, &cropper), None);
        hdmi[19] = 0x0C;
        assert_eq!(Picture::new(&hdmi, &[8, 9, 0, 0]), None);
    }

    /// Issue #3: the crop's origin counts in the FPGA's stream, not in the TRX64 canvas. Taken as is, 480p left 35
    /// border lines above the text and 5 below it; centred, the borders come out as a C64 has them.
    #[test]
    fn the_crop_is_centred_on_the_canvas() {
        // The PAL canvas: 384x272 from raster line 16, text at lines 51-250 and pixels 32-351.
        let mut frame = c64_frame(384, 272);
        frame.palette[6] = 0x0000_0066;
        for y in 35..235 {
            frame.indices[y * 384 + 32..y * 384 + 352].fill(6);
        }
        // SetVideoModeTester's SetVicCrop(8, 0, 384, 240), shown 1:1.
        let picture = Picture { crop: (8, 0, 384, 240), x: 0, width: 384, height: 240 };
        let mut out = vec![BACKDROP; 384 * 240];
        draw_c64(&frame, Some(Some(&picture)), &mut out, (384, 240), (384, 240));
        let text_rows: Vec<usize> = (0..240).filter(|&y| out[y * 384 + 192] == 0x66).collect();
        assert_eq!((text_rows[0], 239 - text_rows[199]), (19, 21), "border lines above and below the text");
        let text_cols: Vec<usize> = (0..384).filter(|&x| out[120 * 384 + x] == 0x66).collect();
        assert_eq!((text_cols[0], 383 - text_cols[319]), (32, 32), "border pixels left and right");
        assert!(!out.contains(&BACKDROP), "the crop fits the canvas, so no backdrop shows");
    }

    /// Scaled in one step, every C64 column is as wide as its neighbours give or take one target pixel; through the
    /// output mode's 15/8 first and then 2x it would be 2 or 4 wide.
    #[test]
    fn one_step_scaling_keeps_c64_pixels_even() {
        let mut frame = c64_frame(384, 240);
        (frame.palette[1], frame.palette[2]) = (0x11, 0x22);
        for (i, px) in frame.indices.iter_mut().enumerate() {
            *px = 1 + (i % 2) as u8;
        }
        let picture = Picture { crop: (0, 0, 384, 240), x: 0, width: 720, height: 480 };
        let mut out = vec![BACKDROP; 1440 * 960];
        draw_c64(&frame, Some(Some(&picture)), &mut out, (720, 480), (1440, 960));
        let row = &out[500 * 1440..][..1440];
        let mut runs = Vec::new();
        let mut run = 1;
        for w in row.windows(2) {
            if w[0] == w[1] {
                run += 1;
            } else {
                runs.push(run);
                run = 1;
            }
        }
        runs.push(run);
        assert_eq!(runs.len(), 384, "every column shows");
        assert!(runs.iter().all(|r| (3..=4).contains(r)), "3.75 target pixels per column: {runs:?}");
    }

    /// Font with glyph 0x41 = rows 80 01 FF 00 00 00 00 18, all other glyphs blank.
    fn font() -> Vec<u8> {
        let mut font = vec![0u8; 2048];
        font[0x41 * 8..0x41 * 8 + 8].copy_from_slice(&[0x80, 0x01, 0xFF, 0, 0, 0, 0, 0x18]);
        font
    }

    #[test]
    fn render_char_cell_pixels() {
        let mut s = snap(2, 2, 0x09, 0x80);
        s.screen[3] = 0x41; // cell (row 1, col 1)
        s.color[3] = 0x21; // fg 1, bg 2
        let mut out = Vec::new();
        assert_eq!(Renderer::new(&font()).render(&s, &mut out), (16, 18));
        let px = |x: usize, y: usize| out[y * 16 + x];
        assert_eq!((px(8, 9), px(9, 9), px(15, 9)), (over(1, BACKDROP), over(2, BACKDROP), over(2, BACKDROP)), "row 80");
        assert_eq!((px(8, 10), px(15, 10)), (over(2, BACKDROP), over(1, BACKDROP)), "row 01");
        assert!((8..16).all(|x| px(x, 11) == over(1, BACKDROP)), "row FF");
        assert_eq!((px(10, 17), px(11, 17), px(12, 17), px(13, 17)), (over(2, BACKDROP), over(1, BACKDROP), over(1, BACKDROP), over(2, BACKDROP)), "line 8 = 0x18");
        assert!((0..8).all(|x| (0..18).all(|y| px(x, y) == over(0, BACKDROP))), "bg 0 is drawn as the panel, not skipped");
    }

    #[test]
    fn render_line_8_blank_unless_vertical_bar() {
        let mut s = snap(1, 1, 0x09, 0x80);
        s.screen[0] = 0x42;
        s.color[0] = 0x21;
        let mut font = font();
        font[0x42 * 8 + 7] = 0xFF;
        let mut out = Vec::new();
        Renderer::new(&font).render(&s, &mut out);
        assert!(out[56..64].iter().all(|&p| p == over(1, BACKDROP)), "row 7 = FF drawn");
        assert!(out[64..72].iter().all(|&p| p == over(2, BACKDROP)), "line 8 blank for row 7 = FF");
    }

    #[test]
    fn render_reverse_and_transparency() {
        let mut s = snap(1, 1, 0x09, 0x82); // transparent index 2
        s.screen[0] = 0xC1; // reverse 'A'
        s.color[0] = 0x21; // fg 1, bg 2
        let mut out = Vec::new();
        Renderer::new(&font()).render(&s, &mut out);
        assert_eq!((out[0], out[1]), (over(2, BACKDROP), over(1, BACKDROP)), "set bit → bg 2, clear bit → fg 1, both at half; nothing is skipped any more");
    }

    #[test]
    fn render_hidden_and_unprogrammed_are_backdrop() {
        let mut s = snap(40, 25, 0x09, 0x40);
        s.screen.fill(0x41);
        s.color.fill(0x21);
        let mut out = Vec::new();
        let mut r = Renderer::new(&font());
        assert_eq!(r.render(&s, &mut out), (320, 225));
        assert!(out.iter().all(|&p| p == BACKDROP));
        assert_eq!(r.render(&DisplaySnapshot::default(), &mut out), DEFAULT_SIZE);
        assert_eq!(out.len(), 320 * 225);
        assert!(out.iter().all(|&p| p == BACKDROP));
    }

    /// 05 §B cell geometry table: 0x90 = 8×16, 0x5E with CHAR_WIDTH 12 = 12×23.
    #[test]
    fn render_stretch_and_big_font_geometry() {
        let mut out = Vec::new();
        let mut r = Renderer::new(&font());
        let mut s = snap(40, 25, 0x90, 0x80);
        s.screen[0] = 0x41;
        s.color[0] = 0x21;
        assert_eq!(r.render(&s, &mut out), (320, 400));
        assert_eq!((out[0], out[320], out[640]), (over(1, BACKDROP), over(1, BACKDROP), over(2, BACKDROP)), "stretch doubles rows");

        s.regs[REG_CHAR_HEIGHT] = 0x5E;
        s.regs[REG_CHAR_WIDTH] = 12;
        r.big_font[0x41 * 8] = 0xABC_DEF_801;
        r.big_font[0x41 * 8 + 1] = 0x000_000_800;
        assert_eq!(r.render(&s, &mut out), (480, 575));
        let px = |x: usize, y: usize| out[y * 480 + x];
        assert_eq!((px(0, 0), px(11, 0)), (over(1, BACKDROP), over(1, BACKDROP)), "sub-row 0 = 0x801");
        assert_eq!((px(0, 1), px(11, 1)), (over(1, BACKDROP), over(1, BACKDROP)), "sub-row 1 = 0xDEF");
        assert_eq!((px(0, 2), px(11, 2)), (over(1, BACKDROP), over(2, BACKDROP)), "sub-row 2 = 0xABC");
        assert_eq!((px(0, 3), px(1, 3)), (over(1, BACKDROP), over(2, BACKDROP)), "y = 3 skipped, y = 4 is word 1");
    }

    #[test]
    fn render_big_font_fallback_widens_8x8() {
        let r = Renderer::new(&font());
        assert_eq!(r.big_font[0x41 * 8], 0xC00_C00_C00, "0x80 → leftmost 2 of 12 px");
        assert_eq!(r.big_font[0x41 * 8 + 1], 0x001_001_001, "0x01 → rightmost 1 of 12 px");
    }

    #[test]
    fn render_real_chars_bin_glyph() {
        let Some(path) = firmware_file("roms/chars.bin") else { return };
        let mut s = snap(1, 1, 0x09, 0x80);
        s.screen[0] = b'A';
        s.color[0] = 0x01;
        let mut out = Vec::new();
        Renderer::new(&std::fs::read(path).unwrap()).render(&s, &mut out);
        let row1: Vec<bool> = out[8..16].iter().map(|&p| p == over(1, BACKDROP)).collect();
        assert_eq!(row1, [false, false, true, true, true, true, false, false], "chars.bin 'A' row 1 = 0x3C");
    }

    /// Issue #3: the C64 character ROM in a roms directory is the overlay's font only by name.
    #[test]
    fn a_c64_character_rom_is_recognised() {
        let Some(overlay) = firmware_file("roms/chars.bin").and_then(|p| std::fs::read(p).ok()) else { return };
        let Some(c64) = firmware_file("roms/characters.901225-01.bin").and_then(|p| std::fs::read(p).ok()) else {
            return;
        };
        assert!(!looks_like_c64_char_rom(&overlay), "the firmware's own font");
        assert!(looks_like_c64_char_rom(&c64), "the C64 character ROM");
        assert!(!looks_like_c64_char_rom(&[]), "no font at all is someone else's error");
    }

    #[test]
    fn parse_real_font_pkg() {
        let Some(path) = firmware_file("fpga/ip/video/vhdl_gen/font_pkg.vhd") else { return };
        let words = parse_font_pkg(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(words.len(), 1024);
        assert_eq!((words[0x41 * 8], words[0x41 * 8 + 4]), (0x0_2000_0000, 0x3_063F_E3FE), "glyph 'A'");
    }

    #[test]
    fn parse_font_pkg_rejects_bad_input() {
        assert!(parse_font_pkg("X\"000000000\", X\"00000000F\"").is_err(), "too few words");
        assert!(parse_font_pkg(&"X\"00000000G\",".repeat(1024)).is_err(), "bad hex");
    }

    #[test]
    fn text_dump_hello_row() {
        let mut s = snap(40, 3, 0x09, 0x00);
        s.screen[..5].copy_from_slice(b"HELLO");
        s.screen[1] |= 0x80; // reverse / cursor bit is ignored
        s.screen[40..43].copy_from_slice(&[0x06, 0x02, 0x05]); // CHR_UPPER_LEFT, HORIZONTAL, UPPER_RIGHT
        s.screen[119] = b'!';
        assert_eq!(text_dump(&s), format!("HELLO\n+-+\n{}!\n", " ".repeat(39)));
        s.regs[REG_POINTER_LO] = 40;
        s.regs[REG_ACTIVE_LINES] = 1;
        assert_eq!(text_dump(&s), "+-+\n");
        assert_eq!(text_dump(&DisplaySnapshot::default()), "");
    }

    /// pix_layer.v E5-E8 bit for bit: a 9-bit signed difference times the 9-bit factor, bits 15:8 of the product
    /// added to bg in 8 bits.
    fn verilog_blend(fg: u8, bg: u8, galpha: u8) -> u8 {
        let a = i32::from(galpha) + i32::from(galpha >> 7);
        let product = (i32::from(fg) - i32::from(bg)) * a;
        let p8 = (product as u32 >> 8) & 0xFF;
        (u32::from(bg) + p8) as u8
    }

    #[test]
    fn rgb565_widens_by_repeating_the_top_bits() {
        assert_eq!(widen_565(0x0000), 0x00_0000);
        assert_eq!(widen_565(0xFFFF), 0xFF_FFFF);
        assert_eq!((widen_565(0xF800), widen_565(0x07E0), widen_565(0x001F)), (0xFF_0000, 0x00_FF00, 0x00_00FF));
        assert_eq!(widen_565(0x8410), 0x84_8284, "R 10000 -> 10000100, G 100000 -> 10000010");
    }

    #[test]
    fn the_blend_is_the_verilogs_arithmetic() {
        for galpha in [0u8, 1, 127, 128, 200, 254, 255] {
            let a = u16::from(galpha) + u16::from(galpha >> 7);
            for fg in (0..=255u8).step_by(5) {
                for bg in (0..=255u8).step_by(3) {
                    let want = verilog_blend(fg, bg, galpha);
                    let got = trx_blend(u32::from(fg) << 16 | u32::from(bg), u32::from(bg) << 16 | u32::from(fg), a);
                    assert_eq!((got >> 16) as u8, want, "fg {fg} bg {bg} G {galpha}");
                    assert_eq!(got as u8, verilog_blend(bg, fg, galpha), "the other way round");
                }
            }
        }
        assert_eq!(trx_blend(0x12_3456, 0xAB_CDEF, 256), 0x12_3456, "G 255: the layer, exactly");
        assert_eq!(trx_blend(0x12_3456, 0xAB_CDEF, 0), 0xAB_CDEF, "G 0: the picture below");
        assert_eq!(trx_blend(0xFF_0000, 0x00_00FF, 129), 0x80_007E, "G 128: a = 129, the shift floors");
    }

    /// A snapshot with the TRX layer `layer` on, no overlay window and no C64.
    fn trx_snap(layer: TrxLayer) -> DisplaySnapshot {
        DisplaySnapshot { trx: Some(TrxOutput { layer: Some(layer), ..TrxOutput::default() }), ..DisplaySnapshot::default() }
    }

    /// TRX64's layer: S · w by S · h output pixels, nearest.
    fn trx_layer(x0: usize, y0: usize, w: usize, h: usize, scale: usize, pixels: Vec<u16>) -> TrxLayer {
        let pixels = pixels.into_iter().map(u32::from).collect();
        TrxLayer { x0, y0, w, h, ow: scale * w, oh: scale * h, alpha: 256, pixels, ..TrxLayer::default() }
    }

    const RED: u32 = 0xFF_0000;
    const BLUE: u32 = 0x00_00FF;

    #[test]
    fn the_layer_scales_by_s_and_clips_at_the_frame() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let s = trx_snap(trx_layer(10, 20, 2, 1, 3, vec![0xF800, 0x001F]));
        assert_eq!(r.render(&s, &mut out), (1920, 1080));
        let px = |out: &[u32], x: usize, y: usize| out[y * 1920 + x];
        assert!((10..13).all(|x| (20..23).all(|y| px(&out, x, y) == RED)), "3 x 3");
        assert!((13..16).all(|x| px(&out, x, 22) == BLUE));
        assert_eq!((px(&out, 9, 20), px(&out, 16, 20), px(&out, 10, 23)), (0, 0, 0));

        let s = trx_snap(trx_layer(5, 7, 2, 1, 1, vec![0xF800, 0x001F]));
        r.render(&s, &mut out);
        assert_eq!((px(&out, 5, 7), px(&out, 6, 7), px(&out, 7, 7), px(&out, 5, 8)), (RED, BLUE, 0, 0), "1 x 1");

        let s = trx_snap(trx_layer(1918, 1079, 4, 3, 1, vec![0xFFFF; 12]));
        r.render(&s, &mut out);
        assert_eq!(out.iter().filter(|&&p| p != 0).count(), 2, "clipped to 1918-1919 of line 1079");
    }

    #[test]
    fn scale_2_on_even_coordinates_is_built_at_half_size() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let s = trx_snap(trx_layer(100, 50, 2, 2, 2, vec![0xF800, 0x001F, 0x001F, 0xF800]));
        assert_eq!(r.render(&s, &mut out), (960, 540));
        let px = |out: &[u32], x: usize, y: usize| out[y * 960 + x];
        assert_eq!((px(&out, 50, 25), px(&out, 51, 25), px(&out, 50, 26), px(&out, 52, 25)), (RED, BLUE, BLUE, 0));
        let s = trx_snap(trx_layer(101, 50, 2, 2, 2, vec![0xF800; 4]));
        assert_eq!(Renderer::canvas(&s), (1920, 1080), "odd x0");
        let mut s = trx_snap(trx_layer(100, 50, 2, 2, 2, vec![0xF800; 4]));
        s.regs = snap(40, 25, 0x09, 0x80).regs;
        assert_eq!(Renderer::canvas(&s), (1920, 1080), "overlay.v's box on: it does not halve");
        // Resampled to the window's size in one step.
        let s = trx_snap(trx_layer(0, 0, 1, 1, 2, vec![0xF800]));
        r.render_scaled(&s, &mut out, (480, 270));
        assert_eq!((out.len(), out[0], out[1]), (480 * 270, RED, 0));
    }

    #[test]
    fn the_key_is_transparent_and_alpha_blends() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let mut layer = trx_layer(0, 0, 2, 1, 1, vec![0x1234, 0xFFFF]);
        layer.key = Some(0x1234);
        layer.alpha = 129;
        let mut s = trx_snap(layer);
        let mut frame = c64_frame(384, 272);
        frame.indices.fill(1);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 16, 312);
        s.c64 = Some(frame);
        r.render(&s, &mut out);
        assert_eq!(out[0], 0, "keyed: the bar below");
        assert_eq!(out[1], trx_blend(0xFF_FFFF, 0, 129));
        let row = &out[100 * 1920..][..1920];
        assert_eq!((row[159], row[160], row[1759], row[1760]), (0, 0xFF_FFFF, 0xFF_FFFF, 0), "bars of 160");
    }

    #[test]
    fn the_c64_sits_at_4x_as_vic_scaler_puts_it() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let mut s = trx_snap(trx_layer(0, 0, 1, 1, 1, vec![0]));
        s.trx.as_mut().unwrap().layer.as_mut().unwrap().key = Some(0);
        let mut frame = c64_frame(384, 272);
        frame.indices.fill(0);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 16, 312);
        frame.indices[32] = 1; // line 16, the first text-area column
        frame.indices[0] = 2;
        frame.indices[269 * 384 + 383] = 7; // line 285, the window's last
        s.c64 = Some(frame);
        r.render(&s, &mut out);
        let px = |x: usize, y: usize| out[y * 1920 + x];
        let white = TRX_PALETTE[1];
        assert!((320..324).all(|x| (0..4).all(|y| px(x, y) == white)), "raster column 136 at x 160 + 4 * 40");
        assert_eq!((px(319, 0), px(324, 0), px(320, 4)), (0, 0, 0));
        assert!((160..196).all(|x| px(x, 0) == TRX_PALETTE[2]), "columns 96-104 left of the canvas repeat its edge");
        assert_eq!(px(196, 0), 0);
        assert_eq!((px(1724, 1079), px(1724, 1076)), (TRX_PALETTE[7], TRX_PALETTE[7]), "canvas column 383 is window 391");
        assert_eq!(px(1724, 1075), 0);

        // 60 Hz: 240 lines from line 31 at 5, 4, 5, 4 output lines; TRX64's NTSC canvas starts at line 28.
        let mut frame = c64_frame(384, 247);
        frame.indices.fill(0);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 28, 263);
        frame.indices[3 * 384 + 32] = 1; // line 31
        frame.indices[4 * 384 + 32] = 2; // line 32
        frame.indices[242 * 384 + 32] = 7; // line 7 of the next frame, the window's last
        s.c64 = Some(frame);
        r.render(&s, &mut out);
        let px = |x: usize, y: usize| out[y * 1920 + x];
        let col: Vec<u32> = (0..10).map(|y| px(320, y)).collect();
        assert_eq!(col[..5], [white; 5]);
        assert_eq!(col[5..9], [TRX_PALETTE[2]; 4]);
        assert_eq!((px(320, 1079), px(320, 1076)), (TRX_PALETTE[7], TRX_PALETTE[7]), "the last 4 of 9");
        assert_ne!(px(320, 1075), TRX_PALETTE[7]);
    }

    /// A text layer of one cell: glyph line `l` of cell (0, 0) is `glyph[l]`, the colour RAM nibble `colour`.
    fn one_cell(glyph: [u8; 8], colour: u8, opaque: bool) -> TrxText {
        let mut glyphs = vec![0; 8000];
        for (l, g) in glyph.into_iter().enumerate() {
            glyphs[l * 40] = g;
        }
        let mut colours = vec![0; 1000];
        colours[0] = colour;
        TrxText { glyphs, colours, background: 6, opaque, ..TrxText::default() }
    }

    #[test]
    fn paused_the_c64_window_is_black_and_the_text_is_on_top() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let mut frame = c64_frame(384, 272);
        frame.indices.fill(1);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 16, 312);
        let mut s = DisplaySnapshot { c64: Some(frame), ..DisplaySnapshot::default() };
        s.trx = Some(TrxOutput { paused: true, ..TrxOutput::default() });
        assert_eq!(r.render(&s, &mut out), (960, 540), "no layer, no overlay window: half size");
        assert!(out.iter().all(|&p| p == 0), "the window is black while paused");
        // The text over the layer: 4 x 4 per C64 pixel from (320, 140), glyph bit 7 leftmost.
        let layer = trx_layer(160, 0, 1, 1, 2, vec![0x001F]);
        let big = TrxLayer { w: 800, h: 540, ow: 1600, oh: 1080, pixels: vec![0x001F; 800 * 540], ..layer };
        s.trx = Some(TrxOutput {
            layer: Some(big),
            paused: true,
            text: Some(one_cell([0x81, 0, 0, 0, 0, 0, 0, 0x40], 2, false)),
            mode: None,
        });
        let mut full = Vec::new();
        r.render_scaled(&s, &mut full, (1920, 1080));
        let px = |x: usize, y: usize| full[y * 1920 + x];
        let red = TRX_PALETTE[2];
        assert!((320..324).all(|x| (140..144).all(|y| px(x, y) == red)), "bit 7 of line 0");
        assert!((348..352).all(|x| px(x, 140) == red), "bit 0 of line 0");
        assert_eq!((px(324, 140), px(347, 140), px(319, 140), px(320, 144)), (BLUE, BLUE, BLUE, BLUE), "clear bits: the layer");
        assert_eq!((px(324, 168), px(328, 168)), (red, BLUE), "line 7, bit 6");
        assert_eq!((px(159, 140), px(1760, 140)), (0, 0), "the bars");
        // Opaque: clear bits are $D021.
        s.trx.as_mut().unwrap().text.as_mut().unwrap().opaque = true;
        r.render_scaled(&s, &mut full, (1920, 1080));
        assert_eq!((full[140 * 1920 + 324], full[940 * 1920 + 320], full[139 * 1920 + 324]), (TRX_PALETTE[6], BLUE, BLUE));
        // The 960 x 540 build equals the 1920 x 1080 one scaled down.
        let mut half = Vec::new();
        assert_eq!(r.render(&s, &mut half), (960, 540));
        assert!((0..540).all(|y| (0..960).all(|x| half[y * 960 + x] == full[2 * y * 1920 + 2 * x])));
    }
    /// Chargen registers: `cpl` × `nl` cells `cw` wide, CHAR_HEIGHT `height`, TRANSPARENCY `transparency`.
    fn trx_regs(cpl: u8, nl: u8, cw: u8, height: u8, transparency: u8) -> [u8; 16] {
        let mut regs = [0u8; 16];
        (regs[REG_CHARS_PER_LINE], regs[REG_ACTIVE_LINES], regs[REG_CHAR_WIDTH]) = (cpl, nl, cw);
        (regs[REG_CHAR_HEIGHT], regs[REG_TRANSPARENCY]) = (height, transparency);
        regs
    }

    #[test]
    fn the_trx_box_is_scaled_into_1280_x_800_and_centred() {
        let geo = |b: &TrxBox| (b.w, b.h, b.sx, b.sy, b.ws, b.hs, b.x0, b.y0);
        // The firmware's SD settings: 40 x 25 of 8 x 9.
        assert_eq!(geo(&TrxBox::new(&trx_regs(40, 25, 8, 9, 0xC0), None)), (320, 225, 4, 3, 1280, 675, 320, 202));
        // 1080p settings: 40 x 25 of 12 x 23, big font: 18 of the 23 lines are drawn (23 - 23 / 4).
        assert_eq!(geo(&TrxBox::new(&trx_regs(40, 25, 12, 0x40 | 23, 0x80), None)), (480, 450, 2, 1, 960, 450, 480, 315));
        // 80 x 30 of 8 x 9 and 60 x 30 of 8 x 9 (the register reset values).
        assert_eq!(geo(&TrxBox::new(&trx_regs(80, 30, 8, 9, 0x80), None)), (640, 270, 2, 2, 1280, 540, 320, 270));
        assert_eq!(geo(&TrxBox::new(&trx_regs(60, 30, 8, 9, 0x80), None)), (480, 270, 2, 2, 960, 540, 480, 270));
        // Too big for the frame: scale 1 from the corner.
        assert_eq!(geo(&TrxBox::new(&trx_regs(255, 63, 15, 31, 0x80), None)), (3825, 1953, 1, 1, 3825, 1953, 0, 0));
        // Odd room: the first pixel is rounded down.
        assert_eq!(geo(&TrxBox::new(&trx_regs(3, 1, 7, 7, 0x80), None)), (21, 7, 4, 4, 84, 28, 918, 526));
        // X_ON/Y_ON and the pointer's top bits change nothing but the pointer's 12 bits.
        let mut regs = trx_regs(40, 25, 8, 9, 0xC0);
        (regs[REG_X_ON_HI], regs[REG_X_ON_LO], regs[REG_Y_ON_HI], regs[REG_Y_ON_LO]) = (5, 0x9E, 0, 0x2D);
        (regs[REG_POINTER_HI], regs[REG_POINTER_LO]) = (0x7F, 0xFF);
        let b = TrxBox::new(&regs, None);
        assert_eq!((geo(&b), b.ptr), ((320, 225, 4, 3, 1280, 675, 320, 202), 0xFFF));
    }

    #[test]
    fn the_trx_box_lines_follow_overlay_v_counters() {
        // 2 rows of 3 lines at 4 x 4 (h 6): from line 528, each character line 4 times, then the next row.
        let b = TrxBox::new(&trx_regs(2, 2, 8, 3, 0x80), None);
        let lines = b.lines();
        assert_eq!((b.sy, b.y0), (4, 528));
        assert_eq!(lines[527], None);
        let want: Vec<_> = (0..24).map(|i| Some((if i < 12 { 0 } else { 2 }, i / 4 % 3))).collect();
        assert_eq!(lines[528..552], want[..]);
        assert_eq!(lines[552], None);
        // The big font skips every fourth line: 7 lines of 0, 1, 2, 4, 5, 6 ... at sy 4 from y0.
        let b = TrxBox::new(&trx_regs(1, 1, 12, 0x40 | 7, 0x80), None);
        let drawn: Vec<usize> = b.lines().into_iter().flatten().map(|(_, y)| y).step_by(b.sy).collect();
        assert_eq!(drawn, [0, 1, 2, 4, 5, 6]);
        // The pointer and its rows wrap at 4 K.
        let mut regs = trx_regs(40, 2, 8, 1, 0x80);
        (regs[REG_POINTER_HI], regs[REG_POINTER_LO]) = (0x0F, 0xF0);
        let rows: Vec<usize> = TrxBox::new(&regs, None).lines().into_iter().flatten().map(|(p, _)| p).collect();
        assert_eq!((rows[0], rows[rows.len() - 1]), (0xFF0, 0x018));
        // Off, or no width: no line.
        assert!(TrxBox::new(&trx_regs(40, 25, 8, 9, 0x40), None).lines().iter().all(Option::is_none));
        assert!(TrxBox::new(&trx_regs(40, 25, 0, 9, 0x80), None).lines().iter().all(Option::is_none));
    }

    /// A TRX snapshot with the layer off, a C64 frame of index `c64` everywhere and chargen registers `regs`; palette
    /// entries 0..3 = `PAL`, cell 0 = screen code 0x41 ([`font`]: lines 0x80, 0x01, 0xFF) in colour `attr`.
    fn trx_overlay_snap(regs: [u8; 16], attr: u8) -> DisplaySnapshot {
        let mut s = snap(1, 1, 9, 0);
        s.regs = regs;
        (s.screen[0], s.color[0]) = (0x41, attr);
        let mut frame = c64_frame(384, 272);
        frame.indices.fill(1);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 16, 312);
        s.c64 = Some(frame);
        s.trx = Some(TrxOutput::default());
        s
    }

    #[test]
    fn the_trx_box_is_opaque_and_dims_the_c64_where_transparent() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        // 40 x 25 of 8 x 9 at 4 x 3 from (320, 202), transparent index 0; cell 0 in colour 1 on 2.
        let s = trx_overlay_snap(trx_regs(40, 25, 8, 9, 0x80), 0x21);
        assert_eq!(r.render(&s, &mut out), (1920, 1080));
        let px = |x: usize, y: usize| out[y * 1920 + x];
        let white = TRX_PALETTE[1];
        let half = 0x7F_7F7F;
        assert!((320..324).all(|x| (202..205).all(|y| px(x, y) == PAL[1])), "line 0 bit 7: colour 1, 4 x 3, opaque");
        assert_eq!((px(324, 202), px(351, 204), px(320, 205)), (PAL[2], PAL[2], PAL[2]), "clear bits: colour 2");
        assert_eq!((px(347, 205), px(348, 205), px(351, 207)), (PAL[2], PAL[1], PAL[1]), "line 1 bit 0");
        // Cell 1: blank (0x20, attr 0): index 0 is the transparent one, the C64 at half brightness.
        assert_eq!((px(352, 202), px(1599, 876)), (half, half));
        assert_eq!((px(319, 202), px(320, 201), px(1600, 876), px(1599, 877)), (white, white, white, white), "outside");
        // X_ON/Y_ON are not read.
        let mut s2 = trx_overlay_snap(trx_regs(40, 25, 8, 9, 0x80), 0x21);
        (s2.regs[REG_X_ON_HI], s2.regs[REG_X_ON_LO], s2.regs[REG_Y_ON_HI], s2.regs[REG_Y_ON_LO]) = (1, 0x2C, 0, 0xEB);
        let mut out2 = Vec::new();
        r.render(&s2, &mut out2);
        assert!(out == out2, "X_ON/Y_ON moved the box");
        // Transparent index 1: the glyph's pixels show the C64 dimmed, the background (2) is opaque.
        let s = trx_overlay_snap(trx_regs(40, 25, 8, 9, 0x81), 0x21);
        r.render(&s, &mut out);
        let px = |x: usize, y: usize| out[y * 1920 + x];
        assert_eq!((px(320, 202), px(324, 202), px(352, 202)), (half, PAL[2], PAL[0]));
        // Off: the C64 alone, at half size.
        let s = trx_overlay_snap(trx_regs(40, 25, 8, 9, 0x01), 0x21);
        assert_eq!(r.render(&s, &mut out), (960, 540));
        assert!(out.iter().all(|&p| p == white || p == 0), "no box");
    }

    #[test]
    fn without_trx_the_overlay_window_is_unchanged() {
        // The same registers without the TRX block: X_ON/Y_ON place it 1:1, mixed at half strength.
        let mut s = trx_overlay_snap(trx_regs(40, 25, 8, 9, 0x80), 0x21);
        s.trx = None;
        s.c64 = None;
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        assert_eq!(r.render(&s, &mut out), (320, 225));
        assert_eq!((out[0], out[1], out[320 * 225 - 1]), (over(1, BACKDROP), over(2, BACKDROP), over(0, BACKDROP)));
    }

    /// S45: the MultiCore host's mode `m` as the picture takes it.
    fn mode(m: u8) -> TrxMode {
        let r = crate::devices::hdmi_mode::row_of(m).unwrap();
        TrxMode { hact: r.hact as usize, vact: r.vact as usize, c64: r.locked }
    }

    fn mc_snap(layer: Option<TrxLayer>, m: u8) -> DisplaySnapshot {
        let trx = TrxOutput { layer, mode: Some(mode(m)), ..TrxOutput::default() };
        DisplaySnapshot { trx: Some(trx), ..DisplaySnapshot::default() }
    }

    /// S45 T4: the picture is the mode's active area; output pixel x of the layer shows source pixel ⌊x · w / ow⌋,
    /// line y source line ⌊y · h / oh⌋, clipped at the active area.
    #[test]
    fn s45_t4_the_layer_is_shown_at_its_output_size() {
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        assert_eq!(r.render(&mc_snap(None, 6), &mut out), (320, 240), "480p, nothing to show: half size");
        assert_eq!(Renderer::output_size(&mc_snap(None, 6)), (640, 480), "S45 T9: a png is the output's size");
        let trx64 = DisplaySnapshot { trx: Some(TrxOutput::default()), ..DisplaySnapshot::default() };
        assert_eq!(Renderer::output_size(&trx64), (1920, 1080));
        assert_eq!(r.render(&mc_snap(None, 0), &mut out), (360, 288), "576p");
        assert_eq!(r.render(&mc_snap(None, 7), &mut out), (640, 360), "720p");
        let pixels = vec![0xF800, 0x07E0, 0x001F, 0xFFFF, 0x0000, 0xF81F];
        let layer = TrxLayer { x0: 10, y0: 20, w: 3, h: 2, ow: 7, oh: 5, alpha: 256, pixels, ..TrxLayer::default() };
        assert_eq!(r.render(&mc_snap(Some(layer.clone()), 6), &mut out), (640, 480));
        for (y, x) in (0..5).flat_map(|y| (0..7).map(move |x| (y, x))) {
            let want = widen_565(layer.pixels[y * 2 / 5 * 3 + x * 3 / 7] as u16);
            assert_eq!(out[(20 + y) * 640 + 10 + x], want, "({x}, {y})");
        }
        assert_eq!((out[20 * 640 + 17], out[25 * 640 + 10], out[19 * 640 + 10]), (0, 0, 0), "outside the picture");
        // Cut at the right and bottom edges of the active area.
        let edge = TrxLayer { x0: 636, y0: 477, ..layer.clone() };
        r.render(&mc_snap(Some(edge), 6), &mut out);
        assert_eq!(out[479 * 640 + 639], widen_565(0x07E0), "x 3 shows source 1, y 2 source line 0");
        // 2 x 2 blocks on even coordinates halve; TRX64's S = 2 is the same layer.
        let lvgl = TrxLayer { x0: 0, y0: 0, w: 320, h: 240, ow: 640, oh: 480, pixels: vec![0x001F; 320 * 240], ..layer };
        assert_eq!(r.render(&mc_snap(Some(lvgl.clone()), 6), &mut out), (320, 240));
        assert!(out.iter().all(|&p| p == widen_565(0x001F)));
        let smooth = TrxLayer { smooth_h: true, ..lvgl };
        assert_eq!(r.render(&mc_snap(Some(smooth), 6), &mut out), (640, 480), "smoothing does not halve");
    }

    /// S45 T5: pix_layer.v's bilinear arithmetic, and the edge pixel paired with itself.
    #[test]
    fn s45_t5_smoothing_follows_pix_layer_v() {
        let (k, red) = (0x00_0000, 0xFF_0000);
        assert_eq!(smooth_pixel([k, k], [red, red], 0, 512), 0x80_0000, "half way: 16320 · 1025 + 65536 >> 17 = 128");
        assert_eq!(smooth_pixel([k, red], [k, red], 512, 0), 0x80_0000, "vertical: 261375 >> 5 = 8167, rounded 128");
        assert_eq!(smooth_pixel([k, k], [red, red], 0, 0), 0, "weight 1/2048");
        assert_eq!(smooth_pixel([k, k], [red, red], 0, 1023), red, "weight 2047/2048");
        assert_eq!(smooth_pixel([0x12_3456, 0x12_3456], [0x12_3456, 0x12_3456], 300, 700), 0x12_3456, "flat stays flat");
        // A 2 × 1 picture (black, white; format 2) four pixels wide: 0, half, then the last pixel with itself.
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let layer = TrxLayer {
            w: 2,
            h: 1,
            ow: 4,
            oh: 1,
            smooth_h: true,
            wide: true,
            alpha: 256,
            pixels: vec![0, 0xFF_FFFF],
            ..TrxLayer::default()
        };
        r.render(&mc_snap(Some(layer), 6), &mut out);
        assert_eq!(out[..4], [0, 0x80_8080, 0xFF_FFFF, 0xFF_FFFF]);
    }

    /// S45 T6: the box, the text area and the C64 follow the mode: the box inside the active area with SX ≤ 2 · SY,
    /// the text at ST = min(st_h, st_v) centred, the C64 on the 1080p rows only.
    #[test]
    fn s45_t6_box_text_and_c64_per_mode() {
        let geo = |b: &TrxBox| (b.sx, b.sy, b.ws, b.hs, b.x0, b.y0);
        let sd = trx_regs(40, 25, 8, 9, 0xC0);
        assert_eq!(geo(&TrxBox::new(&sd, Some(&mode(6)))), (2, 2, 640, 450, 0, 15));
        assert_eq!(geo(&TrxBox::new(&sd, Some(&mode(7)))), (4, 3, 1280, 675, 0, 22));
        assert_eq!(geo(&TrxBox::new(&sd, Some(&mode(2)))), (4, 4, 1280, 900, 320, 90), "1080p: the whole area");
        let big = trx_regs(40, 25, 12, 0x40 | 23, 0x80);
        assert_eq!(geo(&TrxBox::new(&big, Some(&mode(6)))), (1, 1, 480, 450, 80, 15));
        assert_eq!(geo(&TrxBox::new(&trx_regs(3, 25, 7, 23, 0x80), Some(&mode(6)))), (2, 1, 42, 575, 299, 0), "SX ≤ 2 SY");
        assert_eq!(TrxBox::new(&sd, Some(&mode(6))).lines().len(), 480);
        let area = |f| {
            let t = TextArea::new(f);
            (t.st, t.x, t.y)
        };
        assert_eq!(area((1920, 1080)), (4, 320, 140), "TRX64's place");
        assert_eq!(area((640, 480)), (2, 0, 40));
        assert_eq!(area((720, 576)), (2, 40, 88));
        assert_eq!(area((1280, 720)), (3, 160, 60));
        assert_eq!(area((800, 600)), (2, 80, 100));
        // The text at 480p: 2 × 2 per C64 pixel from (0, 40).
        let mut r = Renderer::new(&font());
        let mut out = Vec::new();
        let mut s = mc_snap(None, 6);
        s.trx.as_mut().unwrap().text = Some(one_cell([0x80, 0, 0, 0, 0, 0, 0, 0], 2, false));
        assert_eq!(r.render(&s, &mut out), (320, 240), "ST 2 from (0, 40) halves");
        r.render_scaled(&s, &mut out, (640, 480));
        let red = TRX_PALETTE[2];
        assert!((0..2).all(|x| (40..42).all(|y| out[y * 640 + x] == red)), "bit 7 of line 0");
        assert_eq!((out[40 * 640 + 2], out[39 * 640], out[42 * 640]), (0, 0, 0));
        // The C64: black at 480p, as TRX64's host at 1080p.
        let mut frame = c64_frame(384, 272);
        frame.indices.fill(1);
        (frame.text_x, frame.first_line, frame.raster_lines) = (32, 16, 312);
        let mut s = mc_snap(None, 6);
        s.c64 = Some(frame.clone());
        r.render(&s, &mut out);
        assert!(out.iter().all(|&p| p == 0), "no C64 off the 1080p rows");
        let mut s = mc_snap(None, 2);
        s.c64 = Some(frame.clone());
        let mut on_mc = Vec::new();
        r.render(&s, &mut on_mc);
        s.trx.as_mut().unwrap().mode = None;
        r.render(&s, &mut out);
        assert!(on_mc == out && out.contains(&TRX_PALETTE[1]), "1080p 50: vic_scaler's picture");
    }
}
