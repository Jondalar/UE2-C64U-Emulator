//! The FPGA core number, ITU_FPGA_VERSION at 0x1000000B (`devices::itu`), from the bitstream a firmware brings
//! (issue #55).
//!
//! The number is logic in the bitstream (the ITU's `g_version`, itu.vhd:182-183), not a field of the file. What a
//! `.bit` file does carry is its header: design name, part, and the date and time Vivado wrote it. [`KNOWN`] maps the
//! headers of released bitstreams to the core number their machines report. An update file (`.ue2`) embeds one
//! `.bit` per FPGA type it supports; Commodore's updaters write the `.bit` with its header to flash 0.
//!
//! The header: a 13-byte preamble, then fields `a` (design), `b` (part), `c` (date) and `d` (time), each a key byte,
//! a big-endian 16-bit length and a NUL-terminated string; then `e`, the configuration data with a 32-bit length.

/// The core number without a known bitstream: 125, what a C64U on 1.1.0 reports (issue #55) and the open U2+ top's
/// default (ultimate_logic_32.vhd:13).
pub const DEFAULT: u8 = 0x25;

/// Field length, then `0F F0` four times and a NUL, field length 1, as Vivado writes it.
const PREAMBLE: [u8; 13] = [0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00, 0x00, 0x01];

/// The header fields of a `.bit` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitHeader {
    /// Field `a`, e.g. `u64_mk2_artix;UserID=0XFFFFFFFF;Version=2024.1`.
    pub design: String,
    /// Field `b`, e.g. `7a50tfgg484`.
    pub part: String,
    /// Field `c`, `yyyy/mm/dd`.
    pub date: String,
    /// Field `d`, `hh:mm:ss`.
    pub time: String,
}

impl BitHeader {
    /// The header at the start of `data`, None if there is none.
    pub fn parse(data: &[u8]) -> Option<BitHeader> {
        let mut rest = data.strip_prefix(&PREAMBLE)?;
        let mut field = |key: u8| -> Option<String> {
            let (&[k, hi, lo], tail) = rest.split_first_chunk::<3>()?;
            let len = usize::from(u16::from_be_bytes([hi, lo]));
            let (text, tail) = (k == key && len > 0).then(|| tail.split_at_checked(len)).flatten()?;
            rest = tail;
            let text = text.strip_suffix(&[0])?;
            text.iter().all(|b| b.is_ascii_graphic() || *b == b' ').then(|| String::from_utf8_lossy(text).into_owned())
        };
        Some(BitHeader { design: field(b'a')?, part: field(b'b')?, date: field(b'c')?, time: field(b'd')? })
    }

    /// `CAPAB_FPGA_TYPE` of the part: 2 the XC7A50T, 3 the XC7A100T (w25q_flash.cc:82-84); None for another part.
    pub fn fpga_type(&self) -> Option<u32> {
        if self.part.starts_with("7a50t") {
            Some(2)
        } else if self.part.starts_with("7a100t") {
            Some(3)
        } else {
            None
        }
    }

    /// The core number of a released bitstream, with what it is; None for one not in [`KNOWN`].
    pub fn known(&self) -> Option<&'static Known> {
        KNOWN.iter().find(|k| {
            self.design.split(';').next() == Some(k.design) && self.part == k.part && self.date == k.date && self.time == k.time
        })
    }
}

impl std::fmt::Display for BitHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let design = self.design.split(';').next().unwrap_or_default();
        write!(f, "{design} {} {} {}", self.part, self.date, self.time)
    }
}

/// A released bitstream: its header (the design name up to the first `;`) and its core number.
#[derive(Debug, PartialEq, Eq)]
pub struct Known {
    pub design: &'static str,
    pub part: &'static str,
    pub date: &'static str,
    pub time: &'static str,
    /// ITU_FPGA_VERSION, shown as "1%02X".
    pub core: u8,
    /// The release, and whether the number was measured.
    pub what: &'static str,
}

/// The bitstreams of Commodore's C64U releases. 1.1.0 and 1.2.1 on the XC7A50T were measured (issue #55). Nobody has
/// read a C64C's XC7A100T under 1.2.1; its bitstream was built from the same release half an hour later, and its core
/// number is taken as the 50T's.
pub const KNOWN: &[Known] = &[
    Known {
        design: "u64_mk2_artix",
        part: "7a50tfgg484",
        date: "2026/02/28",
        time: "17:51:28",
        core: 0x25,
        what: "Commodore 1.1.0, measured",
    },
    Known {
        design: "u64_mk2_artix",
        part: "7a50tfgg484",
        date: "2026/09/29",
        time: "20:08:54",
        core: 0x26,
        what: "Commodore 1.2.1, measured",
    },
    Known {
        design: "u64_mk2_artix",
        part: "7a100tfgg484",
        date: "2026/09/29",
        time: "20:38:58",
        core: 0x26,
        what: "Commodore 1.2.1, taken as the XC7A50T's",
    },
];

/// The first `.bit` header anywhere in `data` (an update file) for an FPGA of `fpga_type`.
pub fn in_file(data: &[u8], fpga_type: u32) -> Option<BitHeader> {
    let mut at = 0;
    while let Some(pos) = data[at..].windows(PREAMBLE.len()).position(|w| w == PREAMBLE) {
        let start = at + pos;
        if let Some(h) = BitHeader::parse(&data[start..]).filter(|h| h.fpga_type() == Some(fpga_type)) {
            return Some(h);
        }
        at = start + 1;
    }
    None
}

/// The `.bit` header at the start of `data` (the flash, bitstream at 0) if it is for an FPGA of `fpga_type`.
pub fn at_start(data: &[u8], fpga_type: u32) -> Option<BitHeader> {
    BitHeader::parse(data).filter(|h| h.fpga_type() == Some(fpga_type))
}

/// `--fpga-core`: the core number as the firmware shows it ("Ultimate FPGA core: 1%02X"), `1` and two hex digits.
pub fn parse_core(text: &str) -> Result<u8, String> {
    text.strip_prefix('1')
        .filter(|hex| hex.len() == 2)
        .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        .ok_or_else(|| format!("{text:?}: the core as the firmware shows it, 1 and two hex digits, e.g. 126"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `.bit` header as Vivado writes it, then the start of `e`.
    fn bit(design: &str, part: &str, date: &str, time: &str) -> Vec<u8> {
        let mut out = PREAMBLE.to_vec();
        for (key, text) in [(b'a', design), (b'b', part), (b'c', date), (b'd', time)] {
            out.push(key);
            out.extend_from_slice(&(text.len() as u16 + 1).to_be_bytes());
            out.extend_from_slice(text.as_bytes());
            out.push(0);
        }
        out.extend_from_slice(&[b'e', 0, 0, 0, 4, 0xFF, 0xFF, 0xFF, 0xFF]);
        out
    }

    const DESIGN: &str = "u64_mk2_artix;UserID=0XFFFFFFFF;Version=2024.1";

    #[test]
    fn a_header_parses_and_names_its_fpga_type() {
        let h = BitHeader::parse(&bit(DESIGN, "7a100tfgg484", "2026/09/29", "20:38:58")).unwrap();
        assert_eq!((h.part.as_str(), h.date.as_str(), h.time.as_str(), h.fpga_type()), ("7a100tfgg484", "2026/09/29", "20:38:58", Some(3)));
        assert_eq!(h.to_string(), "u64_mk2_artix 7a100tfgg484 2026/09/29 20:38:58");
        assert_eq!(BitHeader::parse(&bit(DESIGN, "7a50tfgg484", "x", "y")).unwrap().fpga_type(), Some(2));
        assert_eq!(BitHeader::parse(&bit(DESIGN, "7k325tffg900", "x", "y")).unwrap().fpga_type(), None);
        assert_eq!(BitHeader::parse(&[0xFF; 64]), None, "erased flash");
        let mut cut = bit(DESIGN, "7a50tfgg484", "2026/09/29", "20:08:54");
        cut.truncate(40);
        assert_eq!(BitHeader::parse(&cut), None, "a header cut short");
    }

    /// The headers of Commodore's releases, as `c64u_v1.1.0.ue2` and `update_1.2.1.ue2` carry them.
    #[test]
    fn the_released_bitstreams_have_their_core_numbers() {
        let core = |part, date, time| BitHeader::parse(&bit(DESIGN, part, date, time)).unwrap().known().map(|k| k.core);
        assert_eq!(core("7a50tfgg484", "2026/02/28", "17:51:28"), Some(0x25));
        assert_eq!(core("7a50tfgg484", "2026/09/29", "20:08:54"), Some(0x26));
        assert_eq!(core("7a100tfgg484", "2026/09/29", "20:38:58"), Some(0x26));
        assert_eq!(core("7a100tfgg484", "2026/09/29", "20:08:54"), None, "the 50T's time on the 100T");
        assert_eq!(BitHeader::parse(&bit("other", "7a50tfgg484", "2026/09/29", "20:08:54")).unwrap().known(), None);
    }

    /// An update file embeds one `.bit` per FPGA type: each machine finds its own.
    #[test]
    fn an_update_file_holds_one_bitstream_per_fpga_type() {
        let mut file = vec![0x13; 100];
        file.extend(bit(DESIGN, "7a50tfgg484", "2026/09/29", "20:08:54"));
        file.extend([0x00; 50]);
        file.extend(&PREAMBLE[..5]); // a partial match before the second header
        file.extend(bit(DESIGN, "7a100tfgg484", "2026/09/29", "20:38:58"));
        file.extend([0x13; 100]);
        assert_eq!(in_file(&file, 2).unwrap().time, "20:08:54");
        assert_eq!(in_file(&file, 3).unwrap().time, "20:38:58");
        assert_eq!(in_file(&file[..150], 3), None);
        // The flash: only a header at 0 counts.
        assert_eq!(at_start(&file, 2), None);
        assert_eq!(at_start(&file[100..], 2).unwrap().time, "20:08:54");
        assert_eq!(at_start(&file[100..], 3), None, "a 50T bitstream on a 100T");
    }

    #[test]
    fn the_core_option_takes_what_the_firmware_shows() {
        assert_eq!(parse_core("126"), Ok(0x26));
        assert_eq!(parse_core("125"), Ok(0x25));
        assert_eq!(parse_core("12a"), Ok(0x2A));
        for bad in ["26", "0x26", "226", "1266", "1G0", ""] {
            assert!(parse_core(bad).is_err(), "{bad}");
        }
    }
}
