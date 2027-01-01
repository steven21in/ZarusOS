#!/bin/bash
# Fetch Mesa 26.3.2's source (Ubuntu's orig tarball, SHA-256 pinned) into target/gpu3d/mesa
# and put our changes in: patches/, and copies of compat/ and shim/. Needs curl, xz, patch.
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${GPU3D_OUT:-$HERE/../../target/gpu3d}
URL=http://archive.ubuntu.com/ubuntu/pool/main/m/mesa/mesa_26.3.2.orig.tar.xz
SHA=a517285df253e605b5f5cb3ed600c2b2d44540e32ce46aa118d244bec89b103d
mkdir -p "$OUT"
cd "$OUT"
if [ ! -f mesa.tar.xz ] || [ "$(sha256sum mesa.tar.xz | cut -d' ' -f1)" != "$SHA" ]; then
    curl -sfL -o mesa.tar.xz.part "$URL"
    [ "$(sha256sum mesa.tar.xz.part | cut -d' ' -f1)" = "$SHA" ] || { echo "SHA-256 mismatch"; exit 1; }
    mv mesa.tar.xz.part mesa.tar.xz
fi
rm -rf mesa
mkdir mesa
tar xJf mesa.tar.xz -C mesa --strip-components=1
for p in "$HERE"/patches/*.patch; do patch -s -p1 -d mesa < "$p"; done
echo "Mesa 26.3.2 in $OUT/mesa"
