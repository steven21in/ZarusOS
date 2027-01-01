#!/bin/sh
# Builds sehtest.exe with clang for the MSVC ABI (no Visual Studio needed): apt install clang lld llvm.
cd "$(dirname "$0")"
llvm-dlltool -m i386:x86-64 -d kernel32.def -l kernel32.lib &&
llvm-dlltool -m i386:x86-64 -d msvcrt.def -l msvcrt.lib &&
clang --target=x86_64-pc-windows-msvc -O1 -fms-extensions -c sehtest.c -o sehtest.obj &&
lld-link /nodefaultlib /entry:mainCRTStartup /subsystem:console sehtest.obj kernel32.lib msvcrt.lib /out:sehtest.exe &&
cp sehtest.exe ../bin/sehtest.exe
