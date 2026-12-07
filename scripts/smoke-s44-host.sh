#!/usr/bin/env bash
# S44 S11: the MultiCore host app starts a .cor and takes it back (docs/specs/S44-multicore-cores.md §7). Stops at the
# first failure and exits non-zero.
#
#   scripts/smoke-s44-host.sh KIT
#
# KIT (not in this repo; TRX64U-MultiCore's host menu lane and core lanes deliver it): hostapp_emu.elf (the host app built
# with HOSTAPP_EMU_FLASH) and, for each core of the round, <core>.cor and <core>.elf (the ELF of the link of the application
# the .cor carries). Every <core>.cor of KIT is a round; at least one is needed.
# MULTICORE: a TRX64U-MultiCore checkout at the kit's commit (default: ../TRX64U-MultiCore beside this repo). Its
# tools/ue2emu_core.py gives what is the core's business: the profile for --core-dir, the core's kind (a DFX partial or a
# large core), the identity its application prints, the menu hotkey, the boot magic, the time the start takes, and the
# ROM stand-ins.
# ROMs come from $UE2_FIRMWARE (default firmware/1541ultimate). The flash starts erased with the C64 ROMs written
# (--c64-roms), as the host app finds it on a new board; each run gets its own copy.
#
# Runs:
#   <core>   F3 > USB0 > cores > <core>.cor > S: a DFX core's partial is found by its SHA-256, a large core starts by IPROG to
#            its flash file and the boot magic; its application identifies it; the menu hotkey (or the menu button), F8,
#            "Return to host menu": IPROG WBSTAR 0, the host app boots again and takes the menu marker
#   control  the first round without --core-dir: the run must halt (no profile for the core)

# shellcheck disable=SC2034,SC2154 # the core's facts are set by eval of tools/ue2emu_core.py
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
kit=${1:-}
mc=${MULTICORE:-$repo/../TRX64U-MultiCore}
roms=${UE2_FIRMWARE:-$repo/firmware/1541ultimate}/roms
usage() {
    echo "usage: $0 KIT (hostapp_emu.elf and <core>.cor with <core>.elf; MULTICORE=checkout; $roms, set UE2_FIRMWARE)" >&2
    echo "  $1" >&2
    exit 2
}
[[ -n $kit && -d $kit ]] || usage "no KIT directory"
[[ -f $kit/hostapp_emu.elf ]] || usage "no $kit/hostapp_emu.elf"
[[ -f $mc/tools/ue2emu_core.py ]] || usage "no TRX64U-MultiCore checkout at $mc (set MULTICORE)"
[[ -f $roms/chars.bin ]] || usage "no ROMs in $roms"
kit=$(cd "$kit" && pwd)
mc=$(cd "$mc" && pwd)
cores=()
for cor in "$kit"/*.cor; do
    [[ -f $cor ]] || continue
    core=$(basename "$cor" .cor)
    [[ -f $kit/$core.elf ]] || usage "no $kit/$core.elf for $core.cor"
    cores+=("$core")
done
((${#cores[@]})) || usage "no <core>.cor in $kit"

cargo build --release --locked --manifest-path "$repo/Cargo.toml" -p ue2emu
bin=${CARGO_TARGET_DIR:-$repo/target}/release/ue2emu

rundir=$(mktemp -d "${TMPDIR:-/tmp}/ue2-s44-host.XXXXXX")
cd "$rundir"
echo "run directory: $rundir"

fail() {
    echo "FAIL $1: $2"
    tr -d '\000' <"$1.log" 2>/dev/null | grep -a -E "icap|halted|\[core\]|returning|direct boot" | tail -n 20 || true
    echo "kept: $rundir"
    exit 1
}

# The flash the host app finds: erased, /flash formatted with the C64 ROMs (ci/emu_kit.sh of TRX64U-MultiCore).
printf 'quit\n' >flash.ctl
"$bin" run --board c64u --trx-io=on --firmware "$kit/hostapp_emu.elf" --roms "$roms" --c64-roms --flash flash.bin \
    --headless --speed max --script flash.ctl --max-seconds 60 >flash.log 2>&1 || fail flash "exit code $?"

# setup CORE: CORE/ with cors/ (the .cor for --cor-dir), profiles/ (the profile for --core-dir and the application's ELF it
# names) and stick/cores/ (the .cor and its core folder with the ROM stand-ins); sets kind, cname, ident, hold, magic and
# start_ms.
setup() {
    local core=$1 facts prof
    mkdir -p "$core/cors" "$core/profiles" "$core/stick/cores/$core/roms"
    cp "$kit/$core.cor" "$core/cors/"
    cp "$kit/$core.cor" "$core/stick/cores/"
    python3 -I "$mc/tools/ue2emu_core.py" profile "$core" "$kit/$core.cor" "$core/profiles" >/dev/null ||
        fail "$core" "no profile of the core"
    cp "$kit/$core.elf" "$core/profiles/coreapp.elf"
    python3 -I "$mc/tools/ue2emu_core.py" roms "$core" "$core/stick/cores/$core/roms" >/dev/null || fail "$core" "no ROM stand-ins"
    facts=$(python3 -I "$mc/tools/ue2emu_core.py" facts "$core" "$kit/$core.cor" "$core/profiles") ||
        fail "$core" "no facts of the round"
    eval "$facts"
}

# The host's file browser: past the countdown, F3, USB0, into cores (the list is .., <core>/, <core>.cor), the .cor, S.
nav() {
    printf 'wait 15000\nkey space\nwait 800\nkey f3\nwait 1500\nkey down\nwait 500\nkey down\nwait 500\nkey return\nwait 2000\n'
    printf 'key down\nwait 500\nkey return\nwait 2000\nkey down\nwait 500\nkey down\nwait 500\nkey s\nwait %s\n' "$start_ms"
}
# The menu hotkey's modifier with RESTORE (the menu button for a core without one), F8 System, one down to "Return to host
# menu".
back() {
    if [[ -n $hold ]]; then
        printf 'hold %s\nwait 300\nrestore\nwait 300\nrelease %s\n' "$hold" "$hold"
    else
        printf 'rocker up\n'
    fi
    printf 'wait 2000\npng %s-menu.png\nkey f8\nwait 1500\nkey down\nwait 300\nkey return\nwait 30000\npng %s-host.png\nquit\n' "$1" "$1"
}

# run NAME CORE ARGS...: the host app headless at full speed with CORE's directories, the script NAME.ctl.
run() {
    local name=$1 core=$2
    shift 2
    cp flash.bin "$name-flash.bin"
    nice -n 15 "$bin" run --board c64u --trx-io=on --icap --cor-dir "$core/cors" --firmware "$kit/hostapp_emu.elf" \
        --roms "$roms" --flash "$name-flash.bin" --usb-dir "$core/stick" --usb-dir-work "$name-usbwork" --headless \
        --speed max --script "$name.ctl" --max-seconds 380 "$@" >"$name.log" 2>&1
}

# has NAME TEXT: the log holds TEXT (the firmware's UART text comes in pieces and may sit in front of an emulator line).
has() { tr -d '\000' <"$1.log" | grep -aqF -- "$2"; }

for core in "${cores[@]}"; do
    setup "$core"
    { nav; back "$core"; } >"$core.ctl"
    run "$core" "$core" --core-dir "$core/profiles" || fail "$core" "exit code $?"
    if [[ $kind == dfx ]]; then
        has "$core" "icap: the partial of \"$cname\"" || fail "$core" "the partial was not found"
        how="partial found"
    else
        tr -d '\000' <"$core.log" | grep -a 'icap: IPROG WBSTAR 0x' | grep -aF "the large core \"$cname\"" |
            grep -aqF "boot magic: $magic" || fail "$core" "no IPROG into the large core"
        how="IPROG into the large core, boot magic $magic"
    fi
    has "$core" "phase core identified: [core] $ident, cor /USB0/cores/$core.cor" || fail "$core" "the application did not identify $ident"
    tr -d '\000' <"$core.log" | grep -aq 'icap: IPROG WBSTAR 0: the host bitstream, .* the menu marker set' ||
        fail "$core" "no IPROG back to the host"
    tr -d '\000' <"$core.log" | grep -aq 'direct boot: decision .*marker 1' || fail "$core" "the host did not take the menu marker"
    [[ -s $core-menu.png && -s $core-host.png ]] || fail "$core" "no png"
    echo "PASS $core: $how, $ident identified, back on the host with the menu marker"
    first=${first:-$core}
    first_cname=${first_cname:-$cname}
done

cp "$first.ctl" control.ctl
if run control "$first"; then
    fail control "the run without --core-dir did not halt"
fi
has control "halted: core \"$first_cname\": no --core-dir to find its profile in" || fail control "not halted for the missing profile"
echo "PASS control (halts as it must)"

cd /
rm -rf "$rundir"
echo "all S44 host smoke tests passed"
