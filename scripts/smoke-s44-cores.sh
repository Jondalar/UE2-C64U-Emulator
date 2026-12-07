#!/usr/bin/env bash
# S44 S7: a MultiCore core's own application runs alone as its core (docs/specs/S44-multicore-cores.md), at each HDMI mode of
# S45. Stops at the first failure and exits non-zero.
#
#   scripts/smoke-s44-cores.sh KIT
#
# KIT (not in this repo; TRX64U-MultiCore's core lanes deliver it): amiga1200.cor and amiga.cor, and the ELF of the link of
# each one's application, amiga1200.elf and amiga.elf. The two cores share the ID word "AMIG"; each has an application of its
# own.
# MULTICORE: a TRX64U-MultiCore checkout at the kit's commit (default: ../TRX64U-MultiCore beside this repo). Its
# tools/ue2emu_core.py gives what is the core's business: the profile (cores/<core>/app/ue2emu.toml), the identity its
# application prints, the .cor's place on the stick, the ROM stand-ins, and the firmware (the .cor's own application with
# the link's symbols).
# ROMs come from $UE2_FIRMWARE (default firmware/1541ultimate), each run has a fresh flash image.
#
# Runs:
#   a1200-480p, -576p, -720p, -1080p   the A1200 profile with the hand-over's video at that mode: the multicore board
#                                       with a valid page, the A1200 identified, the menu in the pixel layer, a png (its
#                                       size is the mode the application chose after the hand-over, printed)
#   a500                                the A500's application with its profile: the same ID word, the A500 identified
#   control                             the A1200 run expecting the A500: it must fail
#   none                                no ICAP, no page (--core with board = "monolith", no handover): the monolith board

# shellcheck disable=SC2034,SC2154 # the core's facts are set by eval of tools/ue2emu_core.py
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
kit=${1:-}
mc=${MULTICORE:-$repo/../TRX64U-MultiCore}
roms=${UE2_FIRMWARE:-$repo/firmware/1541ultimate}/roms
usage() {
    echo "usage: $0 KIT (amiga1200.cor, amiga1200.elf, amiga.cor, amiga.elf; MULTICORE=checkout; $roms, set UE2_FIRMWARE)" >&2
    echo "  $1" >&2
    exit 2
}
[[ -n $kit && -d $kit ]] || usage "no KIT directory"
for f in amiga1200.cor amiga1200.elf amiga.cor amiga.elf; do
    [[ -f $kit/$f ]] || usage "no $kit/$f"
done
[[ -f $mc/tools/ue2emu_core.py ]] || usage "no TRX64U-MultiCore checkout at $mc (set MULTICORE)"
[[ -f $roms/chars.bin ]] || usage "no ROMs in $roms"
kit=$(cd "$kit" && pwd)
mc=$(cd "$mc" && pwd)

cargo build --release --locked --manifest-path "$repo/Cargo.toml" -p ue2emu
bin=${CARGO_TARGET_DIR:-$repo/target}/release/ue2emu

rundir=$(mktemp -d "${TMPDIR:-/tmp}/ue2-s44.XXXXXX")
cd "$rundir"
echo "run directory: $rundir"

fail() {
    echo "FAIL $1: $2"
    tail -n 30 "$1.log" 2>/dev/null | tr -d '\000' || true
    echo "kept: $rundir"
    exit 1
}

# setup CORE: in CORE/ the core's profile (without the MultiCore round's [round] section), its firmware and its stick (the
# .cor at the hand-over's path, the ROM stand-ins in its core folder); sets ident, the identity its application prints.
setup() {
    local core=$1 facts prof hold start stick_cor rom_dir
    facts=$(python3 -I "$mc/tools/ue2emu_core.py" direct "$core" "$kit/$core.cor") || fail "$core" "no facts of the core"
    eval "$facts"
    mkdir -p "$core/stick/$rom_dir"
    awk '/^\[/ { skip = ($0 ~ /^\[round\]/) } !skip' "$prof" >"$core/profile.toml"
    cp "$kit/$core.cor" "$core/stick/$stick_cor"
    python3 -I "$mc/tools/ue2emu_core.py" roms "$core" "$core/stick/$rom_dir" >/dev/null || fail "$core" "no ROM stand-ins"
    python3 -I "$mc/tools/ue2emu_core.py" firmware "$kit/$core.cor" "$kit/$core.elf" "$core/app.elf" >/dev/null ||
        fail "$core" "$core.elf is not the link of the .cor's application"
}

# run NAME CORE SCRIPT-LINES ARGS...: CORE's application headless at full speed on a fresh flash, the script from the lines;
# console and errors in NAME.log.
run() {
    local name=$1 core=$2 lines=$3
    shift 3
    printf '%s\nquit\n' "$lines" >"$name.ctl"
    nice -n 15 "$bin" run --board c64u --trx-io=on --c64 none --firmware "$core/app.elf" --roms "$roms" \
        --flash "$name-flash.bin" --usb-dir "$core/stick" --usb-dir-work "$name-usbwork" --headless --speed max \
        --script "$name.ctl" --max-seconds 240 "$@" >"$name.log" 2>&1
}

# png_size FILE: "W H" of a PNG (its IHDR).
png_size() {
    python3 -I -c 'import struct,sys; b=open(sys.argv[1],"rb").read(24); print(*struct.unpack(">II", b[16:24]))' "$1"
}

q() { local s="${1//\\/\\\\}"; printf '"%s"' "${s//\"/\\\"}"; }

setup amiga1200
a1200_ident=$ident
setup amiga
a500_ident=$ident
echo "A1200: $a1200_ident; A500: $a500_ident"

for video in ntsc60:480p pal50:576p pal50:720p pal50:1080p; do
    name=a1200-${video#*:}
    run "$name" amiga1200 "expect-console \"[core] board: multicore (ICAP 0x7A, hand-over valid)\" 60000
expect-console $(q "phase core identified: [core] $a1200_ident,") 60000
wait 3000
png $name.png" --core amiga1200/profile.toml --handover "video=$video" || fail "$name" "exit code $?"
    grep -aqF 'handover: 0x03eff000: core "Amiga 1200 (AGA, 68020)", id "amiga1200"' "$name.log" || fail "$name" "no hand-over line"
    ! grep -aq "no pixel layer" "$name.log" || fail "$name" "the menu has no pixel layer"
    [[ -s $name.png ]] || fail "$name" "no png"
    echo "PASS $name (png $(png_size "$name.png"))"
done

run a500 amiga "expect-console $(q "phase core identified: [core] $a500_ident,") 60000" --core amiga/profile.toml ||
    fail a500 "exit code $?"
echo "PASS a500"

if run control amiga1200 "expect-console $(q "phase core identified: [core] $a500_ident,") 60000" --core amiga1200/profile.toml; then
    fail control "the A1200 run passed as the A500"
fi
echo "PASS control (fails as it must)"

printf 'id = "AMIG"\nboard = "monolith"\n' >mono.toml
run none amiga1200 'expect-console "[core] board: monolith (ICAP absent, no hand-over)" 60000' --core mono.toml ||
    fail none "exit code $?"
echo "PASS none"

cd /
rm -rf "$rundir"
echo "all S44 core smoke tests passed"
