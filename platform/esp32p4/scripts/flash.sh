#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: ESPFLASH_PORT=PORT $0 APPLICATION.elf" >&2
    exit 2
fi

elf=$1
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
project_dir=$(dirname -- "$script_dir")
profile_dir=$(dirname -- "$elf")
bootloader=$profile_dir/bootloader.bin
partition_table=$profile_dir/partition-table.bin
python=${ESP_IDF_PYTHON:-$project_dir/.embuild/espressif/python_env/idf6.1_py3.13_env/bin/python3}
port=${ESPFLASH_PORT:-${ESPPORT:-}}

if [ -z "$port" ]; then
    echo "set ESPFLASH_PORT (or ESPPORT) to the board's UART bridge" >&2
    exit 2
fi

for path in "$elf" "$bootloader" "$partition_table" "$python"; do
    if [ ! -f "$path" ]; then
        echo "required flash input is missing: $path" >&2
        exit 2
    fi
done

work=$(mktemp -d "${TMPDIR:-/tmp}/dvd-p4-flash.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
application=$work/application.bin

# espflash 4.5.0 currently emits a 0.00-1.99 app revision range for this
# ESP32-P4 ELF. Generate the app image with the ESP-IDF-pinned esptool so the
# header retains the project's rev-3.1 target range. Flash the bootloader and
# partition table produced by the same ESP-IDF build rather than espflash's
# generic bundled copies.
"$python" -m esptool --chip esp32p4 elf2image \
    --flash_mode dio --flash_freq 80m --flash_size 16MB \
    --min-rev-full 301 --max-rev-full 399 \
    --output "$application" "$elf"

set -- $(od -An -t u1 -j 15 -N 4 "$application")
if [ "$#" -ne 4 ] || [ "$1" -ne 45 ] || [ "$2" -ne 1 ] \
    || [ "$3" -ne 143 ] || [ "$4" -ne 1 ]; then
    echo "generated app does not advertise revision range 3.01-3.99" >&2
    exit 1
fi

"$python" "$script_dir/check_flash_size.py" "$partition_table" "$application"

"$python" -m esptool --chip esp32p4 --port "$port" \
    --before default_reset --after hard_reset write_flash \
    --flash_mode dio --flash_freq 80m --flash_size 16MB \
    0x2000 "$bootloader" \
    0x8000 "$partition_table" \
    0x10000 "$application"
