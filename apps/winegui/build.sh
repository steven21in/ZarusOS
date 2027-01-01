#!/bin/bash
# Build Wine 9.0's win32u as a Zarus OS user-mode DLL: apps/winegui/win32u.dll.
# Run fetch.sh first. Needs x86_64-w64-mingw32-gcc (apt gcc-mingw-w64-x86-64).
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
W=$HERE/../../target/winesrc/wine-9.0
OUT=$HERE/../../target/winegui
# (Re)fetch when the source is missing or a patch is newer than the patched copy.
if [ ! -f "$W/.patched" ] || [ -n "$(find "$HERE/patches" -newer "$W/.patched" -name '*.patch')" ]; then
    "$HERE/fetch.sh"
    rm -rf "$OUT"
fi
mkdir -p "$OUT"
CC=x86_64-w64-mingw32-gcc
# FreeType, as a static library with only the font formats Windows programs use.
FT=$HERE/../../target/winesrc/freetype-2.13.2
mkdir -p "$OUT/ft"
FTFLAGS="-O2 -w -DFT2_BUILD_LIBRARY -DFT_CONFIG_MODULES_H=\"$HERE/ft/ftmodule.h\" -DFT_CONFIG_STANDARD_LIBRARY_H=\"$HERE/ft/ftstdlib.h\" -I$FT/include"
ftobjs=()
find "$OUT/ft" -name '*.o' ! -newer "$HERE/ft/ftstdlib.h" -delete
for f in base/ftinit base/ftdebug base/ftbase base/ftbbox base/ftbitmap base/ftfstype \
         base/ftgasp base/ftglyph base/ftlcdfil base/ftmm base/ftpatent base/ftsynth base/fttype1 \
         base/ftwinfnt autofit/autofit truetype/truetype cff/cff winfonts/winfnt psnames/psnames \
         sfnt/sfnt smooth/smooth raster/raster pshinter/pshinter; do
    o="$OUT/ft/${f//\//_}.o"
    [ -f "$o" ] || $CC -c $FTFLAGS "$FT/src/$f.c" -o "$o"
    ftobjs+=("$o")
done
# Our system layer: whole font files read at once (ft/ftsystem.c).
o="$OUT/ft/lz_ftsystem.o"
$CC -c $FTFLAGS -I$FT/src "$HERE/ft/ftsystem.c" -o "$o"
ftobjs+=("$o")
rm -f "$OUT/libfreetype.a"
x86_64-w64-mingw32-ar rcs "$OUT/libfreetype.a" "${ftobjs[@]}"
FLAGS="-O2 -w -I$HERE/inc -I$W/dlls/win32u -I$W/include -D__WINESRC__ -DWINE_UNIX_LIB -D_WIN32U_
       -D_WIN32_WINNT=0x0a00 -fno-builtin -fno-strict-aliasing -fno-omit-frame-pointer"
# Wine's sources (main.c and syscall.c are Wine's system-call plumbing; OpenGL and
# Vulkan come later).
SKIP=" main syscall vulkan opengl "
objs=()
for f in "$W"/dlls/win32u/*.c "$W"/dlls/win32u/dibdrv/*.c "$HERE"/glue/*.c; do
    b=$(basename "$f" .c)
    case "$f" in */dibdrv/*) o="$OUT/dib_$b.o" ;; */glue/*) o="$OUT/glue_$b.o" ;; *) o="$OUT/$b.o" ;; esac
    [[ "$SKIP" == *" $b "* && "$f" != */glue/* ]] && continue
    # (.patched: a fresh extract keeps the tarball's old times, so -nt alone misses it)
    if [ ! -f "$o" ] || [ "$f" -nt "$o" ] || [ "$W/.patched" -nt "$o" ]; then
        case "$b" in
            freetype|ftlink) $CC -c $FLAGS -I"$HERE/ftinc" -I"$FT/include" -DHAVE_FREETYPE -DHAVE_FT2BUILD_H \
                                 -DHAVE_FT_TRUETYPEENGINETYPE -DSONAME_LIBFREETYPE='"libfreetype"' "$f" -o "$o" ;;
            *) $CC -c $FLAGS "$f" -o "$o" ;;
        esac
    fi
    objs+=("$o")
done
# dwrite.dll's Linux half (FreeType glyphs for DirectWrite), reached through glue.c's
# lz_unix_half: its function table gets its own name.
o="$OUT/dwrite_freetype.o"
if [ ! -f "$o" ] || [ "$W/dlls/dwrite/freetype.c" -nt "$o" ]; then
    mkdir -p "$OUT/dwrite"   # (beside our dwinc headers, not Wine's dwrite_private.h)
    cp "$W/dlls/dwrite/freetype.c" "$W/dlls/dwrite/unixlib.h" "$HERE/dwinc/"*.h "$OUT/dwrite/"
    $CC -c $FLAGS -I"$OUT/dwrite" -I"$HERE/ftinc" -I"$FT/include" -DHAVE_FREETYPE -DHAVE_FT2BUILD_H \
        -DSONAME_LIBFREETYPE='"libfreetype"' -D__wine_unix_call_funcs=dwrite_unix_funcs \
        -D__wine_unix_call_wow64_funcs=dwrite_unix_wow64_funcs "$OUT/dwrite/freetype.c" -o "$o"
fi
objs+=("$o")
# The window-server part: Wine's server code plus server/server_rt.c. Its names clash
# with win32u's own, so each of them gets "srv_" in front, except the three we call.
# (Not `ld -r` into one object: that spoils the functions' unwind records, and an
# exception with such a function on the stack then never ends.)
SRVFLAGS="-O2 -w -I$HERE/srvinc -I$W/server -I$W/include -D__WINESRC__ -D_WIN32_WINNT=0x0a00
          -fno-builtin -fno-strict-aliasing"
SRV="window queue class hook winstation atom user clipboard region object"
srv=()
for b in $SRV; do
    o="$OUT/srv_$b.o"
    [ ! -f "$o" ] || [ "$W/server/$b.c" -nt "$o" ] && $CC -c $SRVFLAGS "$W/server/$b.c" -o "$o"
    srv+=("$o")
done
python3 "$HERE/server/mkhandlers.py" "$W/include/wine/server_protocol.h" "$OUT/srv_handlers.c" \
    $(for b in $SRV; do echo "$W/server/$b.c"; done)
$CC -c $SRVFLAGS "$OUT/srv_handlers.c" -o "$OUT/srv_handlers.o"
$CC -c $SRVFLAGS "$HERE/server/server_rt.c" -o "$OUT/srv_rt.o"
srv+=("$OUT/srv_handlers.o" "$OUT/srv_rt.o")
x86_64-w64-mingw32-nm -g --defined-only "${srv[@]}" | awk 'NF == 3 { print $3 }' | sort -u |
    grep -vxE "wine_server_call|lz_trace|lz_trace_on" | awk '{ print $1, "srv_" $1 }' > "$OUT/srv_names.txt"
mkdir -p "$OUT/srv"
for o in "${srv[@]}"; do
    x86_64-w64-mingw32-objcopy --redefine-syms="$OUT/srv_names.txt" "$o" "$OUT/srv/$(basename "$o")"
    objs+=("$OUT/srv/$(basename "$o")")
done
# Exports: every win32u system call of 64-bit Windows, plus two helpers.
{
    echo "LIBRARY win32u.dll"; echo "EXPORTS"
    grep -o 'SYSCALL_ENTRY( 0x[0-9a-f]*, [A-Za-z_0-9]*' "$W/dlls/win32u/win32syscalls.h" | awk '{print $3}' | sort -u
    echo "__wine_send_input"; echo "__wine_set_user_driver"
} > "$OUT/win32u.def"
x86_64-w64-mingw32-dlltool -d "$HERE/glue/ntdll_extra.def" -l "$OUT/libntdll_extra.a"
$CC -shared -o "$OUT/win32u.dll" "$OUT/win32u.def" "${objs[@]}" -L"$OUT" -lfreetype -lntdll_extra -lntdll -lkernel32 \
    -static-libgcc -Wl,-Bstatic -lwinpthread -Wl,-Bdynamic -lmsvcrt -Wl,--image-base,0x6fff00000000 -s
# The same with symbols, for finding where a crash was (target/winegui only).
$CC -shared -o "$OUT/win32u_syms.dll" "$OUT/win32u.def" "${objs[@]}" -L"$OUT" -lfreetype -lntdll_extra -lntdll -lkernel32 \
    -static-libgcc -Wl,-Bstatic -lwinpthread -Wl,-Bdynamic -lmsvcrt -Wl,--image-base,0x6fff00000000
# Only ntdll, kernel32 and msvcrt: another DLL (user32 came in once, by an undeclared
# SetRect) would load into 32-bit programs' 64-bit side and crash them at start.
if x86_64-w64-mingw32-objdump -p "$OUT/win32u.dll" | grep "DLL Name" | grep -viqE "ntdll|kernel32|msvcrt"; then
    echo "win32u.dll imports another DLL:"; x86_64-w64-mingw32-objdump -p "$OUT/win32u.dll" | grep "DLL Name"; exit 1
fi
# Every function's unwind record must be readable, or an exception never ends.
python3 "$HERE/unwindcheck.py" "$OUT/win32u.dll"
cp "$OUT/win32u.dll" "$HERE/win32u.dll"
ls -la "$HERE/win32u.dll"
