#!/bin/sh
# Builds gputest.exe with clang for the MSVC ABI: apt install clang lld llvm.
cd "$(dirname "$0")"
for d in ntdll kernel32 msvcrt; do llvm-dlltool -m i386:x86-64 -d $d.def -l $d.lib || exit 1; done
clang --target=x86_64-pc-windows-msvc -O1 -fms-extensions -Wno-ignored-attributes -c gputest.c -o gputest.obj &&
lld-link /nodefaultlib /entry:mainCRTStartup /subsystem:console gputest.obj ntdll.lib kernel32.lib msvcrt.lib /out:gputest.exe &&
cp gputest.exe ../bin/gputest.exe
