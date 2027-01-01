#!/bin/bash
# Fetch Wine 9.0's source (Ubuntu's orig tarball, SHA-256 pinned) into target/winesrc
# and generate include/wine/server_protocol.h. Needs curl, xz, perl.
set -e
cd "$(dirname "$0")/../.."
ROOT=$PWD
URL=http://archive.ubuntu.com/ubuntu/pool/universe/w/wine/wine_9.0~repack.orig.tar.xz
SHA=b956a23e00a5083f46c5c5ce0fbb3428460548a55ec1414cc20c6c21c7c8d0a7
mkdir -p target/winesrc
cd target/winesrc
if [ ! -f wine.tar.xz ] || [ "$(sha256sum wine.tar.xz | cut -d' ' -f1)" != "$SHA" ]; then
    curl -sfL -o wine.tar.xz.part "$URL"
    [ "$(sha256sum wine.tar.xz.part | cut -d' ' -f1)" = "$SHA" ] || { echo "SHA-256 mismatch"; exit 1; }
    mv wine.tar.xz.part wine.tar.xz
fi
rm -rf wine-9.0
tar xJf wine.tar.xz wine-9.0/dlls/win32u wine-9.0/dlls/dwrite wine-9.0/include wine-9.0/server wine-9.0/tools/make_requests \
    wine-9.0/COPYING.LIB wine-9.0/LICENSE wine-9.0/AUTHORS
(cd wine-9.0 && perl tools/make_requests >/dev/null)
# Our changes to Wine's files (LGPL: they are published here, in apps/winegui/patches).
for p in "$ROOT"/apps/winegui/patches/*.patch; do
    [ -f "$p" ] && patch -s -p1 -d wine-9.0 < "$p"
done
# FreeType 2.13.2 (Ubuntu's orig tarball, FreeType License), linked into win32u.dll.
FTURL=http://archive.ubuntu.com/ubuntu/pool/main/f/freetype/freetype_2.13.2+dfsg.orig.tar.xz
FTSHA=48c78a4194adfcd15a4d089f3206dab8454c311f5577f3ef7eaef95f777f86e6
if [ ! -f freetype.tar.xz ] || [ "$(sha256sum freetype.tar.xz | cut -d' ' -f1)" != "$FTSHA" ]; then
    curl -sfL -o freetype.tar.xz.part "$FTURL"
    [ "$(sha256sum freetype.tar.xz.part | cut -d' ' -f1)" = "$FTSHA" ] || { echo "SHA-256 mismatch (FreeType)"; exit 1; }
    mv freetype.tar.xz.part freetype.tar.xz
fi
rm -rf freetype-2.13.2
tar xJf freetype.tar.xz
touch wine-9.0/.patched
echo "Wine 9.0 source in target/winesrc/wine-9.0"
