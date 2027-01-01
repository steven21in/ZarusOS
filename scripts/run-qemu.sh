#!/usr/bin/env bash
# Build the kernel and boot it in QEMU with UEFI firmware (OVMF).
# Usage: scripts/run-qemu.sh [--headless] [extra cargo args, e.g. --features crash-demo]
set -euo pipefail
cd "$(dirname "$0")/.."

HEADLESS=0
if [[ "${1:-}" == "--headless" ]]; then HEADLESS=1; shift; fi

cargo build --release "$@"

# QEMU serves this folder as a FAT disk, laid out like a USB stick.
mkdir -p esp/EFI/BOOT
cp target/x86_64-unknown-uefi/release/kernel.efi esp/EFI/BOOT/BOOTX64.EFI
# The system files (firmware, test apps, our DLLs) beside it, as on the stick.
python3 tools/zarus.py sysfiles esp/ZARUS >/dev/null || echo "run-qemu: system files not copied"

OVMF_CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
OVMF_VARS_TEMPLATE=${OVMF_VARS:-/usr/share/OVMF/OVMF_VARS_4M.fd}
cp "$OVMF_VARS_TEMPLATE" target/ovmf_vars.fd

ARGS=(
  -machine q35 -m 2G -smp 4
  -drive if=pflash,format=raw,readonly=on,file="$OVMF_CODE"
  -drive if=pflash,format=raw,file=target/ovmf_vars.fd
  -drive format=raw,file=fat:rw:esp
  -device qemu-xhci,id=xhci -device usb-kbd,bus=xhci.0,usb_version=${USB_KBD_VERSION:-2}
  -serial stdio -no-reboot
)
if [[ $HEADLESS == 1 ]]; then
  ARGS+=(-display none -monitor unix:target/qemu-monitor.sock,server,nowait)
fi
# Extra QEMU options, e.g. QEMU_EXTRA="-device usb-mouse,bus=xhci.0"
exec qemu-system-x86_64 "${ARGS[@]}" ${QEMU_EXTRA:-}
