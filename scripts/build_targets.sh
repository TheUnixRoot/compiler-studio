#!/usr/bin/env bash
# Compila los ejecutables distribuibles en dist/: Linux y, si hay toolchain, Windows.
set -euo pipefail
cd "$(dirname "$0")/.."

LINUX=x86_64-unknown-linux-gnu
WINDOWS=x86_64-pc-windows-gnu
mkdir -p dist

echo "==> Linux ($LINUX)"
cargo build --release --locked --target "$LINUX" -p compiler-server
cp "target/$LINUX/release/compiler-studio" dist/compiler-studio-linux-x86_64

echo "==> Windows ($WINDOWS)"
libdir="$(rustc --print target-libdir --target "$WINDOWS" 2>/dev/null || true)"
if [[ ! -d "$libdir" ]]; then
    echo "    Omitido: falta el target de Rust. Instálalo con: rustup target add $WINDOWS"
elif ! command -v x86_64-w64-mingw32-gcc >/dev/null; then
    echo "    Omitido: falta el enlazador mingw-w64. En Debian/Ubuntu: apt install gcc-mingw-w64-x86-64"
else
    cargo build --release --locked --target "$WINDOWS" -p compiler-server
    cp "target/$WINDOWS/release/compiler-studio.exe" dist/compiler-studio-windows-x86_64.exe
fi

echo "==> Resultado"
ls -lh dist
