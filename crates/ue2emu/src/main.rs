//! ue2emu — U64-II / C64 Ultimate firmware emulator.

mod audio;
mod c64roms;
mod cartslot;
mod config;
mod control;
mod coreprofile;
mod multicore;
mod gdb;
mod install;
mod keymap;
mod leds;
#[cfg(feature = "trx64")]
mod monitor;
mod net;
mod runner;
#[cfg(feature = "trx64")]
mod scenario;
mod usb;
mod usbdir;
#[cfg(feature = "trx64")]
mod vice;
mod window;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use ue2_core::devices::flash::FlashChip;
use ue2_core::machine::{LogFlags, MachineConfig};

use runner::{RunOptions, Speed};

#[derive(Parser)]
#[command(name = "ue2emu", version, about = "U64-II / C64 Ultimate firmware emulator")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Boot the firmware.
    Run(Box<RunArgs>),
    /// Run a .ue2 updater to populate a flash image, as on hardware (docs/status/install.md).
    Install(install::InstallArgs),
    /// Print every setting of a firmware image as a .cfg with its defaults, for `run --settings`
    /// (docs/specs/S21-settings.md).
    Settings(SettingsArgs),
    /// Run C64RE's Gherkin .feature files with the Ultimate's steps, each scenario on a fresh machine; `run`'s options
    /// choose the machine (docs/status/scenarios.md, docs/specs/S50-feature-scenarios.md).
    #[cfg(feature = "trx64")]
    Scenario(Box<ScenarioArgs>),
}

/// `ue2emu scenario` (S50).
#[cfg(feature = "trx64")]
#[derive(Args)]
struct ScenarioArgs {
    /// .feature files, or directories searched for them
    #[arg(required = true, value_name = "FILE|DIR")]
    paths: Vec<PathBuf>,
    /// Only the scenarios whose name contains this text (case ignored)
    #[arg(long, value_name = "NAME")]
    scenario: Option<String>,
    /// The result as JSON: {parseErrors, results, exitCode}
    #[arg(long)]
    json: bool,
    /// Where `I capture "label"` writes <scenario>/<label>.png [default: captures/ beside the feature file]
    #[arg(long, value_name = "DIR")]
    captures: Option<PathBuf>,
    /// Every input step presses this many cycles past where it would (C64RE Spec 899)
    #[arg(long, value_name = "N", conflicts_with_all = ["jitter_seed", "sweep"])]
    input_offset: Option<u64>,
    /// Every input step presses at an offset in the frame drawn from this seed
    #[arg(long, value_name = "S", allow_negative_numbers = true, conflicts_with = "sweep")]
    jitter_seed: Option<i64>,
    /// Run each scenario K times, the inputs at K places in the frame (offset i × frame / K)
    #[arg(long, value_name = "K")]
    sweep: Option<u64>,
    #[command(flatten)]
    run: RunArgs,
}

#[derive(Args)]
struct SettingsArgs {
    /// Firmware image: ultimate.elf, ultimate.app, a .ue2 update file or a MultiCore .txu
    /// [default: firmware/1541ultimate/target/u64ii/riscv/ultimate/result/ultimate.elf]
    #[arg(long = "firmware", visible_alias = "elf")]
    elf: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum SpeedArg {
    Realtime,
    Max,
}

/// S37: `--trx-io`, the board's bitstream.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum TrxIoArg {
    /// On when the firmware image is TRX firmware
    Auto,
    /// The TRX bitstream
    On,
    /// Gideon's bitstream: 0x101A0000 unmapped, the ID reads 0
    Off,
}

/// S38: `--ring`, TRX64's rings.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum RingArg {
    On,
    Off,
}

/// S47: `--flash-chip`.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum FlashChipArg {
    /// Infineon S25FL128L, JEDEC 01 60 18: config at 0xFE8000
    S25fl128l,
    /// Winbond W25Q128JV, JEDEC EF 40 18, the C64U's: config at 0xFF0000, status registers and block protection
    W25q128,
}

/// The board model and what it picks: label, FPGA type and flash chip (`run`, `install`;
/// docs/specs/S47-c64u-flash-install.md §2).
#[derive(Args)]
pub struct ModelArgs {
    /// ITU capability word, hex [default: 34000226, an XC7A100T; with --board c64u 24000226, an XC7A50T]
    #[arg(long, value_parser = parse_hex)]
    caps: Option<u32>,
    /// The board: u64ii (default); c64u, the C64 Ultimate: the Bling Board, an XC7A50T and the W25Q128 flash; or c64cu,
    /// the C64C Ultimate: the same board with an XC7A100T. --caps and --flash-chip win over what the model picks
    #[arg(long, value_name = "MODEL", value_parser = ["u64ii", "c64u", "c64cu"])]
    board: Option<String>,
    /// The SPI flash chip: s25fl128l or w25q128 [default: w25q128 with --board c64u or c64cu, else s25fl128l]
    #[arg(long, value_enum, value_name = "CHIP")]
    flash_chip: Option<FlashChipArg>,
    /// The FPGA core number as the firmware shows it, e.g. 126 [default: that of the firmware's bitstream for this
    /// FPGA type, else 125]
    #[arg(long, value_name = "CORE", value_parser = ue2_core::fpgacore::parse_core)]
    fpga_core: Option<u8>,
}

/// `CAPAB_FPGA_TYPE`, capability bits 29:28 (itu.h): 2 the XC7A50T, 3 the XC7A100T (w25q_flash.cc:82-84).
pub const CAPAB_FPGA_TYPE: u32 = 0x3000_0000;

impl ModelArgs {
    /// Whether `--caps` or `--board` names the FPGA type.
    pub fn names_fpga(&self) -> bool {
        self.caps.is_some() || self.board.is_some()
    }

    /// The model into `cfg`: the board's label, the capability word (`--caps` as given, else the default with the
    /// board's FPGA type) and the chip (`--flash-chip`, else the board's). Returns the start-up line that names the
    /// chip and where it came from.
    pub fn apply(&self, cfg: &mut MachineConfig) -> String {
        let board = self.board.as_deref();
        if matches!(board, Some("c64u" | "c64cu")) {
            cfg.board = ue2_core::devices::board::Board::C64U;
        }
        match (self.caps, board) {
            (Some(caps), _) => {
                cfg.capabilities = caps;
                cfg.capabilities_explicit = true;
            }
            // S47 D2: the C64U's FPGA is the XC7A50T. The C64C boards have the XC7A100T (issue #55).
            (None, Some("c64u")) => cfg.capabilities = cfg.capabilities & !CAPAB_FPGA_TYPE | 2 << 28,
            (None, Some("c64cu")) => cfg.capabilities = cfg.capabilities & !CAPAB_FPGA_TYPE | 3 << 28,
            (None, _) => {}
        }
        let (chip, why) = match (self.flash_chip, board) {
            (Some(FlashChipArg::S25fl128l), _) => (FlashChip::S25fl128l, "--flash-chip"),
            (Some(FlashChipArg::W25q128), _) => (FlashChip::W25q128, "--flash-chip"),
            (None, Some("c64u")) => (FlashChip::W25q128, "--board c64u"),
            (None, Some("c64cu")) => (FlashChip::W25q128, "--board c64cu"),
            (None, Some(_)) => (FlashChip::S25fl128l, "--board u64ii"),
            (None, None) => (FlashChip::S25fl128l, "default"),
        };
        cfg.flash_chip = chip;
        format!("flash: {} ({why}), FPGA type {}", chip.name(), cfg.capabilities >> 28 & 3)
    }

    /// The core number into `cfg` (issue #55): `--fpga-core`, else that of the first `.bit` header for the machine's
    /// FPGA type in the `firmware` file, else at the start of the `flash` image; a header not in
    /// `fpgacore::KNOWN`, or none, leaves the default. Call after [`Self::apply`]. Returns the start-up line.
    pub fn apply_core(&self, cfg: &mut MachineConfig, firmware: Option<&Path>, flash: Option<&Path>) -> String {
        use ue2_core::fpgacore;
        if let Some(core) = self.fpga_core {
            cfg.fpga_version = core;
            return format!("fpga core: 1{core:02X} (--fpga-core)");
        }
        let fpga_type = cfg.capabilities >> 28 & 3;
        let found = firmware
            .and_then(|path| Some((path, fpgacore::in_file(&std::fs::read(path).ok()?, fpga_type)?)))
            .or_else(|| flash.and_then(|path| Some((path, fpgacore::at_start(&file_start(path)?, fpga_type)?))));
        let Some((path, header)) = found else {
            return format!("fpga core: 1{:02X} (default)", cfg.fpga_version);
        };
        match header.known() {
            Some(known) => {
                cfg.fpga_version = known.core;
                format!("fpga core: 1{:02X} (bitstream {header} in {}: {})", known.core, path.display(), known.what)
            }
            None => format!("fpga core: 1{:02X} (default; bitstream {header} in {} not known)", cfg.fpga_version, path.display()),
        }
    }
}

/// The first 4 KiB of a file, where a flash image holds the bitstream's header; None if it cannot be read.
fn file_start(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut start = Vec::new();
    std::fs::File::open(path).ok()?.take(4096).read_to_end(&mut start).ok()?;
    Some(start)
}

/// The C64 behind the cart/DMA registers (docs/specs/S14-c64-trx64.md).
#[derive(Clone, Copy, ValueEnum)]
enum C64Arg {
    /// Register stub only (T0): no C64 picture, DMA loads time out
    None,
    /// TRX64 (needs the `trx64` cargo feature)
    Trx64,
}

#[derive(Args)]
struct RunArgs {
    /// Flags from a TOML file: each key a long flag without its dashes, relative paths from the file's directory;
    /// flags on the command line replace the file's (docs/examples/ue2emu.example.toml)
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Firmware image: ultimate.elf (with symbols), ultimate.app, a .ue2 update file or a MultiCore .txu (its app)
    /// [default: firmware/1541ultimate/target/u64ii/riscv/ultimate/result/ultimate.elf]
    #[arg(long = "firmware", visible_alias = "elf")]
    elf: Option<PathBuf>,
    /// Firmware roms directory [default: firmware/1541ultimate/roms]
    #[arg(long)]
    roms: Option<PathBuf>,
    /// Persistent SPI flash image (created erased if missing)
    #[arg(long)]
    flash: Option<PathBuf>,
    /// SD card image
    #[arg(long)]
    sd: Option<PathBuf>,
    /// C64 behind the cart/DMA registers [default: trx64 when built with the trx64 feature, else none]
    #[arg(long, value_enum)]
    c64: Option<C64Arg>,
    #[command(flatten)]
    model: ModelArgs,
    /// Emulated 100 MHz clocks per instruction, at least 1 [default: 4]
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    clocks_per_insn: Option<u64>,
    #[arg(long, value_enum, default_value = "realtime")]
    speed: SpeedArg,
    /// Run without a window
    #[arg(long)]
    headless: bool,
    /// A second window with the machine's lights: case LEDs 1-3 and the case strip, with --board c64u also the
    /// keyboard lighting and the SHIFT LOCK lamp (docs/specs/S48-leds.md). The control commands leds and leds-png work
    /// without it
    #[arg(long)]
    leds: bool,
    /// Control script to execute (see docs/specs/S08-frontend-control.md)
    #[arg(long)]
    script: Option<PathBuf>,
    /// Serve the control protocol on ADDR, e.g. 127.0.0.1:6400
    #[arg(long)]
    control: Option<String>,
    /// Stop after this many wall-clock seconds
    #[arg(long)]
    max_seconds: Option<f64>,
    /// GDB remote stub address, e.g. 127.0.0.1:1234; the machine waits at reset until the debugger continues
    #[arg(long)]
    gdb: Option<String>,
    /// VICE binary monitor for the C64, for third-party debuggers (default 127.0.0.1:6502; S23 §8)
    #[arg(long, value_name = "ADDR", num_args = 0..=1, default_missing_value = "127.0.0.1:6502")]
    vice_monitor: Option<String>,
    /// Logging: unmapped, io, irq, cart (comma separated)
    #[arg(long, value_delimiter = ',')]
    log: Vec<String>,
    /// TRX64-Ultimate's IO block at 0x101A0000 and the rest of its bitstream: the ID, the interrupt, the RGB565 pixel
    /// layer over the C64, the reSID8 control, 1541-only drives and the expansion port's slot block. auto: on for TRX
    /// firmware; a bare --trx-io is on (docs/specs/S37-trx-pixel-layer.md, S43-trx-resid8-drive-slot.md)
    #[arg(long, value_enum, value_name = "MODE", num_args = 0..=1, default_missing_value = "on", default_value = "auto")]
    trx_io: TrxIoArg,
    /// TRX64's time-travel rings on the C64 (delta ring, CPU history, a checkpoint per frame); they record while the
    /// C64 runs at 1 MHz (docs/specs/S38-trx64-ring.md)
    #[arg(long, value_enum, value_name = "MODE", num_args = 0..=1, default_missing_value = "on", default_value = "on")]
    ring: RingArg,
    /// FPGA blocks the bitstream lacks: by their TRX_FEATURES names reu, sampler, uci, jtag, turbo, apply, streams;
    /// resid8 for the two-SID reDIP (TRX_SID=redip2); core for the whole swappable core; none = all present. Needs --trx-io (docs/specs/S41-core-dev-mode.md)
    #[arg(long, value_name = "LIST")]
    absent: Option<String>,
    /// How an absent block's app window answers: noack (the access never completes) or ack0, for all, or per block as
    /// sampler=noack,uci=ack0,core=noack [default: ack0 for all; for the core that is the host's decoupler, noack a host without one]
    #[arg(long, value_name = "MODE")]
    absent_mode: Option<String>,
    /// A noack access is logged and completed as ack0 instead of halting; the end of the run counts the stalls per
    /// address
    #[arg(long)]
    absent_continue: bool,
    /// A MultiCore core in place of the C64 core, from a profile: its ID word, CAPS, its register file in the TRX
    /// block and the hand-over page; a multicore profile brings the ICAP loader. Needs --trx-io
    /// (docs/specs/S44-multicore-cores.md)
    #[arg(long, value_name = "FILE.toml")]
    core: Option<PathBuf>,
    /// The MultiCore host's ICAP loader at 0x10060600: ID 0x7A, decouple, the bitstream port (S44)
    #[arg(long)]
    icap: bool,
    /// The hand-over page at 0x03EFF000 as the host app writes it, over the profile's: path=,core=,id=,version=,
    /// host=<8 hex>,video=[pal50|ntsc60|pal60|ntsc50:]480p|720p|1080p|... (S44). In a MultiCore run the HDMI
    /// mode starts as video names it (S45)
    #[arg(long, value_name = "SPEC")]
    handover: Option<String>,
    /// The monitor on the HDMI port: an HDMI screen that offers only 576p50, 480p60, 720p50, 720p60, 1080p50,
    /// 1080p60, 800x600, 1024x768 or 1280x1024 (the MultiCore host app puts that mode up), or none (no hot-plug,
    /// no EDID) [default: a 1920x1080@60 HDMI monitor] (docs/specs/S45-multicore-video.md)
    #[arg(long, value_name = "MODE")]
    screen: Option<String>,
    /// The monitor on the HDMI port answers with this EDID: a file of 128 bytes (one block) or 256 (two), served as
    /// it is (docs/specs/S45-multicore-video.md)
    #[arg(long, value_name = "FILE", conflicts_with = "screen")]
    edid: Option<PathBuf>,
    /// The .cor bundles the host app's core starts are found among, by the SHA-256 of what reaches the ICAP loader or
    /// the flash at an IPROG (S44 phase B)
    #[arg(long, value_name = "DIR")]
    cor_dir: Option<PathBuf>,
    /// The profiles of those cores, <core id or manifest name>.toml as for --core; ID "TRX2" is the C64 core (S44 phase B)
    #[arg(long, value_name = "DIR")]
    core_dir: Option<PathBuf>,
    /// The directory the monitor's file verbs (asm-file, ringdump, ringload, ls, cd) are confined to [default: the
    /// current directory]
    #[arg(long, value_name = "DIR")]
    monitor_dir: Option<PathBuf>,
    /// Do not seed the overlay user interface into blank flash config
    #[arg(long)]
    no_overlay_ui: bool,
    /// Firmware settings from a .cfg file (the firmware's own format), written into the flash before the firmware
    /// runs, at every start; repeatable, later files win (docs/specs/S21-settings.md)
    #[arg(long, value_name = "FILE.cfg")]
    settings: Vec<PathBuf>,
    /// Keep running when a firmware fault hook fires
    #[arg(long)]
    no_halt: bool,
    /// Record the last 256 PCs, printed when a fault hook halts the machine (implied by --gdb; about 3 % MIPS)
    #[arg(long)]
    trace: bool,
    /// Execute idle loops instruction by instruction instead of fast-forwarding them to the next device event
    /// (docs/specs/S19-idle-skip.md)
    #[arg(long)]
    no_idle_skip: bool,
    #[command(flatten)]
    net: net::NetArgs,
    #[command(flatten)]
    usb: usb::UsbArgs,
    #[command(flatten)]
    audio: audio::AudioArgs,
    #[command(flatten)]
    c64_roms: c64roms::C64RomsArgs,
    /// A cartridge in the physical expansion port, served independently of the internal cartridge:
    /// FILE.crt[,rw|,save=OUT.crt][,flash-decode=11|15|both] (docs/status/cart-slot.md)
    #[arg(long, value_name = "SPEC")]
    cart_slot: Option<cartslot::CartSlotSpec>,
    /// C64 matrix keys held from power-on until the control command `release` lets them go, e.g. `cbm` or
    /// `cbm+z` (the firmware scans the keyboard once at boot, u64_config.cc:965)
    #[arg(long, value_name = "KEYS", value_parser = control::keys_by_names)]
    hold_key: Option<Vec<keymap::MatrixKey>>,
}

fn parse_hex(s: &str) -> Result<u32, String> {
    u32::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| e.to_string())
}

/// Whether to attach TRX64 as the C64: `--c64`, else the build's default (`run` and `install`).
fn c64_selected(arg: Option<C64Arg>) -> Result<bool> {
    Ok(match arg {
        None => cfg!(feature = "trx64"),
        Some(C64Arg::None) => false,
        Some(C64Arg::Trx64) if cfg!(feature = "trx64") => true,
        Some(C64Arg::Trx64) => bail!("--c64 trx64: this ue2emu was built without the trx64 feature"),
    })
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn main() -> Result<()> {
    let argv = config::with_file(Cli::command(), std::env::args_os().collect())?;
    match Cli::parse_from(argv).cmd {
        Cmd::Run(args) => run(*args),
        Cmd::Install(args) => install::install(args),
        Cmd::Settings(args) => settings(args),
        #[cfg(feature = "trx64")]
        Cmd::Scenario(args) => std::process::exit(scenario_cmd(*args)?),
    }
}

/// `ue2emu scenario`: the features, on machines `run`'s options describe; exits 0, 1 or 2 as C64RE's feature runs do.
#[cfg(feature = "trx64")]
fn scenario_cmd(a: ScenarioArgs) -> Result<i32> {
    for (given, flag) in [(a.run.script.is_some(), "--script"), (a.run.control.is_some(), "--control"), (a.run.gdb.is_some(), "--gdb")] {
        if given {
            bail!("{flag}: a scenario drives the machine itself");
        }
    }
    // S50 §3: `run`'s options, the window and the speakers included: with `--headless` neither, unless `--audio on`.
    let setup = configure(a.run)?;
    // S50 D2: media go in through the firmware's REST API on a forward of the scenario's own.
    if let Some(net) = setup.opts.net.as_ref().filter(|n| n.mode != net::NetMode::User) {
        bail!("--net {:?}: a scenario reaches the firmware's REST API through --net user, which it switches on itself", net.mode);
    }
    let opts = scenario::Options {
        paths: a.paths,
        scenario: a.scenario,
        json: a.json,
        captures: a.captures,
        placement: scenario::offset::Placement { offset: a.input_offset, seed: a.jitter_seed },
        sweep: a.sweep,
    };
    if setup.headless {
        return scenario::main(&opts, &setup);
    }
    // With a window: winit keeps the main thread, the scenarios run on another, and the window follows their machines.
    let stage = window::Stage::default();
    let staged = scenario::Staged { setup: &setup, stage: stage.clone() };
    std::thread::scope(|s| {
        let worker = std::thread::Builder::new().name("ue2-scenario".into()).spawn_scoped(s, || {
            // The window closes when the run is over, also when it ends in an error or a panic.
            let _over = StageOver(stage.clone());
            scenario::main(&opts, &staged)
        })?;
        let shown = window::run_stage(&setup.cfg, &setup.opts, stage.clone());
        let code = worker.join().map_err(|_| anyhow::anyhow!("the scenario thread panicked"))??;
        shown.map(|()| code)
    })
}

/// Finishes a scenario window's stage when the scenario thread ends, however it ends.
#[cfg(feature = "trx64")]
struct StageOver(window::Stage);

#[cfg(feature = "trx64")]
impl Drop for StageOver {
    fn drop(&mut self) {
        self.0.finish();
    }
}

fn default_firmware() -> PathBuf {
    repo_root().join("firmware/1541ultimate/target/u64ii/riscv/ultimate/result/ultimate.elf")
}

/// `ue2emu settings`: the image's settings as a .cfg on stdout.
fn settings(a: SettingsArgs) -> Result<()> {
    let elf = a.elf.unwrap_or_else(default_firmware);
    let mut ram = vec![0; ue2_core::bus::RAM_SIZE];
    let fw = ue2_core::loader::load_firmware(&elf, &mut ram)?;
    let tables = ue2_core::settings::tables(&ram, &fw.segments);
    let stores = ue2_core::settings::stores(&tables);
    print!("{}", ue2_core::settings::template(&stores, &elf.display().to_string()));
    Ok(())
}

/// What `run`'s options make: the machine, how it runs, and the C64 ROMs still to go into its flash.
pub struct MachineSetup {
    pub cfg: MachineConfig,
    pub opts: RunOptions,
    pub headless: bool,
    pub c64_roms: c64roms::C64RomsArgs,
}

impl MachineSetup {
    /// `--c64-roms` into the flash image `cfg` names, before the machine opens it.
    pub fn apply_c64_roms(&self, cfg: &MachineConfig) -> Result<()> {
        self.c64_roms.apply(cfg.flash_image.as_deref(), cfg.capabilities, cfg.flash_chip, &cfg.rom_dir)
    }
}

fn run(a: RunArgs) -> Result<()> {
    let setup = configure(a)?;
    // Before the machine opens the image.
    setup.apply_c64_roms(&setup.cfg)?;
    let MachineSetup { cfg, opts, headless, .. } = setup;
    if headless {
        if opts.leds {
            eprintln!("--leds: no window with --headless; the control commands leds and leds-png show the lights");
        }
        runner::run_headless(cfg, opts)
    } else {
        window::run_window(cfg, opts)
    }
}

/// `run`'s options as a machine and its run options.
fn configure(a: RunArgs) -> Result<MachineSetup> {
    let elf = a.elf.unwrap_or_else(default_firmware);
    let roms = a.roms.unwrap_or_else(|| repo_root().join("firmware/1541ultimate/roms"));

    let mut cfg = MachineConfig::new(elf, roms);
    eprintln!("{}", a.model.apply(&mut cfg));
    if let Some(c) = a.clocks_per_insn {
        cfg.clocks_per_insn = c;
    }
    cfg.flash_image = a.flash;
    let (firmware, flash) = (cfg.elf.clone(), cfg.flash_image.clone());
    eprintln!("{}", a.model.apply_core(&mut cfg, Some(&firmware), flash.as_deref()));
    cfg.sd_image = a.sd;
    cfg.overlay_ui = !a.no_overlay_ui;
    cfg.trx_io = match a.trx_io {
        TrxIoArg::Auto => ue2_core::TrxIo::Auto,
        TrxIoArg::On => ue2_core::TrxIo::On,
        TrxIoArg::Off => ue2_core::TrxIo::Off,
    };
    cfg.absent = ue2_core::absent::AbsentConfig::parse(a.absent.as_deref(), a.absent_mode.as_deref(), a.absent_continue)
        .map_err(|e| anyhow::anyhow!(e))?;
    (cfg.core, cfg.icap, cfg.handover) = coreprofile::configure(a.core.as_deref(), a.icap, a.handover.as_deref())?;
    if let Some(screen) = &a.screen {
        cfg.screen = ue2_core::devices::i2c::Screen::parse(screen).map_err(|e| anyhow::anyhow!(e))?;
    }
    if let Some(path) = &a.edid {
        let bytes = std::fs::read(path).with_context(|| format!("--edid {}", path.display()))?;
        cfg.screen = ue2_core::devices::i2c::Screen::from_edid(&bytes).map_err(|e| anyhow::anyhow!(e))?;
    }
    cfg.halt_on_fault = !a.no_halt;
    cfg.trace = a.trace || a.gdb.is_some();
    cfg.idle_skip = !a.no_idle_skip;
    cfg.settings = a.settings;
    let mut log = LogFlags::default();
    for flag in &a.log {
        match flag.as_str() {
            "unmapped" => log.unmapped = true,
            "io" => log.io = true,
            "irq" => log.irq = true,
            "cart" => log.cart = true,
            other => bail!("unknown --log flag '{other}' (expected unmapped, io, irq, cart)"),
        }
    }
    cfg.log = log;
    let net = net::configure(a.net, &mut cfg)?;
    let (usb_dirs, usb_dir_work) = usb::configure(a.usb, &mut cfg)?;
    let c64 = c64_selected(a.c64)?;
    if a.cart_slot.is_some() && !c64 {
        bail!("--cart-slot needs the TRX64 C64 (--c64 trx64)");
    }
    let audio = audio::configure(a.audio, a.headless);

    let opts = RunOptions {
        speed: match a.speed {
            SpeedArg::Realtime => Speed::Realtime,
            SpeedArg::Max => Speed::Max,
        },
        script: a.script,
        control: a.control,
        max_seconds: a.max_seconds,
        gdb: a.gdb,
        vice_monitor: a.vice_monitor,
        net,
        c64,
        audio,
        usb_dirs,
        usb_dir_work,
        cart_slot: a.cart_slot,
        hold_keys: a.hold_key.unwrap_or_default(),
        ring: matches!(a.ring, RingArg::On),
        cor_dir: a.cor_dir,
        core_dir: a.core_dir,
        leds: a.leds,
        console_stdout: true,
        monitor_dir: match a.monitor_dir {
            Some(dir) => {
                if !dir.is_dir() {
                    bail!("--monitor-dir {}: not a directory", dir.display());
                }
                dir
            }
            None => std::env::current_dir()?,
        },
    };
    Ok(MachineSetup { cfg, opts, headless: a.headless, c64_roms: a.c64_roms })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use ue2_core::devices::board::Board;

    /// `ue2emu run ARGS`, parsed.
    fn run_args(args: &[&str]) -> RunArgs {
        let argv: Vec<OsString> = ["ue2emu", "run"].iter().chain(args).map(OsString::from).collect();
        let argv = config::with_file(Cli::command(), argv).unwrap();
        let Cmd::Run(a) = Cli::try_parse_from(argv).unwrap().cmd else { panic!("run") };
        *a
    }

    /// `ue2emu run ARGS`, its model applied to a fresh configuration.
    fn run_model(args: &[&str]) -> (MachineConfig, String) {
        let a = run_args(args);
        let mut cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
        let line = a.model.apply(&mut cfg);
        (cfg, line)
    }

    /// S47 T5: the board model picks the chip and the FPGA type; --flash-chip and --caps win over it.
    #[test]
    fn the_model_picks_chip_and_fpga() {
        let pick = |args: &[&str]| {
            let (cfg, line) = run_model(args);
            (cfg.flash_chip, cfg.capabilities, cfg.capabilities_explicit, cfg.board == Board::C64U, line)
        };
        let (chip, caps, explicit, c64u, line) = pick(&[]);
        assert_eq!((chip, caps, explicit, c64u), (FlashChip::S25fl128l, 0x3400_0226, false, false));
        assert_eq!(line, "flash: S25FL128L (default), FPGA type 3");
        assert_eq!(pick(&["--board", "u64ii"]).4, "flash: S25FL128L (--board u64ii), FPGA type 3");
        let (chip, caps, explicit, c64u, line) = pick(&["--board", "c64u"]);
        assert_eq!((chip, caps, explicit, c64u), (FlashChip::W25q128, 0x2400_0226, false, true));
        assert_eq!(line, "flash: W25Q128 (--board c64u), FPGA type 2");
        // A 100T C64U: the model's chip, the word's FPGA.
        let (chip, caps, explicit, c64u, _) = pick(&["--board", "c64u", "--caps", "34000226"]);
        assert_eq!((chip, caps, explicit, c64u), (FlashChip::W25q128, 0x3400_0226, true, true));
        let (chip, _, _, _, line) = pick(&["--board", "c64u", "--flash-chip", "s25fl128l"]);
        assert_eq!((chip, line.as_str()), (FlashChip::S25fl128l, "flash: S25FL128L (--flash-chip), FPGA type 2"));
        let (chip, caps, ..) = pick(&["--flash-chip", "w25q128"]);
        assert_eq!((chip, caps), (FlashChip::W25q128, 0x3400_0226), "a 100T U64-II with the W25Q");
        // Issue #55: the C64C Ultimate is the C64U's board with the XC7A100T.
        let (chip, caps, explicit, c64u, line) = pick(&["--board", "c64cu"]);
        assert_eq!((chip, caps, explicit, c64u), (FlashChip::W25q128, 0x3400_0226, false, true));
        assert_eq!(line, "flash: W25Q128 (--board c64cu), FPGA type 3");
        assert_eq!(pick(&["--board", "c64cu", "--caps", "24000226"]).1, 0x2400_0226, "--caps wins");
    }

    /// S50 §3: a scenario with `--headless` is silent unless `--audio on`; with its window it plays, as `run` does; a
    /// WAV either way.
    #[test]
    fn a_headless_scenario_is_silent_unless_asked() {
        let scenario = |args: &[&str]| {
            let argv: Vec<OsString> =
                ["ue2emu", "scenario", "x.feature"].iter().chain(args).map(OsString::from).collect();
            let argv = config::with_file(Cli::command(), argv).unwrap();
            let Cmd::Scenario(a) = Cli::try_parse_from(argv).unwrap().cmd else { panic!("scenario") };
            let run = a.run;
            audio::configure(run.audio, run.headless)
        };
        assert!(!scenario(&["--headless"]).device);
        assert!(scenario(&["--headless", "--audio", "on"]).device);
        assert!(scenario(&[]).device, "a scenario with its window plays");
        assert!(!scenario(&["--audio", "off"]).device);
        let wav = scenario(&["--headless", "--audio-wav", "out.wav"]);
        assert_eq!((wav.device, wav.wav), (false, Some(PathBuf::from("out.wav"))));
        let run = run_args(&[]);
        assert!(audio::configure(run.audio, run.headless).device, "run with a window keeps its speakers");
    }

    /// Issue #55: the core number from the firmware's bitstream for the machine's FPGA type, else from the flash;
    /// --fpga-core wins.
    #[test]
    fn the_core_number_follows_the_firmware() {
        let tmp = tempfile::tempdir().unwrap();
        let bit = |part: &str, date: &str, time: &str| {
            let mut out = vec![0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00, 0x00, 0x01];
            for (key, text) in [(b'a', "u64_mk2_artix;UserID=0XFFFFFFFF;Version=2024.1"), (b'b', part), (b'c', date), (b'd', time)] {
                out.push(key);
                out.extend_from_slice(&(text.len() as u16 + 1).to_be_bytes());
                out.extend_from_slice(text.as_bytes());
                out.push(0);
            }
            out
        };
        // An update file with both 1.2.1 bitstreams, a flash with 1.1.0's at 0.
        let firmware = tmp.path().join("update.ue2");
        let mut data = vec![0x13; 64];
        data.extend(bit("7a50tfgg484", "2026/09/29", "20:08:54"));
        data.extend(bit("7a100tfgg484", "2026/09/29", "20:38:58"));
        std::fs::write(&firmware, data).unwrap();
        let flash = tmp.path().join("flash.bin");
        std::fs::write(&flash, bit("7a50tfgg484", "2026/02/28", "17:51:28")).unwrap();
        let other = tmp.path().join("ultimate.app");
        std::fs::write(&other, [0x13; 64]).unwrap();
        let core = |args: &[&str], firmware: &Path, flash: Option<&Path>| {
            let a = run_args(args);
            let mut cfg = MachineConfig::new(PathBuf::new(), PathBuf::new());
            a.model.apply(&mut cfg);
            let line = a.model.apply_core(&mut cfg, Some(firmware), flash);
            (cfg.fpga_version, line)
        };
        let (version, line) = core(&["--board", "c64u"], &firmware, Some(&flash));
        assert_eq!(version, 0x26);
        assert!(line.starts_with("fpga core: 126 (bitstream u64_mk2_artix 7a50tfgg484 2026/09/29 20:08:54 in "), "{line}");
        assert!(line.ends_with(": Commodore 1.2.1, measured)"), "{line}");
        let (version, line) = core(&["--board", "c64cu"], &firmware, None);
        assert_eq!(version, 0x26);
        assert!(line.contains("7a100tfgg484") && line.ends_with("taken as the XC7A50T's)"), "{line}");
        // No bitstream in the file: the flash's, here 1.1.0's; on a 100T that one does not fit.
        assert_eq!(core(&["--board", "c64u"], &other, Some(&flash)).0, 0x25);
        assert_eq!(core(&["--board", "c64cu"], &other, Some(&flash)), (0x25, "fpga core: 125 (default)".into()));
        assert_eq!(core(&["--board", "c64u"], &other, None), (0x25, "fpga core: 125 (default)".into()));
        // --fpga-core wins, also from a config file.
        assert_eq!(core(&["--board", "c64u", "--fpga-core", "127"], &firmware, None), (0x27, "fpga core: 127 (--fpga-core)".into()));
        let file = tmp.path().join("ue2emu.toml");
        std::fs::write(&file, "fpga-core = 126\n").unwrap();
        assert_eq!(core(&["--config", file.to_str().unwrap()], &other, None).0, 0x26);
        // A bitstream for the FPGA type that is not a known one keeps the default and says so.
        let unknown = tmp.path().join("unknown.ue2");
        std::fs::write(&unknown, bit("7a50tfgg484", "2025/01/01", "00:00:00")).unwrap();
        let (version, line) = core(&["--board", "c64u"], &unknown, None);
        assert_eq!(version, 0x25);
        assert!(line.starts_with("fpga core: 125 (default; bitstream u64_mk2_artix 7a50tfgg484 2025/01/01 00:00:00 in "), "{line}");
    }

    /// S47 T5: `flash-chip` and `board` as `--config` keys.
    #[test]
    fn the_model_from_a_config_file() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("ue2emu.toml");
        std::fs::write(&file, "board = 'c64u'\nflash-chip = 's25fl128l'\n").unwrap();
        let (cfg, line) = run_model(&["--config", file.to_str().unwrap()]);
        assert_eq!((cfg.flash_chip, cfg.capabilities >> 28 & 3), (FlashChip::S25fl128l, 2));
        assert_eq!(line, "flash: S25FL128L (--flash-chip), FPGA type 2");
        let (cfg, _) = run_model(&["--config", file.to_str().unwrap(), "--flash-chip", "w25q128"]);
        assert_eq!(cfg.flash_chip, FlashChip::W25q128, "the command line wins");
    }
}
