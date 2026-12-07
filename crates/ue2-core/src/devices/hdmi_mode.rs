//! S45: the MultiCore host's HDMI modes (host/hdmi_modes.vh, hdmi_timing.v) and its mode request (mode_req.v) in the
//! overlay window at 0x10144F00, and the large cores' own copies of both (cores/<core>/mono/host). Spec:
//! docs/specs/S45-multicore-video.md.

use crate::time::CLOCK_HZ;

/// One row of hdmi_modes.vh `hm_row`: active area, porches and sync per axis, and the pixel clock (`hm_rate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub hact: u32,
    pub hfp: u32,
    pub hsync: u32,
    pub hbp: u32,
    pub vact: u32,
    pub vfp: u32,
    pub vsync: u32,
    pub vbp: u32,
    /// Pixel clock in Hz.
    pub rate: u32,
    /// `hm_locked`: the row's frame is the VIC frame (the host's two 1080p rows, row 14 of the Amiga table, every
    /// row of c64scpu's).
    pub locked: bool,
    /// The CEA-861 video code (`hm_row` vic), 0 for the PC rows.
    pub vic: u8,
    /// `hpol`, `vpol` (equal on every row): the syncs are positive.
    pub pos_sync: bool,
}

impl Row {
    /// hdmi_timing.v `xact0`, `yact0`: blank pixels before the active ones on a line, blank lines before the active
    /// ones in a frame.
    pub fn xact0(&self) -> u32 {
        self.hfp + self.hsync + self.hbp
    }

    pub fn yact0(&self) -> u32 {
        self.vfp + self.vsync + self.vbp
    }

    pub fn htot(&self) -> u32 {
        self.xact0() + self.hact
    }

    pub fn vtot(&self) -> u32 {
        self.yact0() + self.vact
    }

    /// `lines` output lines in emulator clocks.
    pub fn lines_clocks(&self, lines: u32) -> u64 {
        u64::from(lines) * u64::from(self.htot()) * CLOCK_HZ / u64::from(self.rate)
    }

    /// One frame in emulator clocks.
    pub fn frame_clocks(&self) -> u64 {
        self.lines_clocks(self.vtot())
    }
}

#[allow(clippy::too_many_arguments)]
const fn row(
    vic: u8,
    hact: u32,
    hfp: u32,
    hsync: u32,
    hbp: u32,
    vact: u32,
    vfp: u32,
    vsync: u32,
    vbp: u32,
    rate: u32,
    locked: bool,
    pos_sync: bool,
) -> Option<Row> {
    Some(Row { hact, hfp, hsync, hbp, vact, vfp, vsync, vbp, rate, locked, vic, pos_sync })
}

/// hdmi_modes.vh, row m = family × 6 + hdmi; rows 3, 4 and 5 (50 Hz PC modes) do not exist (`hm_valid`).
pub const ROWS: [Option<Row>; 12] = [
    row(17, 720, 12, 64, 68, 576, 5, 5, 39, 27_067_117, false, false),
    row(19, 1280, 440, 40, 220, 720, 5, 5, 20, 74_434_572, false, true),
    row(31, 1920, 528, 44, 148, 1080, 4, 5, 36, 148_869_143, true, true),
    None,
    None,
    None,
    row(1, 640, 16, 96, 48, 480, 10, 2, 33, 25_125_345, false, false),
    row(4, 1280, 110, 40, 220, 720, 5, 5, 20, 74_035_605, false, true),
    row(16, 1920, 88, 44, 148, 1080, 4, 5, 36, 148_071_211, true, true),
    row(0, 800, 40, 124, 88, 600, 20, 5, 25, 41_051_794, false, true),
    row(0, 1024, 24, 136, 160, 768, 3, 6, 29, 64_995_343, false, false),
    row(0, 1280, 48, 112, 248, 1024, 1, 3, 24, 106_548_910, false, true),
];

/// hdmi_modes_amiga.vh rows 12, 13 and 14 (T188's Amiga rows: 576p, 720p and 1080p at 50 Hz, one HDMI frame per
/// Amiga frame), which mode_req.v runs for rows 0-2 while Frame follow is on; rows 0-11 are the host's.
const AMIGA_ROWS: [Option<Row>; 3] = [
    row(17, 720, 15, 64, 68, 576, 5, 5, 39, 27_050_460, false, false),
    row(19, 1280, 438, 40, 220, 720, 4, 5, 20, 73_957_821, false, true),
    row(31, 1920, 526, 44, 148, 1080, 4, 5, 36, 148_150_412, true, true),
];

/// scpu_hdmi_modes.vh: c64scpu's seven rows, every one locked to the VIC frame (rows 3-5, 10 and 11 do not exist).
/// The pixel clock is `hm_rate`, the one of the family's first System Mode (PAL, NTSC).
const SCPU_ROWS: [Option<Row>; 12] = [
    row(17, 720, 12, 64, 68, 576, 5, 5, 39, 27_067_117, true, false),
    row(19, 1280, 440, 40, 220, 720, 5, 5, 20, 74_434_572, true, true),
    row(31, 1920, 528, 44, 148, 1080, 4, 5, 36, 148_869_143, true, true),
    None,
    None,
    None,
    row(1, 640, 16, 96, 48, 480, 11, 2, 33, 25_173_611, true, false),
    row(4, 1280, 110, 40, 220, 720, 5, 5, 20, 74_031_235, true, true),
    row(16, 1920, 88, 44, 148, 1080, 4, 5, 36, 148_062_470, true, true),
    row(0, 800, 40, 124, 88, 600, 20, 5, 25, 40_907_118, true, true),
    None,
    None,
];

/// scpu_hdmi_modes.vh `hm_rate_alt`: c64scpu's pixel clock in the family's second System Mode (NTSC-50, PAL-60).
const SCPU_RATE_ALT: [u32; 12] =
    [27_116_090, 74_569_247, 149_138_494, 0, 0, 0, 25_203_963, 74_120_494, 148_240_988, 40_956_439, 0, 0];

/// mode_req.v's reset value: 1080p 50.
pub const ROW_POWER_ON: u8 = 2;

/// Row `m` of the host's table, None for one that does not exist.
pub fn row_of(m: u8) -> Option<Row> {
    ROWS.get(usize::from(m)).copied().flatten()
}

/// Row `m` of `kind`'s table; `alt`: the System Mode is the family's second one (NTSC-50, PAL-60), whose pixel clock
/// only c64scpu's table gives (hdmi_out.v `hm_rate_alt`).
pub fn row_in(kind: ModeReqKind, m: u8, alt: bool) -> Option<Row> {
    let i = usize::from(m);
    match kind {
        ModeReqKind::Scpu => {
            let r = SCPU_ROWS.get(i).copied().flatten()?;
            Some(if alt { Row { rate: SCPU_RATE_ALT[i], ..r } } else { r })
        }
        ModeReqKind::Amiga if (12..15).contains(&i) => AMIGA_ROWS[i - 12],
        _ => row_of(m),
    }
}

/// videomode.cc `video_mode_index` of a hand-over video word (`video_pack`: b31 set, b15:8 the system, b7:0 the
/// HDMI mode), None for a word that names no row.
pub fn row_of_video(word: u32) -> Option<u8> {
    if word & 0x8000_0000 == 0 {
        return None;
    }
    let (sys, hdmi) = ((word >> 8) & 0xFF, word & 0xFF);
    // VID_SYS_NTSC60 is 1 (videomode.h); VID_HDMI_COUNT is 6.
    let m = if sys == 1 { 6 } else { 0 } + hdmi;
    (hdmi < 6).then_some(m as u8).filter(|&m| row_of(m).is_some())
}

/// mode_ctl.v `v60` of a hand-over video word's system (`VID_SYS_*`: 0 PAL, 1 NTSC, 2 PAL-60, 3 NTSC-50): the 60 Hz
/// family for NTSC and PAL-60. False for a word with no mode.
pub fn v60_of_video(word: u32) -> bool {
    word & 0x8000_0000 != 0 && matches!((word >> 8) & 0xFF, 1 | 2)
}

/// mode_ctl.v's System Mode of a hand-over video word is the family's second one (PAL-60, NTSC-50: `VID_SYS_*` 2 and
/// 3). False for a word with no mode.
pub fn alt_of_video(word: u32) -> bool {
    word & 0x8000_0000 != 0 && matches!((word >> 8) & 0xFF, 2 | 3)
}

/// The overlay window's offsets of mode_req.v (`addr` 0x4F00-0x4F0C; which of them answer is the copy's).
pub const REQ: u32 = 0x4F00;
const SCALE_AT: u32 = 0x4F01;
const FOLLOW_AT: u32 = 0x4F02;
const MAGIC_AT: u32 = 0x4F04;
const VERSION_AT: u32 = 0x4F05;
const FLAGS_AT: u32 = 0x4F06;
const MODE_AT: u32 = 0x4F07;
const SEEN_AT: u32 = 0x4F08;
const DONE_AT: u32 = 0x4F09;
pub const AV_AT: u32 = 0x4F0A;
const SMOOTH_AT: u32 = 0x4F0B;
const FOLLOW_READ_AT: u32 = 0x4F0C;
/// `av_reg`'s reset value: RGB on (T265 D9).
pub const AV_POWER_ON: u8 = 0x01;
/// c64scpu's scale at power up: Fit (`sc_val`).
pub const SCALE_POWER_ON: u8 = 1;

/// S45 §4: whose copy of mode_req.v and the HDMI table answers. DFX cores run in the host and get the host's; a large
/// core is a bitstream of its own and builds its copy from cores/<core>/mono/host (the profile's `mode_req`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModeReqKind {
    /// host/mode_req.v, version 2; the large cores whose copy differs only in comments (vc20, c264, cpc, neogeo, nes,
    /// pet, snes, zx, zxnext) too.
    #[default]
    Host,
    /// cores/c128: 0x4F0A keeps b4:0 (b4 the menu), no colour setting (0x4F06 b5 reads 0).
    C128,
    /// cores/diag: version 1, no A/V port register (0x4F06 b6:5 read 0).
    Diag,
    /// cores/amiga, amiga1200: version 4, the Amiga table (rows 12-14) and Frame follow (0x4F02, 0x4F0C).
    Amiga,
    /// cores/c64scpu: version 3, c64_type 1, seven locked rows with a fallback, the scale (0x4F01) and the smoothing
    /// (0x4F0B); 0x4F0A reads the scale.
    Scpu,
}

impl ModeReqKind {
    /// The profile's names.
    pub const NAMES: [(&'static str, ModeReqKind); 5] = [
        ("host", ModeReqKind::Host),
        ("c128", ModeReqKind::C128),
        ("diag", ModeReqKind::Diag),
        ("amiga", ModeReqKind::Amiga),
        ("scpu", ModeReqKind::Scpu),
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(n, _)| *n == name).map(|&(_, k)| k)
    }

    /// 0x4F05.
    fn version(self) -> u8 {
        match self {
            ModeReqKind::Host | ModeReqKind::C128 => 2,
            ModeReqKind::Diag => 1,
            ModeReqKind::Amiga => 4,
            ModeReqKind::Scpu => 3,
        }
    }

    /// 0x4F06 b6:5: the A/V port register is there, its colour setting (b6:5 of 0x4F0A) is there.
    fn av_flags(self) -> u8 {
        match self {
            ModeReqKind::Host | ModeReqKind::Amiga => 0x60,
            ModeReqKind::C128 | ModeReqKind::Scpu => 0x40,
            ModeReqKind::Diag => 0x00,
        }
    }

    /// The bits of a 0x4F0A write the register keeps, None without the register: b1:0 mode, b3:2 standard and b6:5
    /// colour system in the host's (b4 and b7 read 0); b4:0, b4 the menu, in c128's and c64scpu's.
    fn av_kept(self) -> Option<u8> {
        match self {
            ModeReqKind::Host | ModeReqKind::Amiga => Some(0x6F),
            ModeReqKind::C128 | ModeReqKind::Scpu => Some(0x1F),
            ModeReqKind::Diag => None,
        }
    }
}

/// mode_req.v as the apps see it. A request is taken at once: the processed count follows the written one, the new
/// row runs, and running, pix_locked and gt_ready stay set (the device needs some clocks and a relock for it).
///
/// A C64-type core (`c64_type`) is held to the System Mode's family: the family part of the accepted request is
/// replaced by `fam_v60`, also when the family changes later, and only a request whose row in that family is locked
/// is accepted. A frame-buffer core takes the request as it is.
///
/// The large cores' copies ([`ModeReqKind`]): c64scpu's is always C64-type and falls back to the family's 576p where
/// the request's row does not exist in the other family (800 × 600 has no 50 Hz row); the Amiga's runs rows 0-2 as
/// its rows 12-14 while Frame follow is on and reports the requested row at 0x4F07. The scale and the smoothing are
/// taken at once (the copy takes them at the next frame start).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModeReq {
    /// Whose copy answers.
    pub kind: ModeReqKind,
    /// The row running (`vm_mode`, `mode_q`).
    pub row: u8,
    /// The accepted request (`req_m`).
    pub req: u8,
    /// Requests written and processed (8 bits each).
    pub written: u8,
    pub processed: u8,
    /// The last request was refused.
    pub refused: bool,
    /// The core is a C64-type one (`c64_type`). Every top.v ties it to 0 and c64scpu's copy has it as a constant 1;
    /// a core profile can set it (S45 §4).
    pub c64_type: bool,
    /// The System Mode's family is the 60 Hz one (`fam_v60`, mode_ctl.v `cdce_v60`).
    pub v60: bool,
    /// The System Mode is the family's second one (NTSC-50, PAL-60): c64scpu's pixel clocks are `hm_rate_alt`.
    pub alt: bool,
    /// The A/V port register at 0x4F0A (`av_reg`).
    pub av: u8,
    /// c64scpu: the scale (0 Integer, 1 Fit, 2 Fill) and the smoothing.
    pub scale: u8,
    pub smooth: bool,
    /// The Amiga's Frame follow (`fol`).
    pub follow: bool,
}

impl ModeReq {
    /// At power on, or with the row and the System Mode the hand-over page names (S45 §4); a row `kind`'s table does
    /// not have starts as the power-on row.
    pub fn new(kind: ModeReqKind, row: u8, v60: bool, alt: bool) -> Self {
        let row = if row_in(kind, row, alt).is_some() && row < 12 { row } else { ROW_POWER_ON };
        let mut m = ModeReq {
            kind,
            row,
            req: row,
            written: 0,
            processed: 0,
            refused: false,
            c64_type: kind == ModeReqKind::Scpu,
            v60,
            alt,
            av: AV_POWER_ON,
            scale: SCALE_POWER_ON,
            smooth: false,
            follow: false,
        };
        m.settle();
        m
    }

    /// The running row's table entry.
    pub fn current(&self) -> Row {
        row_in(self.kind, self.row, self.alt).expect("the running row is one of the table")
    }

    /// vic_scaler.v and c64_text.v place the picture as the host's do: every copy but c64scpu's, whose geometry is
    /// `hm_geom` (row, scale), the same only at 1080p 50 Integer and Fit and at 1080p 60 Fit (S45 §4).
    pub fn hosts_geometry(&self) -> bool {
        self.kind != ModeReqKind::Scpu || matches!((self.row, self.scale), (2, 0 | 1) | (8, 1))
    }

    /// `c_row`: request `m`'s row in the System Mode's family.
    fn in_family(&self, m: u8) -> u8 {
        m % 6 + if self.v60 { 6 } else { 0 }
    }

    fn locked(&self, m: u8) -> bool {
        row_in(self.kind, m, self.alt).is_some_and(|r| r.locked)
    }

    /// `eff_n`: the row the accepted request runs on. A row the table does not have leaves the running one; on the
    /// boards no request gets there (the host's c64_type is 0 on every top.v).
    fn settle(&mut self) {
        let r = if self.c64_type { self.in_family(self.req) } else { self.req };
        let r = match self.kind {
            ModeReqKind::Scpu if !self.locked(r) => self.in_family(0),
            ModeReqKind::Amiga if self.follow && r < 3 => r + 12,
            _ => r,
        };
        if row_in(self.kind, r, self.alt).is_some() {
            self.row = r;
        }
    }

    /// The core is a C64-type one or not (c64scpu's copy always is): the running row follows at once.
    pub fn set_c64_type(&mut self, on: bool) {
        self.c64_type = on || self.kind == ModeReqKind::Scpu;
        self.settle();
    }

    /// The System Mode changed (C64_VIDEOFORMAT): its family (b5) and whether it is the family's second one: a
    /// C64-type core's row follows at once.
    pub fn set_system(&mut self, v60: bool, alt: bool) {
        (self.v60, self.alt) = (v60, alt);
        self.settle();
    }

    /// A write to the overlay window at `off`; true when it was mode_req's.
    pub fn write(&mut self, off: u32, v: u8) -> bool {
        match (off, self.kind) {
            (REQ, _) => {
                self.written = self.written.wrapping_add(1);
                self.processed = self.processed.wrapping_add(1);
                let ok = v >> 4 == 0
                    && v < 12
                    && if self.c64_type {
                        self.locked(self.in_family(v))
                    } else {
                        row_in(self.kind, v, self.alt).is_some()
                    };
                self.refused = !ok;
                if ok {
                    self.req = v;
                }
                self.settle();
            }
            // Any other value is refused and nothing changes.
            (SCALE_AT, ModeReqKind::Scpu) => {
                if v < 3 {
                    self.scale = v;
                }
            }
            (SMOOTH_AT, ModeReqKind::Scpu) => {
                if v < 2 {
                    self.smooth = v == 1;
                }
            }
            (FOLLOW_AT, ModeReqKind::Amiga) => {
                self.follow = v & 1 != 0;
                self.settle();
            }
            (AV_AT, kind) => match kind.av_kept() {
                Some(kept) => self.av = v & kept,
                None => return false,
            },
            _ => return false,
        }
        true
    }

    /// A read of the overlay window at `off`, None where the copy does not answer (outside 0x4F04-0x4F0A in the
    /// host's; 0x4F0A too in diag's, 0x4F0B in c64scpu's, 0x4F0C in the Amiga's).
    pub fn read(&self, off: u32) -> Option<u8> {
        let kind = self.kind;
        Some(match off {
            MAGIC_AT => 0x48,
            VERSION_AT => kind.version(),
            // {refused, A/V port present, A/V colour setting present, c64_type, locked, running, pix_locked, gt_ready}
            FLAGS_AT => {
                u8::from(self.refused) << 7
                    | kind.av_flags()
                    | u8::from(self.c64_type) << 4
                    | u8::from(self.current().locked) << 3
                    | 0x07
            }
            // The Amiga's: the requested row, whichever table row runs it.
            MODE_AT if self.row >= 12 => self.row - 12,
            MODE_AT => self.row,
            SEEN_AT => self.written,
            DONE_AT => self.processed,
            AV_AT => match kind {
                ModeReqKind::Diag => return None,
                // c64scpu's A/V register is write only: a read is the scale.
                ModeReqKind::Scpu => self.scale,
                _ => self.av,
            },
            SMOOTH_AT if kind == ModeReqKind::Scpu => u8::from(self.smooth),
            FOLLOW_READ_AT if kind == ModeReqKind::Amiga => u8::from(self.follow),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S45 T1: the reads, a request taken, refusals (bits 7:4, above 11, the 50 Hz PC rows) leave the row.
    #[test]
    fn t1_mode_req_reads_and_refusals() {
        let mut m = ModeReq::new(ModeReqKind::Host, ROW_POWER_ON, false, false);
        assert_eq!(
            [0x4F04, 0x4F05, 0x4F06, 0x4F07, 0x4F08, 0x4F09, 0x4F0A].map(|o| m.read(o).unwrap()),
            [0x48, 2, 0x6F, 2, 0, 0, 0x01]
        );
        assert_eq!((m.read(0x4F03), m.read(0x4F0B)), (None, None));
        assert!(m.write(REQ, 6));
        assert_eq!((m.read(0x4F06), m.read(0x4F07), m.read(0x4F08), m.read(0x4F09)), (Some(0x67), Some(6), Some(1), Some(1)));
        for bad in [3, 5, 12, 0x16] {
            m.write(REQ, bad);
            assert_eq!((m.row, m.read(0x4F06).unwrap() & 0x80), (6, 0x80), "{bad} refused");
        }
        m.write(REQ, 11);
        assert_eq!((m.row, m.refused, m.written, m.processed), (11, false, 6, 6));
        assert!(!m.write(0x4F01, 2));
    }

    /// S45 §4: the A/V port register keeps b6:5 and b3:0 and reads b7 and b4 as 0; it is no request.
    #[test]
    fn the_av_register_keeps_its_bits() {
        let mut m = ModeReq::new(ModeReqKind::Host, ROW_POWER_ON, false, false);
        assert!(m.write(AV_AT, 0xFF));
        assert_eq!((m.read(AV_AT), m.written, m.row), (Some(0x6F), 0, 2));
        m.write(AV_AT, 0x42);
        assert_eq!(m.read(AV_AT), Some(0x42));
    }

    /// S45 §4: a C64-type core runs the System Mode's family and takes only the locked (1080p) rows; a change of the
    /// family moves the running row.
    #[test]
    fn a_c64_type_core_is_held_to_the_system_modes_family() {
        let mut m = ModeReq::new(ModeReqKind::Host, 7, false, false);
        m.set_c64_type(true);
        assert_eq!((m.row, m.read(0x4F06).unwrap() & 0x18), (1, 0x10), "720p 60 asked, the PAL family's 720p runs");
        m.write(REQ, 8);
        assert_eq!((m.row, m.refused), (2, false), "1080p 60 asked, 1080p 50 runs");
        assert_eq!(m.read(0x4F06).unwrap() & 0x98, 0x18);
        for bad in [0, 1, 6, 7, 9, 11] {
            m.write(REQ, bad);
            assert_eq!((m.row, m.refused), (2, true), "{bad}: not a locked row");
        }
        m.set_system(true, false);
        assert_eq!(m.row, 8, "NTSC: the 60 Hz family's 1080p");
        m.write(REQ, 2);
        assert_eq!((m.row, m.req, m.refused), (8, 2, false));
        m.set_c64_type(false);
        assert_eq!(m.row, 2, "a frame-buffer core runs the request as it is");
        m.set_system(false, false);
        assert_eq!(m.row, 2);
    }

    /// The hand-over word's system as mode_ctl's family: NTSC and PAL-60 are the 60 Hz family; PAL-60 and NTSC-50 the
    /// family's second System Mode.
    #[test]
    fn v60_of_the_handover_word() {
        let pack = |sys: u32| 0x8000_0000 | sys << 8 | 2;
        assert_eq!([0, 1, 2, 3].map(|s| v60_of_video(pack(s))), [false, true, true, false]);
        assert_eq!([0, 1, 2, 3].map(|s| alt_of_video(pack(s))), [false, false, true, true]);
        assert!(!v60_of_video(0x0000_0102) && !alt_of_video(0x0000_0202));
    }

    /// S45 T13: the copies' reads at power on: magic, version, flags, row, counts and 0x4F0A-0x4F0C where they answer.
    #[test]
    fn t13_each_copy_answers_its_own_registers() {
        let reads = |k| {
            let m = ModeReq::new(k, ROW_POWER_ON, false, false);
            (0x4F04..=0x4F0C).map(|o| m.read(o)).collect::<Vec<_>>()
        };
        let s = Some;
        assert_eq!(reads(ModeReqKind::Host), [s(0x48), s(2), s(0x6F), s(2), s(0), s(0), s(0x01), None, None]);
        assert_eq!(reads(ModeReqKind::C128), [s(0x48), s(2), s(0x4F), s(2), s(0), s(0), s(0x01), None, None]);
        assert_eq!(reads(ModeReqKind::Diag), [s(0x48), s(1), s(0x0F), s(2), s(0), s(0), None, None, None]);
        assert_eq!(reads(ModeReqKind::Amiga), [s(0x48), s(4), s(0x6F), s(2), s(0), s(0), s(0x01), None, s(0)]);
        assert_eq!(reads(ModeReqKind::Scpu), [s(0x48), s(3), s(0x5F), s(2), s(0), s(0), s(1), s(0), None]);
        for k in ModeReqKind::NAMES.map(|(_, k)| k) {
            assert_eq!(ModeReq::new(k, ROW_POWER_ON, false, false).read(0x4F03), None);
        }
    }

    /// S45 T14: the A/V port register per copy: c128 keeps b4:0, diag has none (the write is not mode_req's), c64scpu's
    /// is write only (0x4F0A reads the scale).
    #[test]
    fn t14_the_av_register_of_each_copy() {
        let mut m = ModeReq::new(ModeReqKind::C128, ROW_POWER_ON, false, false);
        assert!(m.write(AV_AT, 0xFF));
        assert_eq!(m.read(AV_AT), Some(0x1F));
        let mut m = ModeReq::new(ModeReqKind::Diag, ROW_POWER_ON, false, false);
        assert!(!m.write(AV_AT, 0x02));
        let mut m = ModeReq::new(ModeReqKind::Scpu, ROW_POWER_ON, false, false);
        assert!(m.write(AV_AT, 0x12));
        assert_eq!((m.av, m.read(AV_AT)), (0x12, Some(1)));
    }

    /// S45 T15: c64scpu: every one of its seven rows is locked, so a 576p or 720p request comes up (in the System Mode's
    /// family); 800 × 600 asked in the 50 Hz family is refused, and run in the 60 Hz one falls back to 576p when the
    /// family goes to 50 Hz.
    #[test]
    fn t15_c64scpu_takes_its_seven_rows_and_falls_back() {
        let mut m = ModeReq::new(ModeReqKind::Scpu, 7, true, false);
        assert_eq!((m.row, m.c64_type), (7, true), "the hand-over's 720p 60 runs");
        m.set_c64_type(false);
        assert!(m.c64_type, "a constant 1 in this copy");
        for (req, row) in [(0, 6), (1, 7), (2, 8), (3, 9), (6, 6), (9, 9)] {
            m.write(REQ, req);
            assert_eq!((m.row, m.refused), (row, false), "request {req}");
        }
        for bad in [4, 5, 10, 11, 12] {
            m.write(REQ, bad);
            assert_eq!((m.row, m.refused), (9, true), "request {bad}");
        }
        m.set_system(false, false);
        assert_eq!((m.row, m.req), (0, 9), "800 × 600 has no 50 Hz row: the family's 576p");
        m.write(REQ, 3);
        assert_eq!((m.row, m.refused), (0, true));
        m.write(REQ, 1);
        assert_eq!((m.row, m.read(0x4F06).unwrap() & 0x98), (1, 0x18));
        let start = ModeReq::new(ModeReqKind::Scpu, 10, true, false);
        assert_eq!(start.row, 8, "a start row c64scpu has not: the power-on request in the family");
    }

    /// S45 T16: c64scpu's scale (0x4F01, 0-2) and smoothing (0x4F0B, 0-1); other values change nothing and neither is a
    /// request.
    #[test]
    fn t16_c64scpu_scale_and_smoothing() {
        let mut m = ModeReq::new(ModeReqKind::Scpu, ROW_POWER_ON, false, false);
        assert!(m.write(0x4F01, 0) && m.write(0x4F0B, 1));
        assert_eq!((m.read(0x4F0A), m.read(0x4F0B)), (Some(0), Some(1)));
        assert!(m.write(0x4F01, 3) && m.write(0x4F0B, 2));
        assert_eq!((m.scale, m.smooth, m.written, m.refused), (0, true, 0, false));
        let mut host = ModeReq::new(ModeReqKind::Host, ROW_POWER_ON, false, false);
        assert!(!host.write(0x4F01, 0) && !host.write(0x4F0B, 1) && !host.write(0x4F02, 1));
    }

    /// S45 T17: the Amiga's Frame follow: on, rows 0-2 run as its rows 12-14 (0x4F07 still the requested row, the lock
    /// bit the running row's); off, the host's rows again.
    #[test]
    fn t17_amiga_frame_follow() {
        let mut m = ModeReq::new(ModeReqKind::Amiga, 1, false, false);
        assert!(m.write(0x4F02, 0x03));
        assert_eq!((m.row, m.read(0x4F07), m.read(0x4F0C), m.current().hfp), (13, Some(1), Some(1), 438));
        m.write(REQ, 2);
        assert_eq!((m.row, m.read(0x4F07), m.read(0x4F06).unwrap() & 0x08), (14, Some(2), 0x08));
        m.write(REQ, 7);
        assert_eq!(m.row, 7, "60 Hz rows are the host's");
        m.write(REQ, 0);
        assert_eq!((m.row, m.current().rate), (12, 27_050_460));
        assert!(m.write(0x4F02, 0x02));
        assert_eq!((m.row, m.read(0x4F0C)), (0, Some(0)));
    }

    /// S45 T18: the copies' tables: c64scpu's 480p has 526 lines, its 60 Hz rows run on the NTSC VIC's clock and its
    /// second System Modes on `hm_rate_alt`; every row of a family has the same frame, the VIC's (within 1 ppm).
    #[test]
    fn t18_the_copies_tables() {
        let scpu = |m, alt| row_in(ModeReqKind::Scpu, m, alt).unwrap();
        assert_eq!((scpu(6, false).vtot(), scpu(6, false).htot()), (526, 800));
        assert_eq!([3, 4, 5, 10, 11].map(|m| row_in(ModeReqKind::Scpu, m, false)), [None; 5]);
        assert_eq!(
            (scpu(8, false).rate, scpu(8, true).rate, scpu(0, true).rate),
            (148_062_470, 148_240_988, 27_116_090)
        );
        let frame_hz = |r: Row| f64::from(r.rate) / f64::from(r.htot() * r.vtot());
        for alt in [false, true] {
            for (family, rows) in [(2, [0, 1, 2].as_slice()), (8, [6, 7, 8, 9].as_slice())] {
                let want = frame_hz(scpu(family, alt));
                for &m in rows {
                    assert!((frame_hz(scpu(m, alt)) / want - 1.0).abs() < 1e-6, "row {m}, alt {alt}");
                }
            }
        }
        let amiga = |m| row_in(ModeReqKind::Amiga, m, false);
        assert_eq!((amiga(14).unwrap().locked, amiga(13).unwrap().locked, amiga(15)), (true, false, None));
        assert_eq!(amiga(7), row_of(7));
        assert_eq!(row_in(ModeReqKind::Host, 12, false), None);
    }

    /// S45 §4: the profile's names of the copies.
    #[test]
    fn mode_req_names() {
        assert_eq!(ModeReqKind::parse("scpu"), Some(ModeReqKind::Scpu));
        assert_eq!(ModeReqKind::parse("SCPU"), None);
        assert_eq!(ModeReqKind::NAMES.map(|(n, _)| ModeReqKind::parse(n).is_some()), [true; 5]);
    }

    /// S45 T2: the hand-over word's row (`video_mode_index`).
    #[test]
    fn t2_row_of_the_handover_word() {
        let pack = |sys: u32, hdmi: u32| 0x8000_0000 | sys << 8 | hdmi;
        assert_eq!(row_of_video(pack(0, 0)), Some(0));
        assert_eq!(row_of_video(pack(1, 0)), Some(6));
        assert_eq!(row_of_video(pack(1, 1)), Some(7));
        assert_eq!(row_of_video(pack(2, 2)), Some(2), "PAL60 counts as family 0");
        assert_eq!(row_of_video(pack(0, 4)), None, "no 50 Hz 1024 × 768");
        assert_eq!(row_of_video(pack(1, 4)), Some(10));
        assert_eq!(row_of_video(pack(1, 6)), None);
        assert_eq!(row_of_video(0), None);
    }

    /// The rasters of edid.cc's table (htotal, vtotal), which the generated file and the screen's EDID agree on.
    #[test]
    fn rasters_match_edid_cc() {
        let want = [
            (0, 864, 625),
            (1, 1980, 750),
            (2, 2640, 1125),
            (6, 800, 525),
            (7, 1650, 750),
            (8, 2200, 1125),
            (9, 1052, 650),
            (10, 1344, 806),
            (11, 1688, 1052),
        ];
        for (m, h, v) in want {
            let r = row_of(m).unwrap();
            assert_eq!((r.htot(), r.vtot()), (h, v), "row {m}");
        }
        // 1080p50: 2640 × 1125 at 148.869 MHz is the VIC's 50.12 Hz.
        let r = row_of(2).unwrap();
        assert_eq!(r.frame_clocks(), 1125 * 2640 * CLOCK_HZ / 148_869_143);
    }
}
