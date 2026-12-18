//! Device models. Each module owns its IO windows and exposes `install`.

pub mod bling;
pub mod board;
pub mod c64;
pub mod case_leds;
pub mod drives;
pub mod flash;
pub mod hdmi_mode;
pub mod i2c;
pub mod iec;
pub mod itu;
pub mod misc;
pub mod overlay;
pub mod rmii;
pub mod sdcard;
pub mod streams;
pub mod trng;
pub mod trx;
pub mod trx_dbg;
pub mod trx_engine;
pub mod trx_sb;
pub mod trx_session;
pub mod u64io;
pub mod usb;
pub mod wifi;

use crate::io::IoMap;
use crate::machine::MachineConfig;

pub fn install_all(map: &mut IoMap, cfg: &MachineConfig) {
    itu::install(map, cfg);
    board::install(map, cfg);
    bling::install(map, cfg);
    i2c::install(map, cfg);
    c64::install(map, cfg);
    usb::install(map, cfg);
    iec::install(map, cfg);
    misc::install(map, cfg);
    rmii::install(map, cfg);
    flash::install(map, cfg);
    wifi::install(map, cfg);
    sdcard::install(map, cfg);
    streams::install(map, cfg);
    u64io::install(map, cfg);
    overlay::install(map, cfg);
    // S37: after the C64 port, which hands it the VIC frame count.
    trx::install(map, cfg);
    // S36: U64II_KEYB_JOY reads the port lines the C64 port combines.
    let joy_lines = map.get::<c64::C64Port>().map(c64::C64Port::joy_lines);
    if let (Some(lines), Some(io)) = (joy_lines, map.get_mut::<u64io::U64Io>()) {
        io.joy_lines = lines;
    }
    // S48: the SHIFT LOCK holds left SHIFT in the firmware's scan and in the C64's keyboard alike.
    if let Some(lock) = map.get::<bling::Bling>().map(bling::Bling::shift_lock_cell) {
        if let Some(io) = map.get_mut::<u64io::U64Io>() {
            io.shift_lock = lock.clone();
        }
        if let Some(port) = map.get_mut::<c64::C64Port>() {
            port.set_shift_lock(lock);
        }
    }
    // S42: with `--trx-io` the ESP32's events from the WiFi UART hold ITU buttons 1 and 2 and the C64's reset.
    if let Some(buttons) = map.get::<wifi::Wifi>().and_then(wifi::Wifi::esp_buttons) {
        if let Some(itu) = map.get_mut::<itu::Itu>() {
            itu.esp = Some(buttons.clone());
        }
        if let Some(port) = map.get_mut::<c64::C64Port>() {
            port.set_esp_buttons(buttons);
        }
    }
}
