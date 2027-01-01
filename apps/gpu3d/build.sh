#!/bin/bash
# Build Mesa's Intel Vulkan driver as a Windows DLL for Zarus OS:
#   apps/gpu3d/bin/vulkan-1.dll.xz and vktest.exe (tools/zarus.py puts them in \ZARUS\GPU).
# About 10 minutes on 4 processors. After a change in shim/ or compat/ just run it again.
#
# Ubuntu 24.04 packages: mingw-w64 bison flex glslang-tools python3-mako python3-yaml
#   libclc-18-dev libllvmspirvlib-18-dev libclang-18-dev libclang-cpp18-dev llvm-18-dev
#   spirv-tools libdrm-dev ninja-build pkg-config, and `pip install meson==1.9.1`.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${GPU3D_OUT:-$HERE/../../target/gpu3d}
[ -f "$OUT/mesa/meson.build" ] || "$HERE/fetch.sh"
OUT=$(cd "$OUT" && pwd)
S=$OUT/mesa
mkdir -p "$S/lzdrm-inc" "$S/lzdrm-shim" "$HERE/bin"
cp -rup "$HERE/compat/." "$S/lzdrm-inc/"
cp -rup "$HERE/shim/." "$S/lzdrm-shim/"
OFF="-Dgallium-drivers= -Dvulkan-drivers=intel -Dopengl=false -Dglx=disabled -Degl=disabled -Dgbm=disabled
     -Dvideo-codecs= -Dbuildtype=release -Dbuild-tests=false --wrap-mode=nodownload"

# 1. For this computer: the two programs that turn the driver's own shaders into code
#    (they need LLVM). test/compare.sh builds the rest of this one.
[ -f "$OUT/native/build.ninja" ] || (cd "$S" && meson setup "$OUT/native" $OFF -Dplatforms= -Dgallium-va=disabled \
    -Dllvm=enabled -Dmesa-clc=enabled > "$OUT/native.log") || { tail -20 "$OUT/native.log"; exit 1; }
ninja -C "$OUT/native" src/compiler/clc/mesa_clc src/compiler/spirv/vtn_bindgen2 >> "$OUT/native.log" ||
    { tail -20 "$OUT/native.log"; exit 1; }
export PATH=$OUT/native/src/compiler/clc:$OUT/native/src/compiler/spirv:$PATH

# 2. For Windows. -mno-ms-bitfields: Mesa's compiler counts on GCC's own bit-field layout.
cat > "$OUT/cross.ini" <<INI
[binaries]
c = 'x86_64-w64-mingw32-gcc-posix'
cpp = 'x86_64-w64-mingw32-g++-posix'
ar = 'x86_64-w64-mingw32-gcc-ar-posix'
strip = 'x86_64-w64-mingw32-strip'
windres = 'x86_64-w64-mingw32-windres'
pkg-config = 'pkg-config'
[host_machine]
system = 'windows'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
INI
C="-include lz_posix.h -I$S/lzdrm-inc -D_FILE_OFFSET_BITS=64 -mno-ms-bitfields -ffunction-sections -fdata-sections -ffile-prefix-map=$OUT=."
L="-static -s -Wl,--gc-sections,--no-insert-timestamp"
export PKG_CONFIG_LIBDIR=/nonexistent # this computer's libraries aren't for Windows
[ -f "$OUT/win/build.ninja" ] || (cd "$S" && meson setup "$OUT/win" --cross-file "$OUT/cross.ini" $OFF \
    -Dplatforms=windows -Dllvm=disabled -Dmesa-clc=system -Dzlib=disabled -Dzstd=disabled -Dshader-cache=disabled \
    -Dxmlconfig=disabled -Dwerror=false -Dintel-rt=disabled -Dintel-elk=false -Db_ndebug=true -Dcpp_rtti=false \
    -Dc_args="$C" -Dcpp_args="$C" -Dc_link_args="$L" -Dcpp_link_args="$L" > "$OUT/win.log") || { tail -20 "$OUT/win.log"; exit 1; }
ninja -C "$OUT/win" src/intel/vulkan/vulkan_intel.dll >> "$OUT/win.log" ||
    { grep -E "error|undefined ref" "$OUT/win.log" | tail -20; exit 1; }
cp "$OUT/win/src/intel/vulkan/vulkan_intel.dll" "$OUT/vulkan-1.dll"
x86_64-w64-mingw32-gcc-posix -O2 -Wall -s -static -Wl,--no-insert-timestamp -I"$S/include" \
    "$HERE/test/vktest.c" -o "$OUT/vktest.exe" -luser32

# 3. Nothing but Windows's own DLLs, and nothing about this computer's folders.
if x86_64-w64-mingw32-objdump -p "$OUT/vulkan-1.dll" | grep "DLL Name" |
    grep -viqE "kernel32|user32|gdi32|msvcrt|api-ms-win-core-synch-l1-2-0"; then
    echo "vulkan-1.dll imports another DLL:"; x86_64-w64-mingw32-objdump -p "$OUT/vulkan-1.dll" | grep "DLL Name"; exit 1
fi
if grep -qaF "$OUT" "$OUT/vulkan-1.dll"; then echo "vulkan-1.dll names $OUT"; exit 1; fi
xz -9e -T1 --check=crc32 -c "$OUT/vulkan-1.dll" > "$HERE/bin/vulkan-1.dll.xz"
cp "$OUT/vktest.exe" "$HERE/bin/"
ls -la "$OUT/vulkan-1.dll" "$HERE/bin"
