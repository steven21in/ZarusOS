#!/usr/bin/env bash
# Boot headless in QEMU, wait, save a screenshot of the display, then stop QEMU.
# Usage: scripts/qemu-screenshot.sh OUTPUT.png [seconds] [cargo args...]
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=$1; WAIT=${2:-6}; shift 2 || shift $#
rm -f target/qemu-monitor.sock
scripts/run-qemu.sh --headless "$@" > target/serial.log 2>&1 &
QEMU_PID=$!
sleep "$WAIT"
python3 - "$OUT" <<'PY'
import socket, sys, time
import os
s = socket.socket(socket.AF_UNIX); s.connect("target/qemu-monitor.sock")
# Optional: type on the emulated USB keyboard, e.g. SENDKEYS="h e l p ret"
for key in os.environ.get("SENDKEYS", "").split():
    s.sendall(f"sendkey {key}\n".encode()); time.sleep(0.15)
time.sleep(1)
s.sendall(f"screendump {sys.argv[1]} -f png\n".encode()); time.sleep(1.5)
s.sendall(b"quit\n"); time.sleep(0.5)
PY
wait $QEMU_PID 2>/dev/null || true
echo "--- serial output ---"; cat target/serial.log
