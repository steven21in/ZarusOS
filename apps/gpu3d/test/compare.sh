#!/bin/bash
# Do the Windows and the Linux build of the driver give the chip the same work?
# Runs vktest with both on the no-hardware stand-in (shim/stub.c) and compares every
# word they would hand to the chip. The Linux build is the one people use every day, so
# "same" means the Windows build's shaders and commands are right. Needs build.sh to have
# run, and wine (Ubuntu: wine64). DRIVER=... tries another vulkan-1.dll.
set -e
HERE=$(cd "$(dirname "$0")/.." && pwd)
OUT=$(cd "${GPU3D_OUT:-$HERE/../../target/gpu3d}" && pwd)
S=$OUT/mesa
T=$OUT/test
mkdir -p "$T/win"
ninja -C "$OUT/native" src/intel/vulkan/libvulkan_intel.so > "$OUT/native2.log" || { tail -20 "$OUT/native2.log"; exit 1; }
cc -O2 -I"$S/include" "$HERE/test/vktest.c" -o "$T/vktest" -ldl
cc -O2 -shared -fPIC -w $(pkg-config --cflags libdrm) -I"$S/include" -I"$HERE/shim" \
    "$HERE/test/preload.c" "$HERE/shim/stub.c" -o "$T/preload.so" -ldl
cp "${DRIVER:-$OUT/vulkan-1.dll}" "$T/win/vulkan-1.dll"
cp "$OUT/vktest.exe" "$T/win/"
cd "$T/win"
WINE=$(command -v wine64 || echo /usr/lib/wine/wine64)
for what in compute draw; do
    # Twice for Linux: what differs between two runs of the same build is chance.
    for n in 1 2; do
        env LZ_GPU=stub LD_LIBRARY_PATH="$OUT/native/src/intel/vulkan" LD_PRELOAD="$T/preload.so" MESA_SHADER_CACHE_DISABLE=1 \
            LZ_GPU_DUMP="$T/$what.linux$n" LZ_GPU_DUMP_ALL=1 "$T/vktest" $what > "$T/$what.linux.out"
    done
    # (A clean environment: with this one, Wine 9 can stop at "free(): invalid pointer".)
    env -i HOME="$HOME" PATH=/usr/bin:/bin WINEPREFIX="$T/prefix" WINEDEBUG=-all WINEDLLOVERRIDES="vulkan-1=n" LZ_GPU=stub \
        LZ_GPU_DUMP="Z:$T/$what.windows" LZ_GPU_DUMP_ALL=1 timeout 300 "$WINE" vktest.exe $what > "$T/$what.windows.out" ||
        { cat "$T/$what.windows.out"; echo "$what: the Windows build failed"; exit 1; }
    python3 "$HERE/test/compare.py" "$what" "$T/$what.linux1" "$T/$what.linux2" "$T/$what.windows"
done
