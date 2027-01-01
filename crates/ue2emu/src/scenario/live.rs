//! A scenario's machine: a fresh emulator per scenario, stood still between the scenario's requests (S50).
//!
//! The emulation thread's side is [`Driver`]: it holds the whole machine (firmware and C64) while the scenario thread
//! reads it, runs it in slices that end where the C64 reaches the requested cycle, and syncs the C64 to the machine's
//! clock after each. A run to an address arms the bridge's monitor stop in its standing form, so the whole C64 stands
//! on the instruction. During a REST call (D2, D4) the machine runs free.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};

use anyhow::{anyhow, bail, Context, Result};
use c64_bridge::{MonitorStop, Trx64Backend, KEY_NAMES};
use ue2_core::devices::c64::C64Port;
use ue2_core::host::{HostInput, Rocker};
use ue2_core::machine::{Machine, MachineConfig};
use ue2_core::render::{overlay_shown, text_dump, Renderer};
use ue2_core::time;

use super::gherkin::{Lens, Scenario};
use super::rest::{self, Medium};
use super::run::{Geometry, Input, Target, Vic};
use super::screen::{self, SCREEN_COLS, SCREEN_ROWS};
use crate::runner::{self, Command, EmuHandle, RunOptions};

/// A run whose C64 clock has not moved for this long in the machine's time is given up: the firmware holds the C64.
const STALL_MS: u64 = 5_000;
/// Boot: the C64 is warmed to `READY.` in steps of this many frames, at most `BOOT_FRAMES_MAX` (C64RE polls 20 at
/// a time up to 400; the firmware's own boot comes first here).
const BOOT_POLL_FRAMES: u64 = 20;
const BOOT_FRAMES_MAX: u64 = 3_000;
/// `I press the menu button` holds it as the control language's `button` does.
const BUTTON_MS: u64 = 100;

/// A request from the scenario thread.
pub enum Req {
    /// Stand the machine from now on; answered once it stands.
    Hold(Sender<()>),
    /// Run until the C64 reaches cycle `until`, or fetches `pc`; answered with (cycle, reached pc).
    Run { until: u64, pc: Option<u16>, done: Sender<Result<(u64, bool), String>> },
    /// Anything against the standing machine.
    Call(Box<dyn FnOnce(&mut Machine) + Send>),
    /// Let the machine run free.
    Release,
}

struct Running {
    until: u64,
    pc: Option<u16>,
    done: Sender<Result<(u64, bool), String>>,
    last_clk: u64,
    moved_ms: u64,
}

fn trx64(m: &mut Machine) -> Option<&mut Trx64Backend> {
    m.bus.io.get_mut::<C64Port>()?.backend_mut()?.as_any_mut()?.downcast_mut::<Trx64Backend>()
}

/// The emulation thread's side of a scenario.
#[derive(Default)]
pub struct Driver {
    held: bool,
    run: Option<Running>,
}

impl Driver {
    /// The machine stands: the run loop serves requests only.
    pub fn stands(&self) -> bool {
        self.held && self.run.is_none()
    }

    pub fn serve(&mut self, m: &mut Machine, req: Req) {
        match req {
            Req::Hold(done) => {
                self.held = true;
                m.sync_c64();
                let _ = done.send(());
            }
            Req::Release => {
                self.held = false;
                self.finish(m, Err("the machine was released".into()));
            }
            Req::Call(f) => f(m),
            Req::Run { until, pc, done } => {
                m.sync_c64();
                let now_ms = m.now_ms();
                let Some(b) = trx64(m) else {
                    let _ = done.send(Err("this machine has no TRX64 C64".into()));
                    return;
                };
                let clk = b.trx64().c64_core.clk;
                if pc.is_none() && clk >= until {
                    let _ = done.send(Ok((clk, false)));
                    return;
                }
                if let Some(pc) = pc {
                    b.monitor_run_standing(MonitorStop::Pc(pc));
                }
                self.run = Some(Running { until, pc, done, last_clk: clk, moved_ms: now_ms });
            }
        }
    }

    /// The instructions of the next slice: at most `max`, fewer when the run's cycle is nearer.
    pub fn slice(&self, m: &mut Machine, max: u64) -> u64 {
        let Some(run) = &self.run else { return max };
        let cpi = m.cfg.clocks_per_insn.max(1);
        let Some(b) = trx64(m) else { return max };
        let (clk, hz) = (b.trx64().c64_core.clk, u64::from(b.trx64().timing().cpu_hz).max(1));
        let clocks = (run.until.saturating_sub(clk) * time::CLOCK_HZ).div_ceil(hz);
        clocks.div_ceil(cpi).clamp(1, max)
    }

    /// After a slice: the C64 synced, and the run answered when it reached its cycle or address.
    pub fn after_slice(&mut self, m: &mut Machine) {
        if self.run.is_none() {
            return;
        }
        m.sync_c64();
        let now_ms = m.now_ms();
        let Some(b) = trx64(m) else {
            self.finish(m, Err("the C64 went away (core absent)".into()));
            return;
        };
        let clk = b.trx64().c64_core.clk;
        let run = self.run.as_mut().expect("checked");
        if run.pc.is_some() {
            if let Some(hit) = b.monitor_hit() {
                self.finish(m, Ok((hit.cycle, true)));
                return;
            }
        }
        if clk >= run.until {
            self.finish(m, Ok((clk, false)));
            return;
        }
        if clk != run.last_clk {
            (run.last_clk, run.moved_ms) = (clk, now_ms);
        } else if now_ms.saturating_sub(run.moved_ms) >= STALL_MS {
            self.finish(
                m,
                Err(format!(
                    "the C64 stood at cycle {clk} for {} s of the machine's time — the firmware holds it (a stop, a pause \
                     or a reset)",
                    STALL_MS / 1000
                )),
            );
        }
    }

    fn finish(&mut self, m: &mut Machine, answer: Result<(u64, bool), String>) {
        let Some(run) = self.run.take() else { return };
        if run.pc.is_some() {
            if let Some(b) = trx64(m) {
                b.monitor_clear();
            }
        }
        let _ = run.done.send(answer);
    }
}

/// The scenario thread's side: one emulator, its REST port and its scratch directory.
pub struct Live {
    emu: Option<EmuHandle>,
    port: u16,
    rom_dir: PathBuf,
    renderer: Option<Renderer>,
    pub log: Vec<String>,
    _scratch: tempfile::TempDir,
}

/// A free TCP port on 127.0.0.1 for the forward to the firmware's port 80.
fn free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0").context("finding a free port for the REST forward")?;
    Ok(l.local_addr()?.port())
}

impl Live {
    /// A fresh machine: the flash copied into a scratch directory (the file itself is only read), `--net user` with a
    /// forward from a free host port to the firmware's port 80, and the machine held from its first slice.
    pub fn start(
        mut cfg: MachineConfig,
        mut opts: RunOptions,
        apply_roms: impl FnOnce(&MachineConfig) -> Result<()>,
    ) -> Result<Live> {
        if !opts.c64 {
            bail!("a scenario runs on the C64: this machine has none (--c64 none)");
        }
        let scratch = tempfile::Builder::new().prefix("ue2-scenario-").tempdir().context("a scratch directory")?;
        let flash = scratch.path().join("flash.bin");
        if let Some(src) = cfg.flash_image.take() {
            if src.exists() {
                std::fs::copy(&src, &flash).with_context(|| format!("copying the flash {}", src.display()))?;
            }
        }
        cfg.flash_image = Some(flash);
        // `--c64-roms` go into the copy.
        apply_roms(&cfg)?;
        opts.usb_dir_work = scratch.path().join("usb-dir-work");
        opts.console_stdout = false;
        (opts.script, opts.control, opts.max_seconds, opts.gdb) = (None, None, None, None);
        // The REST API is the firmware's "Web Remote Control Service", which Commodore's C64U 1.2.1 ships switched
        // off: switched on in the scratch flash, after the user's .cfg files so it wins.
        let web = scratch.path().join("scenario-rest.cfg");
        std::fs::write(&web, "; ue2emu scenario (S50 D2): media go in through the REST API\n[Network Settings]\nWeb Remote Control Service=Enabled\n")
            .context("writing the REST setting")?;
        cfg.settings.push(web);
        let port = free_port()?;
        cfg.capabilities |= ue2_core::devices::rmii::CAPAB_ETH_RMII;
        let mut hostfwd = opts.net.take().map(|n| n.hostfwd).unwrap_or_default();
        hostfwd.extend(ue2_net::HostFwd::parse_list(&format!("tcp:127.0.0.1:{port}:80"))?);
        opts.net = Some(crate::net::NetOptions { mode: crate::net::NetMode::User, hostfwd, web_port: None, unique_id: None });
        let rom_dir = cfg.rom_dir.clone();
        let emu = runner::spawn(cfg, &opts)?;
        let mut live = Live { emu: Some(emu), port, rom_dir, renderer: None, log: Vec::new(), _scratch: scratch };
        live.hold()?;
        Ok(live)
    }

    /// S50: this machine as a scenario window shows it; None once it has stopped.
    pub fn shown(&self) -> Option<crate::window::Shown> {
        let emu = self.emu.as_ref()?;
        Some(crate::window::Shown { ctl: emu.ctl.clone(), mips: emu.mips.clone(), speed_pct: emu.speed_pct.clone() })
    }

    fn emu(&self) -> Result<&EmuHandle> {
        self.emu.as_ref().ok_or_else(|| anyhow!("the emulator has stopped"))
    }

    fn send(&self, req: Req) -> Result<()> {
        let emu = self.emu()?;
        emu.ctl.commands.send(Command::Scenario(req)).map_err(|_| anyhow!("the emulator has stopped"))?;
        emu.join.thread().unpark();
        Ok(())
    }

    fn hold(&mut self) -> Result<()> {
        let (tx, rx) = mpsc::channel();
        self.send(Req::Hold(tx))?;
        rx.recv().map_err(|_| anyhow!("the emulator stopped"))
    }

    fn release(&mut self) -> Result<()> {
        self.send(Req::Release)
    }

    /// `f` on the standing machine.
    fn call<R: Send + 'static>(&mut self, f: impl FnOnce(&mut Machine) -> R + Send + 'static) -> Result<R> {
        let (tx, rx) = mpsc::channel();
        self.send(Req::Call(Box::new(move |m| {
            let _ = tx.send(f(m));
        })))?;
        rx.recv().map_err(|_| anyhow!("the emulator stopped"))
    }

    fn c64<R: Send + 'static>(&mut self, f: impl FnOnce(&mut trx64_core::Machine) -> R + Send + 'static) -> Result<R> {
        self.call(move |m| trx64(m).map(|b| f(b.trx64())))?.ok_or_else(|| anyhow!("this machine has no TRX64 C64"))
    }

    fn run_req(&mut self, until: u64, pc: Option<u16>) -> Result<(u64, bool)> {
        let (tx, rx) = mpsc::channel();
        self.send(Req::Run { until, pc, done: tx })?;
        rx.recv().map_err(|_| anyhow!("the emulator stopped"))?.map_err(|e| anyhow!(e))
    }

    /// A REST call with the machine running free, then held again.
    fn rest<R>(&mut self, f: impl FnOnce(u16) -> Result<R>) -> Result<R> {
        self.release()?;
        let r = f(self.port);
        self.hold()?;
        r
    }

    fn screen_ready(&mut self) -> Result<bool> {
        let vic = self.vic()?;
        if vic.bitmap || vic.screen_base == 0 {
            return Ok(false);
        }
        let codes = self.read(vic.screen_base, SCREEN_COLS * SCREEN_ROWS, Lens::Ram)?;
        Ok(screen::shows(&codes, "READY.", SCREEN_COLS))
    }

    /// Where a scenario starts: warmed to `READY.`, the `# model:` set, the medium in (S50 D2, D4), at a frame
    /// boundary. What was done goes to `log`.
    pub fn boot(&mut self, sc: &Scenario, medium: Option<&Path>) -> Result<()> {
        let f = self.geometry()?.cycles_per_frame();
        let mut warmed = 0;
        let mut ready = false;
        while warmed < BOOT_FRAMES_MAX && !ready {
            let clk = self.clk()?;
            self.run_to(clk + BOOT_POLL_FRAMES * f)?;
            warmed += BOOT_POLL_FRAMES;
            ready = self.screen_ready()?;
        }
        self.log.push(if ready {
            format!("switched on and warmed to the BASIC prompt ({warmed} frames)")
        } else {
            format!("switched on for {warmed} frames; it never reached a BASIC prompt — a typed line would go into nothing")
        });
        if let Some(model) = &sc.model {
            let line = self.switch_model(model)?;
            self.log.push(line);
        }
        if let Some(path) = medium {
            let line = self.insert(path)?;
            self.log.push(line);
            // C64RE: a medium that runs starts the schedule at the next frame boundary; a started PRG 30 frames on.
            let g = self.geometry()?;
            let pos = self.frame_position()?;
            let clk = self.clk()?;
            self.run_to(clk + (g.cycles_per_frame() - pos % g.cycles_per_frame()) % g.cycles_per_frame())?;
            if Medium::of(path)? == Medium::Prg {
                let clk = self.clk()?;
                self.run_to(clk + 30 * g.cycles_per_frame())?;
            }
        }
        Ok(())
    }

    /// Stop the emulator and wait for its thread.
    pub fn stop(&mut self) {
        if let Some(emu) = self.emu.take() {
            let _ = emu.ctl.commands.send(Command::Quit);
            emu.join.thread().unpark();
            let _ = emu.join.join();
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Target for Live {
    fn clk(&mut self) -> Result<u64> {
        self.c64(|m| m.c64_core.clk)
    }

    fn geometry(&mut self) -> Result<Geometry> {
        self.c64(|m| {
            let g = trx64_core::vic_line_trace::FrameGeometry::of(m);
            Geometry {
                model: g.model.to_string(),
                cycles_per_line: g.cycles_per_line,
                lines_per_frame: g.lines_per_frame,
                first_line: g.first_line,
                probe_line: (u64::from(g.window.last_line) + 1) % g.lines_per_frame,
                cpu_hz: u64::from(m.timing().cpu_hz),
            }
        })
    }

    fn frame_position(&mut self) -> Result<u64> {
        self.c64(|m| trx64_core::vic_line_trace::frame_position(m))
    }

    fn run_to(&mut self, until: u64) -> Result<u64> {
        Ok(self.run_req(until, None)?.0)
    }

    fn run_to_pc(&mut self, pc: u16, until: u64) -> Result<(u64, bool)> {
        self.run_req(until, Some(pc))
    }

    fn pc(&mut self) -> Result<u16> {
        self.c64(|m| m.c64_core.reg_pc)
    }

    fn read(&mut self, addr: u16, len: usize, lens: Lens) -> Result<Vec<u8>> {
        let lens = lens.name();
        self.c64(move |m| (0..len).map(|i| m.peek_lens(addr.wrapping_add(i as u16), lens)).collect())
    }

    fn vic(&mut self) -> Result<Vic> {
        self.c64(|m| {
            let (d011, d018) = (m.vic.read_reg(0x11), m.vic.read_reg(0x18));
            let base = m.vic_bank_base().wrapping_add(u16::from(d018 >> 4) << 10);
            // BMM, $D011 bit 5: no character matrix.
            Vic { screen_base: base, bitmap: d011 & 0x20 != 0 }
        })
    }

    fn frame_hash(&mut self) -> Result<u64> {
        self.call(|m| m.bus.io.get::<C64Port>().and_then(C64Port::frame).map(|f| screen::fnv1a(&f.indices)).unwrap_or(0))
    }

    fn drive_busy(&mut self) -> Result<Option<bool>> {
        self.call(|m| m.bus.io.get::<C64Port>().map(|p| p.drive_lights()[0].1))
    }

    fn input(&mut self, input: &Input) -> Result<()> {
        let ev = match input {
            Input::Key { name, down } if name == "RESTORE" => HostInput::Restore(*down),
            Input::Key { name, down } => {
                let i = KEY_NAMES.iter().position(|k| k == name).ok_or_else(|| anyhow!("{name} is not a C64 key"))?;
                HostInput::Key { row: (i / 8) as u8, col: (i % 8) as u8, down: *down }
            }
            Input::Joystick { port, directions } => {
                let mut lines = 0xFFu8;
                for d in directions {
                    let bit = ["up", "down", "left", "right", "fire"].iter().position(|x| x == d).unwrap_or(7);
                    lines &= !(1 << bit);
                }
                HostInput::JoystickPort { port: *port, lines: lines | 0xE0 }
            }
            Input::MenuButton(down) => HostInput::MenuButton(*down),
            Input::Rocker(g) => {
                // As the control language's `rocker`: without the TRX block nothing decodes the ESP32's events.
                if !self.call(|m| m.trx_io())? {
                    bail!("I use the rocker \"{g}\": only the TRX bitstream decodes the ESP32's events (--trx-io)");
                }
                HostInput::Rocker(Rocker::by_name(g).ok_or_else(|| anyhow!("{g} is not a rocker gesture"))?)
            }
        };
        self.call(move |m| m.input(ev))
    }

    fn button_ms(&mut self) -> Result<u64> {
        // S42: with the TRX block the menu button is the rocker's up, which the board holds 200 ms.
        let trx = self.call(|m| m.trx_io())?;
        Ok(if trx { ue2_core::devices::wifi::ESP_EVENT_HOLD / time::CLOCKS_PER_MS } else { BUTTON_MS })
    }

    fn rocker_ms(&mut self) -> Result<u64> {
        Ok(ue2_core::devices::wifi::ESP_EVENT_HOLD / time::CLOCKS_PER_MS)
    }

    fn menu_text(&mut self) -> Result<String> {
        self.call(|m| {
            let snap = m.display();
            if overlay_shown(&snap) {
                text_dump(&snap)
            } else {
                String::new()
            }
        })
    }

    fn console_text(&mut self) -> Result<String> {
        // The console up to where the machine stands: the run loop drains it after every slice.
        let console = self.emu()?.ctl.console.clone();
        let text = console.lock().unwrap_or_else(std::sync::PoisonError::into_inner).text();
        Ok(text)
    }

    fn capture(&mut self, path: &Path) -> Result<()> {
        let snap = self.call(|m| m.display())?;
        let renderer = match self.renderer.take() {
            Some(r) => r,
            None => {
                let font = self.rom_dir.join("chars.bin");
                Renderer::new(&std::fs::read(&font).with_context(|| format!("capture: read the font {}", font.display()))?)
            }
        };
        let (w, h) = Renderer::output_size(&snap);
        let mut pixels = Vec::new();
        self.renderer.insert(renderer).render_scaled(&snap, &mut pixels, (w, h));
        crate::control::write_png(path, &pixels, w, h)
    }

    fn eject(&mut self, next: &Path) -> Result<Option<String>> {
        if !matches!(Medium::of(next)?, Medium::Disk(_)) {
            return Ok(None);
        }
        self.rest(rest::remove_disk).map(Some)
    }

    fn insert(&mut self, path: &Path) -> Result<String> {
        let path = path.to_path_buf();
        self.rest(move |port| rest::put_medium(port, &path))
    }

    fn switch_model(&mut self, model: &str) -> Result<String> {
        let model = model.to_ascii_lowercase();
        let line = self.rest(|port| rest::set_system_mode(port, &model))?;
        // The firmware wrote the video format; the bridge switches the C64 at the next frame boundary (S25 §2).
        for _ in 0..100 {
            let g = self.geometry()?;
            if g.model == model {
                let clk = self.clk()?;
                return Ok(format!("{line}: the C64 is a {model} from cycle {clk}"));
            }
            let clk = self.clk()?;
            self.run_to(clk + g.cycles_per_frame())?;
        }
        bail!("{line}, but the C64 is still a {} 100 frames later", self.geometry()?.model)
    }
}
