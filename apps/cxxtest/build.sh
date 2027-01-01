#!/bin/sh
# Builds cxxtest.exe with MinGW g++ (apt install g++-mingw-w64-x86-64), statically linked.
cd "$(dirname "$0")"
x86_64-w64-mingw32-g++ -O1 -static -o cxxtest.exe cxxtest.cpp && cp cxxtest.exe ../bin/cxxtest.exe
