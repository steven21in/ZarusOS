#!/bin/sh
# dlltest: a program with its own DLLs. Copy dlltest.exe, helper.dll and late.dll into one
# folder on the stick and run `win FOLDER\dlltest.exe` (expects "dlltest: all correct").
set -e
cd "$(dirname "$0")"
CC=x86_64-w64-mingw32-gcc
$CC -O2 -shared -o helper.dll helper.c -Wl,--out-implib,libhelper.a
$CC -O2 -shared -o late.dll late.c
$CC -O2 -o dlltest.exe dlltest.c -L. -lhelper
