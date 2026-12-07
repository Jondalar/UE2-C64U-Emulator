//! S23 M1 — UE2 as the second host of TRX64's monitor (`trx64-monitor`, TRX64 Spec 864).
//!
//! The library knows what a verb means; this file says what our world can answer. The C64 and drive A are the
//! TRX64 machine's own, so they are reached through [`MonitorHost::machine`] exactly as the daemon reaches them.
//! The firmware's RISC-V is a CPU the library has never seen, so it comes as a [`CpuView`] of its own: registers
//! and memory yes, no flag register, no disassembler (S23 §4), and no debug gates — the watch tables are a 6502
//! shape.
//!
//! Our own verbs are S23 M2 and live below, behind the library's dispatch. [`uci`] is what `config` knocks on when
//! a verb has to reach the *running* firmware rather than the bytes it left behind.
//!
//! Run control for both CPUs (S23 M3) is [`run`]; the time-travel verbs on TRX64's rings and the monitor's files
//! (S38) are [`ring`].

mod config;
mod devices;
pub mod ring;
pub mod run;
mod uci;

use c64_bridge::Trx64Backend;
use trx64_core::drive::DrivePosition;
use trx64_monitor::host::{CpuView, Device, MonitorHost, Reg};
use trx64_monitor::{addr_spans, verbs, MonitorSession};
use ue2_core::devices::c64::C64Port;
use ue2_core::machine::Machine;
use ue2_core::settings;

use crate::gdb::{peek8, ram_index, task_list};

/// The name `device` takes for the firmware's core.
pub const FW: &str = "fw";

/// RISC-V registers in ABI order, the names the firmware's own build uses (`riscv-abi`). x0 is `zero` and
/// read-only.
const FW_REGS: [&str; 32] = [
    "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7",
    "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4", "t5", "t6",
];

/// Our host: one emulator machine, which carries both CPUs — the RISC-V that runs the firmware, and the C64
/// behind the firmware's registers.
pub struct Host<'a> {
    m: &'a mut Machine,
    state: &'a mut State,
}

impl<'a> Host<'a> {
    /// A host, if this machine has a C64 (`--c64 trx64`). Without one there is no monitor: every verb of the
    /// library is about `trx64_core::Machine`.
    pub fn new(m: &'a mut Machine, state: &'a mut State) -> Option<Host<'a>> {
        trx64(m).is_some().then_some(Host { m, state })
    }
}

/// What our own verbs keep between lines: the items `config set` changed in the running firmware, which
/// `config write` then makes permanent. The library's own state is its `MonitorSession`, beside this one.
#[derive(Default)]
pub struct State {
    staged: Vec<settings::Record>,
    /// Run control (S23 M3): whether the firmware is held, and why.
    pub run: run::State,
    /// S38: the directory the file verbs are confined to (`--monitor-dir`).
    pub files: ring::MonitorFiles,
}

impl State {
    /// A later `set` of the same item replaces the earlier one, as a `.cfg` with two lines for one item does
    /// (`settings::resolve`).
    fn stage(&mut self, record: settings::Record) {
        self.staged.retain(|r| !(r.page == record.page && r.id == record.id));
        self.staged.push(record);
    }
}

/// `fw m ADDR [END]`: firmware bytes from ADDR to END (hex, inclusive, at most 256), 16 a line, read the way the GDB
/// stub reads them: DDR as it is, IO through `IoDevice::peek8`, so no register sees a read (S41: the host's pages
/// around a core swap).
fn fw_memory(m: &Machine, from: &str, to: Option<&&str>) -> Result<String, String> {
    let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| format!("fw m: '{s}' is not a hex address"));
    let start = hex(from)?;
    let end = to.map_or(Ok(start), |t| hex(t))?;
    if end < start || end - start >= 0x100 {
        return Err("fw m: END must follow ADDR, at most 256 bytes".into());
    }
    let mut out = String::new();
    for line in (start..=end).step_by(16) {
        let bytes: Vec<String> = (line..=end.min(line + 15)).map(|a| format!("{:02x}", peek8(&m.bus, a))).collect();
        out.push_str(&format!("  {line:08x}  {}\n", bytes.join(" ")));
    }
    Ok(out)
}

/// The TRX64 backend behind the firmware's C64 registers, through the downcast hook of `C64Backend`.
fn trx64(m: &mut Machine) -> Option<&mut Trx64Backend> {
    m.bus.io.get_mut::<C64Port>()?.backend_mut()?.as_any_mut()?.downcast_mut::<Trx64Backend>()
}

impl MonitorHost for Host<'_> {
    fn machine(&mut self) -> &mut trx64_core::Machine {
        // `new` checked it; a backend cannot leave a port while the host borrows the machine.
        trx64(self.m).expect("the C64 this host was built for").trx64()
    }

    /// Only the firmware's core: the two 6502s are the machine's own and the library reaches them itself.
    fn cpu(&mut self, dev: Device) -> Option<&mut dyn CpuView> {
        (dev == Device::Host(FW)).then_some(self as &mut dyn CpuView)
    }

    /// The C64, every powered drive by its unit (drives A and B, S27), and the firmware's core.
    fn devices(&mut self) -> Vec<Device> {
        let m = self.machine();
        let mut out = vec![Device::C64];
        for pos in [DrivePosition::A, DrivePosition::B] {
            let d = m.drive(pos);
            if d.powered() {
                out.push(Device::Drive(d.unit()));
            }
        }
        out.push(Device::Host(FW));
        out
    }

    /// S23 §3: the C64's stop is the machine's own, through `C64_STOP`.
    fn set_halted(&mut self, halted: bool) -> Result<(), String> {
        run::set_halted(self, halted)
    }

    fn resume(&mut self, until: trx64_monitor::RunUntil) -> Result<trx64_monitor::Resumption, String> {
        run::resume(self, until)
    }

    fn step(&mut self, n: u64, over: bool) -> Result<trx64_monitor::StopInfo, String> {
        run::step(self, n, over)
    }

    /// S38: a command that changes the C64 while the transport stands on an anchor cuts the anchors after it
    /// (TRX64 Spec 808 decision 4). A reset goes through the firmware's reset line, which drops the anchors itself.
    fn on_effect(&mut self, effect: trx64_monitor::MachineEffect) {
        if effect == trx64_monitor::MachineEffect::Mutates {
            ring::release(self);
        }
    }

    /// S38: the monitor's files, under `--monitor-dir`.
    fn files(&mut self) -> Option<&mut dyn trx64_monitor::Files> {
        Some(&mut self.state.files)
    }
}

/// Our own verbs (S23 §5): the Ultimate side, which the library has never seen.
impl Host<'_> {
    /// A line the library declined. `None` means nobody owns it.
    fn ours(&mut self, verb: &str, args: &[&str]) -> Option<Result<String, String>> {
        match verb {
            "fw" => Some(self.verb_fw(args)),
            "c64" => {
                // Running or stepping the C64 is an intervention: the transport lets go of its anchor first.
                if matches!(args.first(), Some(&"go" | &"step")) {
                    ring::release(self);
                }
                Some(run::c64(self, args))
            }
            "status" => Some(Ok(run::status(self))),
            "clock" => Some(Ok(self.verb_clock())),
            "config" => Some(config::verb(self, args)),
            _ => run::alias(self, verb, args).or_else(|| devices::verb(self, verb, args)),
        }
    }

    /// `fw` — the firmware's core: its registers, or `fw tasks` for the FreeRTOS task list.
    fn verb_fw(&mut self, args: &[&str]) -> Result<String, String> {
        match args {
            [] => {
                let mut out = format!("  pc  {:08x}  {}\n", self.m.cpu.pc, self.m.symbols.format(self.m.cpu.pc));
                for (i, name) in FW_REGS.iter().enumerate() {
                    out.push_str(&format!("  {name:<4} {:08x}", self.m.cpu.x[i]));
                    if i % 4 == 3 {
                        out.push('\n');
                    }
                }
                Ok(out)
            }
            ["tasks"] => Ok(task_list(self.m)),
            ["m", from] => fw_memory(self.m, from, None),
            ["m", from, to] => fw_memory(self.m, from, Some(to)),
            _ => run::firmware(self, args),
        }
    }

    /// `clock` — the two clocks of this machine: the emulator's, which the firmware runs on, and the C64's.
    fn verb_clock(&mut self) -> String {
        let (now_ms, clocks) = (self.m.now_ms(), self.m.bus.now);
        let (insns, idle) = (self.m.cpu.insns, self.m.idle_insns);
        let c64 = self.machine().c64_core.clk;
        format!(
            "  emulator  {now_ms} ms  ({clocks} clocks at {} Hz)\n  firmware  {insns} instructions, {idle} skipped idle\n  c64       cycle {c64}\n",
            ue2_core::time::CLOCK_HZ,
        )
    }

    /// The verbs of §5 for `help`, after the library's own list.
    fn help(&self) -> String {
        concat!(
            "\nthe Ultimate side (S23):\n",
            "  fw [tasks]        the firmware's RISC-V: registers, or its FreeRTOS tasks\n",
            "  fw m ADDR [END]   the firmware's memory and IO, hex, at most 256 bytes; IO without side effects\n",
            "  fw halt | go | step [n]     run control for the firmware (the C64 stands with it)\n",
            "  c64 [halt | go | step [n] | reset]  run control for the C64, firmware running; reset through C64_MODE\n",
            "  g [addr] | x | until ADDR | z | step [n] | n | next [n] | ret\n",
            "                    the same, in TRX64's spelling: they mean the C64\n",
            "  status            where both CPUs stand\n",
            "  clock             the emulator's clock, the firmware's instructions, the C64's cycle\n",
            "  config [cat [item]]         the settings, as stored in flash\n",
            "  config flash                the raw config pages\n",
            "  config set CAT ITEM VALUE   change it in the running firmware\n",
            "  config write [PATH]         the config pages, or a .cfg inside the machine\n",
            "  config read PATH            hand a .cfg inside the machine to the firmware\n",
            "\nTRX64's rings on the C64 (S38; --ring, on by default):\n",
            "  rstep, whowrote, triage, chis, revdepth   as above, while the C64 ran at 1 MHz\n",
            "  mark, marks, unmark, goto, frame, rewind, cadence, window   the checkpoint ring: the C64 stands on\n",
            "                    an anchor while the firmware runs on; `run`, `g` or any change lets it go and cuts\n",
            "                    the anchors after it (marks stay)\n",
            "  ringdump PATH [board] | ringload PATH | asm-file PATH [addr] | pwd | cd [dir] | ls [dir]\n",
            "                    files under --monitor-dir only; `board`: the TRX64-Ultimate board's format, from\n",
            "                    the anchors a board file brought\n",
        )
        .to_string()
            + devices::HELP
    }
}

/// The firmware's RISC-V, as the monitor sees it.
impl CpuView for Host<'_> {
    /// 32: its devices sit at 0x10040000, its cartridge ROM at 0x03C00000 (docs/hw/00-memory-map.md).
    fn addr_bits(&self) -> u8 {
        32
    }

    /// The debugger's view of one data byte, without side effects — the same `peek8` the GDB stub reads with.
    fn read(&mut self, addr: u64) -> Option<u8> {
        Some(peek8(&self.m.bus, addr as u32))
    }

    /// DDR only, as the GDB stub writes: a write into an IO register has side effects the firmware did not ask
    /// for, and a monitor is not the place to spring them.
    fn write(&mut self, addr: u64, value: u8) -> Result<(), String> {
        match ram_index(addr as u32) {
            Some(i) => {
                self.m.bus.ram[i] = value;
                Ok(())
            }
            None => Err(format!("{addr:#010x} is not DDR; the firmware's IO is read-only here")),
        }
    }

    fn registers(&mut self) -> Vec<Reg> {
        let mut regs = vec![Reg { name: "pc", bits: 32, value: u64::from(self.m.cpu.pc) }];
        regs.extend(
            FW_REGS
                .iter()
                .enumerate()
                .map(|(i, &name)| Reg { name, bits: 32, value: u64::from(self.m.cpu.x[i]) }),
        );
        regs
    }

    fn set_register(&mut self, name: &str, value: u64) -> Result<(), String> {
        let value = u32::try_from(value).map_err(|_| format!("{value:#x} does not fit a 32-bit register"))?;
        if name.eq_ignore_ascii_case("pc") {
            self.m.cpu.pc = value & !3;
            return Ok(());
        }
        match FW_REGS.iter().position(|r| r.eq_ignore_ascii_case(name)) {
            Some(0) => Err("zero is hardwired to 0".into()),
            Some(i) => {
                self.m.cpu.x[i] = value;
                Ok(())
            }
            None => Err(format!("{name} is not a register of this device")),
        }
    }
}

/// Run one monitor line against this machine, and return the text as a reader sees it.
///
/// The library sees every line first, because it owns the modal state (`a`, a pending prompt). A line it does not
/// own comes back as `None`, and that is where our own verbs will go (S23 M2). The marked address spans
/// (TRX64 Spec 804) stay on the library's side of this call and are stripped here, so a later caller that wants
/// them can ask for them instead (S23 §7).
pub fn exec(
    m: &mut Machine,
    session: &mut MonitorSession,
    state: &mut State,
    line: &str,
) -> Result<String, String> {
    let verb = line.split_whitespace().next().unwrap_or("").to_owned();
    // S39 §3.8: while trxmon owns run control (OWNER) the C64 is its; reading verbs work.
    if trx_owns(m) && moves_the_c64(&verb, line.split_whitespace().nth(1)) {
        return Err(TRXMON_OWNS.into());
    }
    // S41 §5: an absent core takes the C64 with it; the firmware's memory is still there to read.
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if let ["fw", "m", from, rest @ ..] = tokens.as_slice() {
        if rest.len() <= 1 {
            return fw_memory(m, from, rest.first());
        }
    }
    if m.core_is_absent() {
        return Err("the core is absent: no C64 until `core present`".into());
    }
    // S45: the device views read the machine only, so they answer without a C64 too (a MultiCore run is --c64 none).
    if trx64(m).is_none() {
        let args = words(line.trim_start().strip_prefix(&verb).unwrap_or(""));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut bare = Host { m, state };
        return devices::verb(&mut bare, &verb, &args)
            .unwrap_or(Err("the monitor needs a C64: start with --c64 trx64 (without one: itu, cart, joy, flash, sd, usb, net, audio, trx, dir)".into()))
            .map(|a| addr_spans::plain(&a));
    }
    let mut host = Host::new(m, state).ok_or("the monitor needs a C64: start with --c64 trx64")?;
    // S38: what the line does to the C64 decides what happens to the transport, before the verb runs (the daemon's
    // order: a verb that appends anchors must not have them cut afterwards).
    host.on_effect(verbs::classify_in(&session.state, line));
    let answer = match verbs::try_exec(session, &mut host, line) {
        // `help` is the port audit's list on both sides, so ours goes after theirs.
        Some(Ok(text)) if verb == "help" => Ok(text + &host.help()),
        Some(answer) => answer,
        None => {
            let args = words(line.trim_start().strip_prefix(&verb).unwrap_or(""));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            ring::verb(&mut host, session, &verb, &args)
                .or_else(|| host.ours(&verb, &args))
                .unwrap_or(Err(format!("unknown monitor command '{verb}'")))
        }
    }?;
    Ok(addr_spans::plain(&answer))
}

/// S39 §3.8: the answer to a run-control verb while trxmon owns the C64.
pub const TRXMON_OWNS: &str = "trxmon owns run control (OWNER); use it, or /quit it";

/// The TRX64-Ultimate debug block's OWNER is set (`--trx-io`): trxmon owns run control.
pub fn trx_owns(m: &Machine) -> bool {
    m.bus.io.get::<ue2_core::devices::trx::Trx>().is_some_and(|t| t.owner())
}

/// A verb that runs, steps or halts the C64, or moves it to an anchor (S38's transport); `arg` its first argument.
fn moves_the_c64(verb: &str, arg: Option<&str>) -> bool {
    match verb {
        "g" | "x" | "z" | "n" | "next" | "step" | "ret" | "return" | "until" => true,
        "goto" | "frame" | "rewind" | "ringload" | "rstep" | "reverse" => true,
        "c64" => matches!(arg, Some("halt" | "go" | "step" | "reset")),
        _ => false,
    }
}

/// Split a verb's arguments, honouring double quotes: store and item names have spaces ("C64 and Cartridge
/// Settings", "REU Size").
fn words(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in rest.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

// ── the VICE port's door into this host (S23 §8) ─────────────────────────────────────────────────────────────
//
// `crates/ue2emu/src/vice.rs` speaks someone else's protocol and must not learn our internals, so everything it
// needs is one function here, each taking the machine and our state and building a [`Host`] the same way `exec`
// does. Every one of them is about the C64: the RISC-V is not reachable over that protocol at all.

/// The C64's registers as the protocol numbers them (montypes.h:52-107): PC, A, X, Y, SP, FL, LIN, CYC.
pub fn c64_registers(m: &mut Machine, state: &mut State) -> Vec<(u8, u16)> {
    let Some(mut host) = Host::new(m, state) else { return Vec::new() };
    let machine = host.machine();
    let core = &machine.c64_core;
    let (a, x, y) = (core.reg_a, core.reg_x, core.reg_y);
    let (sp, status, pc) = (core.reg_sp, core.status(), core.reg_pc);
    let (line, cycle) = (machine.vic.raster_line, machine.vic.raster_cycle);
    vec![
        (0x03, pc),
        (0x00, u16::from(a)),
        (0x01, u16::from(x)),
        (0x02, u16::from(y)),
        (0x04, u16::from(sp)),
        (0x05, u16::from(status)),
        (0x35, line),
        (0x36, cycle),
    ]
}

/// One register, by the protocol's id. An id this CPU does not have is ignored, as VICE ignores it.
pub fn set_c64_register(m: &mut Machine, state: &mut State, reg: u8, value: u16) {
    let Some(mut host) = Host::new(m, state) else { return };
    let core = &mut host.machine().c64_core;
    match reg {
        0x03 => core.reg_pc = value,
        0x00 => core.reg_a = value as u8,
        0x01 => core.reg_x = value as u8,
        0x02 => core.reg_y = value as u8,
        0x04 => core.reg_sp = value as u8,
        0x05 => core.set_status_composite(value as u8),
        _ => {}
    }
}

/// `length` bytes from `start` through one bank lens, without side effects.
pub fn c64_read(m: &mut Machine, state: &mut State, start: u16, length: usize, lens: &str) -> Vec<u8> {
    let Some(mut host) = Host::new(m, state) else { return vec![0; length] };
    let machine = host.machine();
    (0..length).map(|i| machine.peek_lens(start.wrapping_add(i as u16), lens)).collect()
}

/// Bytes into the machine through one bank lens, the library's own write so both hosts agree what a lens means.
pub fn c64_write(m: &mut Machine, state: &mut State, start: u16, bytes: &[u8], lens: &str) {
    let Some(mut host) = Host::new(m, state) else { return };
    trx64_monitor::verbs::monitor_write(&mut host, start, bytes, lens);
}

/// Stop or release the C64 (S23 §3: the machine's own stop).
pub fn halt_c64(m: &mut Machine, state: &mut State, halted: bool) {
    if let Some(mut host) = Host::new(m, state) {
        let _ = run::set_halted(&mut host, halted);
    }
}

/// `n` instructions, `over` running a `JSR` to its return address: armed, and the machine runs to the stop. The
/// VICE port hears it from `run::poll` (owner `Vice`).
pub fn step_c64(m: &mut Machine, state: &mut State, n: u64, over: bool) -> Result<(), String> {
    let mut host = Host::new(m, state).ok_or("this machine has no C64")?;
    run::start_vice_step(&mut host, n, over)
}

/// Run until the current subroutine returns: the address under the stack pointer is where it goes. Armed like
/// [`step_c64`].
pub fn c64_until_return(m: &mut Machine, state: &mut State) -> Result<(), String> {
    let mut host = Host::new(m, state).ok_or("this machine has no C64")?;
    run::start_vice_return(&mut host)
}

/// `KEYBOARD_FEED`, as VICE's own `kbdbuf_feed` does it: into the KERNAL's keyboard buffer at $0277, with the
/// count at $00C6 (10 bytes, kernal.s). Nothing else would work while the C64 is stopped.
pub fn feed_keyboard(m: &mut Machine, text: &str) {
    let mut state = State::default();
    let Some(mut host) = Host::new(m, &mut state) else { return };
    let machine = host.machine();
    for (i, byte) in text.bytes().take(10).enumerate() {
        machine.write_full(0x0277 + i as u16, byte);
    }
    machine.write_full(0x00C6, text.len().min(10) as u8);
}

/// Reset the C64 through the register the firmware uses for it (S23 §3), not around the firmware.
pub fn reset_c64(m: &mut Machine, state: &mut State, hard: bool) -> Result<(), String> {
    let mut host = Host::new(m, state).ok_or("this machine has no C64")?;
    run::reset(&mut host, hard)
}

/// The checkpoints the VICE port set, handed to the bridge so its runs stop on them (S23 §8).
pub fn set_c64_checkpoints(m: &mut Machine, ranges: &[(u16, u16, u8)]) {
    if let Some(backend) = trx64(m) {
        backend.set_checkpoints(ranges);
    }
}

/// The checkpoint the last run stopped at, once.
pub fn take_c64_checkpoint_hit(m: &mut Machine) -> Option<u16> {
    trx64(m).and_then(Trx64Backend::take_checkpoint_hit)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use ue2_core::bus::SystemBus;
    use ue2_core::devices::c64;
    use ue2_core::machine::{MachineConfig, RunExit};
    use ue2_core::symbols::Symbols;

    use super::*;

    /// A machine with the C64 port installed and a TRX64 backend attached, as `runner::attach_trx64` builds it.
    pub(crate) fn machine() -> Machine {
        let cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
        let mut bus = SystemBus::new();
        c64::install(&mut bus.io, &cfg);
        // `config` reads the flash, as it does on a real machine (volatile here).
        ue2_core::devices::flash::install(&mut bus.io, &cfg);
        let mut m = Machine::from_parts(cfg, bus, 0x30000, Symbols::empty());
        m.attach_c64(Box::new(Trx64Backend::new(Path::new("/nonexistent"))));
        m
    }

    /// [`machine`] with a firmware that runs: one `j .` at the entry, so `Machine::run` moves the clock and the port
    /// drives the C64 as in any run. (Without it the firmware faults at its first instruction, which the `config`
    /// tests rely on.)
    pub(crate) fn running() -> Machine {
        let mut m = machine();
        m.bus.ram[0x30000..0x30004].copy_from_slice(&0x0000_006f_u32.to_le_bytes()); // jal x0, 0
        m
    }

    /// A line as the run loop serves it (`runner::MonitorState::serve`): one that runs the C64 to a stop answers
    /// when the stop holds, and until then the machine runs, firmware and C64 together.
    fn serve(m: &mut Machine, s: &mut MonitorSession, st: &mut State, line: &str) -> Result<String, String> {
        let answer = exec(m, s, st, line)?;
        if !run::take_started(st) {
            return Ok(answer);
        }
        for _ in 0..1_000_000 {
            if let RunExit::Halted(why) = m.run(1_000) {
                panic!("{line}: the firmware stub halted: {why}");
            }
            if let Some((owner, answer)) = run::poll(m, st) {
                assert_eq!(owner, run::Owner::Line, "{line}");
                return answer;
            }
        }
        panic!("{line}: the run never answered");
    }

    /// S23 §9.2: the library's verbs answer against our host, on the machine's own C64.
    #[test]
    fn the_librarys_verbs_run_against_our_host() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let run = |m: &mut Machine, s: &mut MonitorSession, line: &str| {
            exec(m, s, &mut State::default(), line).expect(line)
        };

        let r = run(&mut m, &mut s, "r");
        assert!(r.contains("ADDR"), "the register panel: {r}");
        assert!(!r.contains(",c64,,"), "the marked spans are stripped for a reader: {r}");
        run(&mut m, &mut s, "wr 0400 de ad be ef");
        assert!(run(&mut m, &mut s, "m 0400 0403").contains("de ad be ef"), "the bytes just written");
        assert!(!run(&mut m, &mut s, "d 0400 0400").is_empty(), "a disassembly line");
        assert!(run(&mut m, &mut s, "help").contains("monitor"), "the help text the port audit walks");

        let err = exec(&mut m, &mut s, &mut st, "nonsense").unwrap_err();
        assert_eq!(err, "unknown monitor command 'nonsense'", "our dispatch takes what the library declines");
    }

    /// S23 §9.1, TRX64 Spec 864 item 13: the port audit. Every verb `help` lists answers on our host — drift from
    /// the daemon shows up here, on our side, rather than in someone's session.
    #[test]
    fn every_verb_in_help_answers_on_this_host() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let help = exec(&mut m, &mut s, &mut st, "help").expect("help");

        // Both help sections lay a verb out in its own column: an indented line, the verb, then two or more
        // spaces before the description. That is what tells a verb from the prose around it.
        let verbs: Vec<String> = help
            .lines()
            .filter(|line| line.starts_with(' '))
            .map(str::trim_start)
            .filter_map(|line| line.split_once("  "))
            .map(|(head, _)| head.split_whitespace().next().unwrap_or(""))
            .filter(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
            .map(str::to_string)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert!(verbs.len() > 30, "the audit must actually walk the list, not a handful: {verbs:?}");

        // Run control and the verbs that hand work to the firmware would drive the machine, and this machine has
        // no firmware to drive; they are covered by their own tests above.
        let drives_the_machine = ["g", "x", "z", "n", "next", "step", "ret", "return", "until", "dir", "reset"];
        let mut missing = Vec::new();
        let mut answered_now = Vec::new();
        for verb in &verbs {
            if drives_the_machine.contains(&verb.as_str()) {
                continue;
            }
            let answer = exec(&mut m, &mut s, &mut State::default(), verb);
            let text = match &answer {
                Ok(text) => text.clone(),
                Err(e) => e.clone(),
            };
            match text.starts_with("unknown monitor command") {
                true => missing.push(verb.as_str()),
                false if STILL_THE_DAEMONS.contains(&verb.as_str()) => answered_now.push(verb.as_str()),
                false => {}
            }
        }
        let unexpected: Vec<&str> = missing.iter().copied().filter(|v| !STILL_THE_DAEMONS.contains(v)).collect();
        assert!(unexpected.is_empty(), "in help but nothing answers, and not a known gap: {unexpected:?}");
        assert!(
            answered_now.is_empty(),
            "these answer now — take them out of STILL_THE_DAEMONS: {answered_now:?}"
        );
    }

    /// The verbs `monitor_help_text()` lists that `verbs::try_exec` does not dispatch at rev 638175d, and that we do
    /// not answer either.
    ///
    /// The library carries the DAEMON's help text while Spec 864's extraction is under way, so a second host is
    /// offered a list it cannot honour. That is upstream's to close — either the verbs move into the library or
    /// the help text narrows to what it dispatches — and this array is how we watch it happen: a verb that starts
    /// answering fails the test until it is taken out, and a new one that does not answer fails it too.
    ///
    /// Most of these are a host's own business (`mount`, `eject`, `savecrt`, `drivepower`, `turbo`, `warp`, `play`,
    /// `pause`), which is exactly why they cannot live in help as if they were the library's. We do not invent our
    /// own meanings for them: S23 §5 keeps `reu`, `uci` and `turbo` out on purpose. S38 answers the daemon's ring
    /// verbs on our side (`monitor::ring`).
    const STILL_THE_DAEMONS: [&str; 31] = [
        "bitmap", "bload", "bsave", "diff", "drive", "drivepower", "eject", "identify", "load", "log", "map",
        "mkdir", "model", "mount", "pause", "play", "rawframe", "recent", "save", "savecrt", "sf", "swapcrt",
        "swimlane", "taint", "trace", "tracedb", "traceindex", "tracering", "traprules", "turbo", "warp",
    ];

    /// S23 §4: `device fw` is the firmware's core — 32-bit, registers and DDR, no flags, no disassembler.
    #[test]
    fn the_firmware_core_is_a_device_of_its_own() {
        let mut m = machine();
        m.cpu.x[10] = 0x1234_5678;
        m.bus.ram[0x100] = 0x42;
        let mut st = State::default();
        let mut host = Host::new(&mut m, &mut st).expect("a host");

        assert_eq!(host.devices(), vec![Device::C64, Device::Host(FW)], "both drives are off at power-on (S27)");
        assert!(host.cpu(Device::C64).is_none(), "the 6502s are the machine's own");
        let view = host.cpu(Device::Host(FW)).expect("the firmware core");
        assert_eq!(view.addr_bits(), 32);
        assert!(view.flags().is_none(), "the RISC-V has no flag register");
        assert!(view.disasm(0x30000).is_none(), "and no disassembler here");
        assert!(!view.supports_debug_gates(), "the watch tables are a 6502 shape");
        assert_eq!(view.read(0x100), Some(0x42), "DDR through peek8");
        assert_eq!(view.registers().iter().find(|r| r.name == "a0").map(|r| r.value), Some(0x1234_5678));

        view.write(0x100, 0x43).expect("DDR is writable");
        assert_eq!(view.read(0x100), Some(0x43));
        assert!(view.write(0x1004_0000, 0).is_err(), "the firmware's IO is not");

        view.set_register("a0", 7).expect("a0");
        assert_eq!(view.registers().iter().find(|r| r.name == "a0").map(|r| r.value), Some(7));
        assert!(view.set_register("zero", 1).is_err(), "x0 is hardwired");
        assert!(view.set_register("nope", 1).is_err());
    }

    /// S23 §5: the verbs the library declines are ours, and `help` carries both lists.
    #[test]
    fn our_own_verbs_take_what_the_library_declines() {
        let mut m = machine();
        m.cpu.x[2] = 0x8000_1000;
        let mut s = MonitorSession::new();
        let mut st = State::default();

        let fw = exec(&mut m, &mut s, &mut st, "fw").expect("fw");
        assert!(fw.contains("sp   80001000"), "the firmware's registers: {fw}");
        assert!(exec(&mut m, &mut s, &mut st, "fw tasks").is_ok(), "the task list walks an unbooted kernel too");
        assert_eq!(
            exec(&mut m, &mut s, &mut st, "fw nonsense").unwrap_err(),
            "fw: usage: fw [tasks | halt | go | step [n]]"
        );

        let clock = exec(&mut m, &mut s, &mut st, "clock").expect("clock");
        assert!(clock.contains("emulator") && clock.contains("firmware") && clock.contains("c64"), "{clock}");

        let help = exec(&mut m, &mut s, &mut st, "help").expect("help");
        assert!(help.contains("the Ultimate side (S23)") && help.contains("clock"), "both lists: {help}");
    }

    /// S23 §6: the settings as stored, narrowed by name, and quoted names survive the split.
    #[test]
    fn config_reads_the_stored_settings() {
        assert_eq!(words(r#" "C64 and Cartridge Settings" "REU Size" "#), ["C64 and Cartridge Settings", "REU Size"]);

        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        // A machine built from parts has no firmware image, so no settings tables: the answer says so.
        let out = exec(&mut m, &mut s, &mut st, "config").expect("config");
        assert_eq!(out, "this firmware has no settings tables\n");
        assert!(exec(&mut m, &mut s, &mut st, "config flash").expect("config flash").contains("config pages in use"));
    }

    /// S23 §6: what `config set` and `config write` refuse, and why — the rule is `set` before `write`.
    #[test]
    fn config_set_and_write_say_what_they_will_not_do() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let line = |m: &mut Machine, st: &mut State, l: &str| exec(m, &mut MonitorSession::new(), st, l).unwrap_err();

        assert!(exec(&mut m, &mut s, &mut st, "config set a b").unwrap_err().contains("usage"));
        assert_eq!(
            line(&mut m, &mut st, "config set a b c"),
            "config set: [a] is not a store UE2 can set (S21 §3); \"b\" skipped",
            "the value is checked against the firmware's own definition before the firmware sees it"
        );
        assert!(
            line(&mut m, &mut st, "config write").starts_with("config write: nothing was set in this session"),
            "a page the firmware does not know about is overwritten from its own copy"
        );
        // A path on any medium is the firmware's to write; this machine has no settings to put there.
        assert!(line(&mut m, &mut st, "config write /Usb0/mine.cfg").contains("no settings tables"));
    }

    /// The firmware registers the block sits behind (command_if_pkg.vhd:7-25), as `CommandInterface`'s constructor
    /// writes them: the window at $DF18 and the block on.
    fn enable_uci(m: &mut Machine) {
        let block = trx64(m).expect("a backend").trx64().uci_mut().expect("the u64 profile carries the block");
        block.fw_write(0x0, 0x47);
        block.fw_write(0x1, 1);
    }

    /// S23 §6: `config read` hands the path to the running firmware through the command interface.
    #[test]
    fn config_read_goes_through_the_command_interface() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();

        // A firmware that never enabled the block: the answer says which setting turns it on.
        let err = exec(&mut m, &mut s, &mut st, "config read /flash/x.cfg").unwrap_err();
        assert!(err.starts_with("the firmware's command interface is off"), "{err}");
        assert!(exec(&mut m, &mut s, &mut st, "config read").unwrap_err().contains("usage"));
        assert!(exec(&mut m, &mut s, &mut st, "config read a b").unwrap_err().contains("usage"));

        // With the block on, the command is pushed and the firmware is run for the answer. This machine has no
        // firmware image, so the run faults at once — which is the answer, not a hang.
        enable_uci(&mut m);
        let err = exec(&mut m, &mut s, &mut st, "config read /flash/x.cfg").unwrap_err();
        assert!(err.starts_with("the firmware stopped with a command in flight"), "{err}");

        let wanted = b"\x04\x50/flash/x.cfg\0";
        let block = trx64(&mut m).expect("a backend").trx64().uci().expect("the block");
        let pushed: Vec<u8> = (0..wanted.len() as u16).map(|i| block.fw_read(0x800 + i)).collect();
        assert_eq!(pushed, wanted, "target 4, CTRL_CMD_LOAD_CONFIG, the path as a C string");
        let s = trx64(&mut m).unwrap().trx64().uci_status().unwrap();
        assert_eq!(s.command_length, wanted.len() as u16);
        assert!(s.new_command, "and the block is telling the firmware about it");
    }

    /// S23 §5: the Ultimate's own hardware, decoded from the registers the firmware reads.
    #[test]
    fn the_device_verbs_read_the_firmwares_registers() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let run = |m: &mut Machine, st: &mut State, l: &str| {
            exec(m, &mut MonitorSession::new(), st, l).unwrap_or_else(|e| panic!("{l}: {e}"))
        };

        let itu = run(&mut m, &mut st, "itu");
        assert!(itu.contains("capabilities  0x34000226"), "the capability word this machine advertises: {itu}");
        assert!(itu.contains("low  enabled"), "the interrupt controller as the ISR sees it: {itu}");

        let cart = run(&mut m, &mut st, "cart");
        assert!(cart.contains("cartridge     type 0x00 variant 0  none"), "{cart}");
        assert!(cart.contains("reu           off, 16 MB"), "the reset value of C64_REU_SIZE is 7: {cart}");
        assert!(cart.contains("cart rom      0x03c00000"), "where this firmware keeps it: {cart}");
        assert!(cart.contains("command intf  off"), "the firmware never enabled the block: {cart}");

        assert!(run(&mut m, &mut st, "flash").contains("volatile"), "the test machine's flash has no image");
        // The test machine installs neither, and each says which one is missing.
        assert_eq!(exec(&mut m, &mut s, &mut st, "sd").unwrap_err(), "this machine has no SD slot");
        assert_eq!(exec(&mut m, &mut s, &mut st, "usb").unwrap_err(), "this machine has no USB host");
        assert_eq!(exec(&mut m, &mut s, &mut st, "cart x").unwrap_err(), "cart: takes no arguments");

        // `dir` is the firmware's own listing, so on a machine with no firmware it says the door is shut.
        assert!(exec(&mut m, &mut s, &mut st, "dir a b").unwrap_err().contains("usage"));
        assert!(
            exec(&mut m, &mut s, &mut st, "dir /flash").unwrap_err().starts_with("the firmware's command interface"),
            "the listing goes through the command interface"
        );

        let audio = run(&mut m, &mut st, "audio");
        assert!(audio.contains("socket 1      empty"), "no ARMSID in this machine: {audio}");
        // The firmware programs one 32-byte window per mirror; a run that reaches one chip is one line.
        assert!(audio.contains("window        $d400-$d7ff -> chip 0"), "the C64's own SID: {audio}");
        assert_eq!(exec(&mut m, &mut s, &mut st, "net").unwrap_err(), "this machine has no Ethernet MAC");

        let help = exec(&mut m, &mut s, &mut st, "help").expect("help");
        assert_eq!(exec(&mut m, &mut s, &mut st, "trx").unwrap_err(), "this machine has no TRX block (--trx-io)");
        for verb in ["itu", "cart", "joy", "flash", "sd", "usb", "net", "audio", "trx"] {
            assert!(help.contains(&format!("\n  {verb} ")), "{verb} is in help: {help}");
        }
    }

    /// S37: `trx` reads the block of `--trx-io`.
    #[test]
    fn trx_shows_the_block() {
        let mut cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
        cfg.trx_io = ue2_core::TrxIo::On;
        let mut bus = SystemBus::new();
        c64::install(&mut bus.io, &cfg);
        ue2_core::devices::trx::install(&mut bus.io, &cfg);
        let mut m = Machine::from_parts(cfg, bus, 0x30000, Symbols::empty());
        m.attach_c64(Box::new(Trx64Backend::new(Path::new("/nonexistent"))));
        let out = exec(&mut m, &mut MonitorSession::new(), &mut State::default(), "trx").expect("trx");
        assert!(out.contains("id            TRX2  caps 0xef  caps2 0xbd"), "{out}");
        assert!(out.contains("debug         owner no  status 0x00000004"), "{out}");
        assert!(out.contains("unit 0        off  - $0000-$0000  action stop  hits 0"), "{out}");
        assert!(out.contains("engine        log off  taps   frames 0  dropped 0  apply idle"), "{out}");
        assert!(out.contains("stream 0      0x7000000 + 0x1000000  0 records"), "{out}");
        assert!(out.contains("cap_ctrl      every 0  cap_stat gen 0, cadence frames without a snap 0"), "{out}");
        assert!(out.contains("stop_pos      0x00000000  armed no, cycle 0, holding: no"), "{out}");
        assert!(out.contains("gate_ctrl     0x00000000  frz off  paused: no"), "{out}");
        assert!(out.contains("sh_status     0x00000000  session: no, sessions 0"), "{out}");
        assert!(out.contains("tx_ctrl       0x01000000"), "{out}");
        assert!(out.contains("px_ctrl       0x22  off, format 1, scale 2  (shown: no)"), "{out}");
        assert!(out.contains("px_size       960 x 540  stride 1920"), "{out}");
    }

    /// S45: without a C64 (a MultiCore run, `--c64 none`) the device views answer; the C64's verbs say why they do not.
    /// The MultiCore host shows PX_OSIZE and the running mode.
    #[test]
    fn device_views_answer_without_a_c64() {
        let mut cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
        (cfg.trx_io, cfg.icap) = (ue2_core::TrxIo::On, true);
        let mut bus = SystemBus::new();
        ue2_core::devices::overlay::install(&mut bus.io, &cfg);
        ue2_core::devices::trx::install(&mut bus.io, &cfg);
        let mut m = Machine::from_parts(cfg, bus, 0x30000, Symbols::empty());
        let out = exec(&mut m, &mut MonitorSession::new(), &mut State::default(), "trx").expect("trx");
        assert!(out.contains("px_ctrl       0x22  off, format 1, smoothing off  (shown: no)"), "{out}");
        assert!(out.contains("px_osize      1920 x 1080"), "{out}");
        assert!(out.contains("hdmi mode     1920 x 1080 at 148869143 Hz pixel clock"), "{out}");
        let err = exec(&mut m, &mut MonitorSession::new(), &mut State::default(), "r").unwrap_err();
        assert!(err.contains("needs a C64") && err.contains("trx"), "{err}");
    }

    /// S39 §3.8: while trxmon owns run control (OWNER) UE2's monitor refuses the verbs that run, step, halt or move
    /// the C64; reading verbs work.
    #[test]
    fn trxmon_owns_run_control() {
        let mut cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
        cfg.trx_io = ue2_core::TrxIo::On;
        let mut bus = SystemBus::new();
        c64::install(&mut bus.io, &cfg);
        ue2_core::devices::trx::install(&mut bus.io, &cfg);
        let mut m = Machine::from_parts(cfg, bus, 0x30000, Symbols::empty());
        m.attach_c64(Box::new(Trx64Backend::new(Path::new("/nonexistent"))));
        let link = m.bus.io.get::<ue2_core::devices::trx::Trx>().unwrap().debug();
        assert!(!link.0.own);
        {
            let c64 = m.bus.io.get_mut::<C64Port>().unwrap();
            let l = c64.trx_link().unwrap();
            let d = ue2_core::devices::trx::lock(&l).dbg.clone();
            ue2_core::devices::trx_dbg::lock(&d).own = true;
        }
        let (mut s, mut st) = (MonitorSession::new(), State::default());
        for line in ["c64 halt", "c64 go", "z", "g", "n", "until c000", "ret", "goto x", "frame -1", "rstep"] {
            assert_eq!(exec(&mut m, &mut s, &mut st, line).unwrap_err(), TRXMON_OWNS, "{line}");
        }
        assert!(exec(&mut m, &mut s, &mut st, "r").is_ok(), "reading verbs work");
        assert!(exec(&mut m, &mut s, &mut st, "m c000").is_ok());
    }

    /// S23 M3: both CPUs have run control, and they are not symmetric.
    #[test]
    fn run_control_holds_the_firmware_and_the_c64() {
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let run = |m: &mut Machine, st: &mut State, l: &str| {
            exec(m, &mut MonitorSession::new(), st, l).unwrap_or_else(|e| panic!("{l}: {e}"))
        };

        // The C64's halt is the machine's own stop, so it reads back out of the register the firmware uses.
        assert!(run(&mut m, &mut st, "c64").contains("running"));
        let halted = run(&mut m, &mut st, "c64 halt");
        assert!(halted.contains("c64  stopped"), "read back from C64_STOP, not from what we wrote: {halted}");
        assert_eq!(super::super::gdb::peek8(&m.bus, 0x1004_0001) & 1, 1, "the register itself carries the request");
        assert!(run(&mut m, &mut st, "c64 go").contains("c64  running"));

        // Holding the firmware holds everything, and the answer says so.
        assert!(run(&mut m, &mut st, "fw").contains("pc  "), "`fw` alone is still the register panel");
        let held = run(&mut m, &mut st, "fw halt");
        assert!(held.contains("fw   held") && held.contains("the C64 stands with it"), "{held}");
        assert!(run::firmware_held(&st), "and the run loop is told");
        assert!(run(&mut m, &mut st, "status").contains("fw   held"), "status carries both");
        assert!(run(&mut m, &mut st, "fw go").contains("fw   running"));
        assert!(!run::firmware_held(&st));

        assert!(exec(&mut m, &mut s, &mut st, "c64 step 0").unwrap_err().contains("not a step"));
        assert!(exec(&mut m, &mut s, &mut st, "c64 nonsense").unwrap_err().contains("usage"));
        assert!(exec(&mut m, &mut s, &mut st, "fw nonsense").unwrap_err().contains("usage"));
    }

    /// S23 M3: the run-control verbs in TRX64's spelling answer on the C64 while the library does not carry them.
    #[test]
    fn the_trx64_spelled_run_verbs_answer_on_the_c64() {
        let mut m = running();
        let mut s = MonitorSession::new();
        let mut st = State::default();
        let run = |m: &mut Machine, st: &mut State, l: &str| {
            exec(m, &mut MonitorSession::new(), st, l).unwrap_or_else(|e| panic!("{l}: {e}"))
        };

        // `bk` is the library's own and still answers; the run verbs are ours until they land upstream.
        assert!(exec(&mut m, &mut s, &mut st, "bk").is_ok(), "the library owns the breakpoint verb");

        assert!(run(&mut m, &mut st, "g").contains("c64  running"));
        assert!(run(&mut m, &mut st, "g c000").contains("c64  running"));
        assert_eq!(
            trx64(&mut m).unwrap().trx64().c64_core.reg_pc,
            0xc000,
            "`g addr` sets the PC before it lets go"
        );
        // c000 JSR c010 / NOP / JSR c010 / NOP / JMP c008 ... c010 NOP / RTS. Each verb runs the machine to its stop
        // and leaves the C64 stopped there.
        run(&mut m, &mut st, "wr c000 20 10 c0 ea 20 10 c0 ea 4c 08 c0");
        run(&mut m, &mut st, "wr c010 ea 60");
        let mut go = |m: &mut Machine, l: &str| serve(m, &mut s, &mut st, l).unwrap_or_else(|e| panic!("{l}: {e}"));
        let z = go(&mut m, "z");
        assert!(z.contains("stopped at $c010") && z.contains("1 instruction(s)"), "into the JSR: {z}");
        assert!(go(&mut m, "ret").contains("stopped at $c003"), "out of it, past the JSR");
        assert!(go(&mut m, "n").contains("stopped at $c004"), "a NOP is one instruction");
        let n = go(&mut m, "n");
        assert!(n.contains("stopped at $c007") && n.contains("1 instruction(s)"), "over the JSR as one: {n}");
        let step = go(&mut m, "step 3");
        assert!(step.contains("stopped at $c008") && step.contains("3 instruction(s)"), "{step}");
        assert!(go(&mut m, "until c008").ends_with("pc\n"), "already there: at once");
        let c64_step = go(&mut m, "c64 step 2");
        assert!(c64_step.contains("stopped at $c008") && c64_step.contains("2 instruction(s)"), "{c64_step}");
        assert!(go(&mut m, "z").contains("stopped"), "a step from a stopped C64 stops it again");

        assert!(exec(&mut m, &mut s, &mut st, "g zz").unwrap_err().contains("not an address"));
        assert!(exec(&mut m, &mut s, &mut st, "until").unwrap_err().contains("usage"));

        let help = exec(&mut m, &mut s, &mut st, "help").expect("help");
        assert!(help.contains("in TRX64's spelling"), "and they are in help: {help}");
    }

    /// The host trait's own run control, which the library's verbs call once TRX64 has moved them.
    #[test]
    fn the_host_trait_can_halt_and_step_the_c64() {
        let mut m = running();
        let mut st = State::default();
        let mut host = Host::new(&mut m, &mut st).expect("a host");

        host.set_halted(true).expect("halt");
        assert!(run::halted(&mut host), "through the same register as the firmware's own stop");
        host.set_halted(false).expect("go");
        assert!(!run::halted(&mut host));

        // A C64 that is driven by the firmware cannot finish an open-ended resume itself.
        match host.resume(trx64_monitor::RunUntil::Forever).expect("resume") {
            trx64_monitor::Resumption::Resumed { .. } => {}
            other => panic!("the firmware drives this C64: {other:?}"),
        }
        let stop = host.step(2, false).expect("step");
        assert_eq!(stop.reason, "step");
        assert_eq!(stop.steps.len(), 2, "one entry per retired instruction, for the library's flow tracker");
        assert!(run::halted(&mut host), "a step leaves the C64 stopped where it ended");

        // A bounded resume is the machine running to the stop, finished in the call.
        match host.resume(trx64_monitor::RunUntil::Cycles(100)).expect("cycles") {
            trx64_monitor::Resumption::Stopped(stop) => assert!(stop.reason.ends_with("cycles"), "{}", stop.reason),
            other => panic!("a bounded resume stops: {other:?}"),
        }
    }

    /// `until` over an REU transfer: the run is the port's own, with guest DDR lent, so a fetch brings the REU's
    /// bytes and a stash lands in DDR. When `until` still ran TRX64's core on its own without the lease, the fetch
    /// filled C64 memory with the REU's floating bus and the stash was dropped (UltimateNewcomer's loader, 2026-12-06).
    #[test]
    fn until_over_an_reu_transfer_moves_the_reus_bytes() {
        use ue2_core::c64host::C64Backend;
        /// `REU_MEMORY_BASE` (c64.h:14): the REU's RAM in guest DDR.
        const REU: usize = 0x0100_0000;
        let mut m = running();
        trx64(&mut m).unwrap().set_reu_enabled(true);
        m.bus.ram[REU..REU + 4].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        let (mut s, mut st) = (MonitorSession::new(), State::default());
        let mut run = |m: &mut Machine, line: &str| serve(m, &mut s, &mut st, line).expect(line);

        // REC registers $DF01 command, $DF02/03 C64 address, $DF04-06 REU address, $DF07/08 length.
        let reg = |r: u8, v: u8| [0xa9, v, 0x8d, r, 0xdf]; // LDA #v : STA $DFrr
        let mut prog = vec![0x78]; // SEI: no ROMs here, so no vectors to take
        for (r, v) in [(2, 0x00), (3, 0x04), (4, 0x00), (5, 0x00), (6, 0x00), (7, 0x04), (8, 0x00), (1, 0x81)] {
            prog.extend(reg(r, v)); // fetch REU $000000 -> $0400, 4 bytes, armed for the $FF00 trigger
        }
        prog.extend([0x8d, 0x00, 0xff]); // STA $FF00: the trigger
        for (r, v) in [(2, 0x10), (3, 0x04), (4, 0x00), (5, 0x01), (6, 0x00), (7, 0x04), (8, 0x00), (1, 0x90)] {
            prog.extend(reg(r, v)); // stash $0410 -> REU $000100, 4 bytes, at once
        }
        let end = 0xc000 + prog.len();
        prog.push(0xea); // NOP: where `until` stops
        let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
        run(&mut m, &format!("wr c000 {}", hex(&prog)));
        run(&mut m, "wr 0410 11 22 33 44");
        run(&mut m, "r pc=c000");

        let stop = run(&mut m, &format!("until {end:04x}"));
        assert!(stop.contains(&format!("at ${end:04x}")) && stop.ends_with("pc\n"), "stopped at the NOP: {stop}");
        let fetched = run(&mut m, "m 0400 0403");
        assert!(fetched.contains("de ad be ef"), "the fetch brought the REU's bytes, not its floating bus: {fetched}");
        assert_eq!(m.bus.ram[REU + 0x100..REU + 0x104], [0x11, 0x22, 0x33, 0x44], "the stash reached guest DDR");
    }

    /// A run to a stop it does not reach ends three ways, and its line hears each: `c64 halt`, the firmware held,
    /// and the machine's time running out. While it is on its way no other run starts.
    #[test]
    fn a_run_that_does_not_get_there_still_answers() {
        let mut m = running();
        let (mut s, mut st) = (MonitorSession::new(), State::default());
        let mut line =
            |m: &mut Machine, st: &mut State, l: &str| exec(m, &mut s, st, l).unwrap_or_else(|e| panic!("{l}: {e}"));
        line(&mut m, &mut st, "wr c000 4c 00 c0"); // JMP $C000
        line(&mut m, &mut st, "r pc=c000");
        type Line<'a> = dyn FnMut(&mut Machine, &mut State, &str) -> String + 'a;
        let on_its_way = |m: &mut Machine, st: &mut State, line: &mut Line| {
            assert_eq!(line(m, st, "until c100"), "", "the answer comes when the run ends");
            assert!(run::take_started(st));
            m.run(10_000);
            assert!(run::poll(m, st).is_none(), "still on its way");
        };

        on_its_way(&mut m, &mut st, &mut line);
        assert!(line(&mut m, &mut st, "c64 halt").contains("c64  stopped"));
        let (owner, answer) = run::poll(&mut m, &mut st).expect("ended by the halt");
        assert_eq!(owner, run::Owner::Line);
        assert!(answer.unwrap().ends_with("halted\n"));

        on_its_way(&mut m, &mut st, &mut line);
        line(&mut m, &mut st, "fw halt");
        let answer = run::poll(&mut m, &mut st).expect("ended by the firmware's stop").1.unwrap();
        assert!(answer.contains("stopped at $c00") && answer.ends_with("the firmware is held\n"), "{answer}");
        assert!(exec(&mut m, &mut MonitorSession::new(), &mut st, "z").unwrap_err().contains("`fw go` first"));
        line(&mut m, &mut st, "fw go");

        on_its_way(&mut m, &mut st, &mut line);
        assert!(exec(&mut m, &mut MonitorSession::new(), &mut st, "z").unwrap_err().contains("already running"));
        let answer = loop {
            m.run(100_000);
            if let Some((_, answer)) = run::poll(&mut m, &mut st) {
                break answer.unwrap();
            }
        };
        assert!(answer.contains("c64  stopped") && answer.ends_with("budget\n"), "{answer}");
        assert!(m.now_ms() >= 30_000, "after the machine's own 30 s");
    }

    /// `c64 reset` gives the pulse as the firmware gives it (c64.cc:615-623): the line held while the machine runs
    /// 100 µs. A run on its way ends with it, and a held firmware has no time to give the pulse in.
    #[test]
    fn a_reset_is_a_pulse_in_the_machines_time() {
        let mut m = running();
        let (mut s, mut st) = (MonitorSession::new(), State::default());
        let mut line = |m: &mut Machine, st: &mut State, l: &str| exec(m, &mut s, st, l);
        line(&mut m, &mut st, "wr c000 4c 00 c0").unwrap(); // JMP $C000
        line(&mut m, &mut st, "r pc=c000").unwrap();
        assert_eq!(line(&mut m, &mut st, "until c100").unwrap(), "");
        assert!(run::take_started(&mut st));

        let before = m.bus.now;
        line(&mut m, &mut st, "c64 reset").expect("reset");
        assert!(m.bus.now >= before + ue2_core::time::CLOCK_HZ / 10_000, "the machine ran with the line held");
        assert_eq!(peek8(&m.bus, 0x1004_0000) & 0x04, 0, "released through C64_MODE");
        assert_ne!(trx64(&mut m).unwrap().trx64().c64_core.reg_pc, 0xc000, "the 6510 took its reset vector");
        let (owner, answer) = run::poll(&mut m, &mut st).expect("the run ended with the reset");
        assert_eq!(owner, run::Owner::Line);
        assert!(answer.unwrap().ends_with("reset\n"));

        line(&mut m, &mut st, "fw halt").unwrap();
        assert!(line(&mut m, &mut st, "c64 reset").unwrap_err().contains("`fw go` first"));
    }

    /// `r a= x= y= sp=` hold over a step: the library writes them into the core the run executes (`c64_core`), not
    /// only into `cpu6510`, which the run copies back over (TRX64 v0.14.8; with v0.14.7 only `pc=` held).
    #[test]
    fn register_edits_hold_over_a_step() {
        let mut m = running();
        let (mut s, mut st) = (MonitorSession::new(), State::default());
        let mut run = |m: &mut Machine, line: &str| serve(m, &mut s, &mut st, line).expect(line);
        run(&mut m, "wr c000 ea ea"); // NOP NOP
        run(&mut m, "r pc=c000 a=12 x=34 y=56 sp=f0");
        run(&mut m, "step");
        let core = &trx64(&mut m).unwrap().trx64().c64_core;
        assert_eq!((core.reg_pc, core.reg_a, core.reg_x, core.reg_y, core.reg_sp), (0xc001, 0x12, 0x34, 0x56, 0xf0));
    }

    // ---- S38: the ring verbs and the monitor's files (docs/specs/S38-trx64-ring.md §7) ----

    /// A machine whose C64 has the firmware's ROMs and TRX64's rings on, booted to READY by the bridge alone: there
    /// is no firmware here, so the test advances the C64 itself, as `C64Port::tick` would. `None` without the ROMs.
    fn ringed() -> Option<(Machine, u64)> {
        let roms = std::env::var_os("UE2_FIRMWARE")
            .map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../firmware/1541ultimate"))
            .join("roms");
        if !roms.join("basic.bin").is_file() {
            eprintln!("skipping: no {} (set UE2_FIRMWARE)", roms.display());
            return None;
        }
        let mut m = machine();
        let mut c64 = Trx64Backend::new(&roms);
        c64.set_ring(true);
        m.attach_c64(Box::new(c64));
        let b = trx64(&mut m).unwrap();
        use ue2_core::c64host::C64Backend;
        b.advance_to(0);
        b.set_reset(true);
        b.set_reset(false);
        let mut now = 0;
        advance(&mut m, &mut now, 2500);
        Some((m, now))
    }

    fn advance(m: &mut Machine, now: &mut u64, ms: u64) {
        use ue2_core::c64host::C64Backend;
        for _ in 0..ms {
            *now += ue2_core::time::CLOCKS_PER_MS;
            trx64(m).unwrap().advance_to(*now);
        }
    }

    /// mark, goto, marks, frame, run, cadence, window, chis, rstep, ringdump and ringload, as the monitor answers
    /// them on our host.
    #[test]
    fn the_ring_verbs_go_back_and_forth_on_the_c64() {
        let Some((mut m, mut now)) = ringed() else { return };
        let dir = tempfile::tempdir().unwrap();
        let mut s = MonitorSession::new();
        let mut st = State { files: ring::MonitorFiles::new(dir.path().to_path_buf()), ..State::default() };
        let mut run = |m: &mut Machine, line: &str| exec(m, &mut s, &mut st, line).unwrap_or_else(|e| panic!("{line}: {e}"));

        run(&mut m, "wr ram c000 11");
        advance(&mut m, &mut now, 100);
        assert!(run(&mut m, "mark here").starts_with("MARK here @ Cycle"));
        let marked = trx64(&mut m).unwrap().trx64().c64_core.clk;
        run(&mut m, "wr ram c000 22");
        advance(&mut m, &mut now, 200);
        assert!(run(&mut m, "marks").contains("here"));

        let line = run(&mut m, "goto here");
        assert!(line.starts_with("STEP"), "{line}");
        assert!(run(&mut m, "m ram c000 c000").contains("11"), "the anchor's RAM");
        let clk = trx64(&mut m).unwrap().trx64().c64_core.clk;
        assert!(clk <= marked && marked - clk < 20_000, "the anchor at or before the mark's cycle: {clk} {marked}");
        advance(&mut m, &mut now, 50);
        assert_eq!(trx64(&mut m).unwrap().trx64().c64_core.clk, clk, "held on the anchor");
        assert!(run(&mut m, "frame -2").contains("frame"));
        assert!(run(&mut m, "frame +1").contains("frame"));
        assert!(run(&mut m, "rewind").contains("RINGBUFFER SIZE"));
        assert!(exec(&mut m, &mut MonitorSession::new(), &mut State::default(), "rstep").is_err(), "not on an anchor");

        assert!(run(&mut m, "ringdump dump/r.c64rering").contains("dump/r.c64rering"));
        assert!(dir.path().join("dump/r.c64rering").is_file());
        let r = exec(&mut m, &mut MonitorSession::new(), &mut State::default(), "ringdump dump/b.c64rering board");
        assert!(r.as_ref().is_err_and(|e| e.contains("trx64Hw")), "UE2's own anchors only: {r:?}");
        assert!(run(&mut m, "goto here").contains("frame"));
        assert!(run(&mut m, "run").starts_with("RUN"), "the release");
        advance(&mut m, &mut now, 100);
        assert!(trx64(&mut m).unwrap().trx64().c64_core.clk > clk, "runs on from the anchor");
        assert!(run(&mut m, "goto here").contains("frame"), "the mark survived the cut");
        run(&mut m, "run");

        assert!(run(&mut m, "chis 200").starts_with("# cpuhistory (live ring)"));
        let r = run(&mut m, "rstep 3");
        assert!(r.starts_with("reverse-step: undid 3 instruction(s)"), "{r}");
        assert!(run(&mut m, "cadence 2 30").contains("every 2 frame(s)"));
        assert!(run(&mut m, "window 20").contains("window: 20.0s"));

        let r = run(&mut m, "ringload dump/r.c64rering");
        assert!(r.starts_with("ringload: restored"), "{r}");
        assert!(run(&mut m, "m ram c000 c000").contains("22"), "the file's current anchor is the newest");
        assert!(run(&mut m, "goto here").contains("frame"), "the marks ride the file");
        assert!(run(&mut m, "m ram c000 c000").contains("11"));
    }

    /// The file verbs see the monitor directory and nothing outside it.
    #[test]
    fn the_monitor_files_stay_inside_their_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(outside.path().join("secret"), b"x").unwrap();
        // A link out of the directory; Windows needs a privilege to make one, so the link cases are Unix only.
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let mut f = ring::MonitorFiles::new(dir.path().to_path_buf());

        assert_eq!(f.resolve("sub/../a.asm").unwrap(), dir.path().join("a.asm"));
        assert_eq!(f.resolve("/a.asm").unwrap(), dir.path().join("a.asm"));
        let links: &[&str] = if cfg!(unix) { &["link/secret", "link"] } else { &[] };
        for &bad in ["..", "../x", "/../x", "sub/../../x"].iter().chain(links) {
            assert!(f.resolve(bad).is_err(), "{bad} is outside");
        }
        use trx64_monitor::Files;
        assert!(f.read(&outside.path().join("secret").display().to_string()).is_err(), "a host path is under the root");
        assert_eq!(f.set_cwd("sub").unwrap(), "/sub");
        assert_eq!(f.resolve("b").unwrap(), dir.path().join("sub/b"));
        assert_eq!(f.resolve("/b").unwrap(), dir.path().join("b"));
        assert!(f.set_cwd("..").is_ok() && f.set_cwd("..").is_err(), "cd stops at the root");
        f.write("new/c.bin", b"c").unwrap();
        assert_eq!(f.read("new/c.bin").unwrap(), b"c");
        assert!(f.list(".").unwrap().contains("new/"));
        assert!(f.mount("x.d64", 8).is_err(), "the drives are the firmware's");
    }

    /// `asm-file` assembles a file from the monitor directory into the C64 (it used to be an unknown command).
    #[test]
    fn asm_file_assembles_from_the_monitor_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("t.asm"), "*= $c000\nloop: lda #$01\n jmp loop\n").unwrap();
        std::fs::write(dir.path().join("noorg.asm"), "rts\n").unwrap();
        let mut m = machine();
        let mut s = MonitorSession::new();
        let mut st = State { files: ring::MonitorFiles::new(dir.path().to_path_buf()), ..State::default() };
        let out = exec(&mut m, &mut s, &mut st, "asm-file t.asm").expect("asm-file");
        assert!(out.contains("asm-file: $c000-$c004  5 bytes"), "{out}");
        assert!(exec(&mut m, &mut s, &mut st, "m c000 c004").unwrap().contains("a9 01 4c 00 c0"));
        assert!(exec(&mut m, &mut s, &mut st, "asm-file noorg.asm c100").unwrap().contains("$c100-$c100"));
        assert!(exec(&mut m, &mut s, &mut st, "asm-file noorg.asm").unwrap_err().contains("no address"));
        assert!(exec(&mut m, &mut s, &mut st, "asm-file ../t.asm").unwrap_err().contains("outside"));
    }
}
