#!/usr/bin/env bash
set -euo pipefail

# Cross-compile rime-voice for x86_64-pc-windows-msvc from WSL2 using rust-lld
# plus the installed Visual Studio MSVC & Windows SDK libraries on C:.
# Usage: ./scripts/build-win.sh [--release]

PROFILE_FLAG=""
PROFILE_DIR="debug"
if [[ "${1:-}" == "--release" ]]; then
    PROFILE_FLAG="--release"
    PROFILE_DIR="release"
fi

SYSROOT="$(rustc --print sysroot)"
LLD_LINK="$(find "$SYSROOT" -name 'lld-link' -type f | sort | head -n 1 || true)"
if [[ -z "$LLD_LINK" ]]; then
    echo "error: lld-link not found inside rustc sysroot ($SYSROOT)" >&2
    exit 1
fi

MSVC_LIB="$({
    find '/mnt/c/Program Files/Microsoft Visual Studio' -path '*/VC/Tools/MSVC/*/lib/x64' -type d 2>/dev/null || true
    find '/mnt/c/Program Files (x86)/Microsoft Visual Studio' -path '*/VC/Tools/MSVC/*/lib/x64' -type d 2>/dev/null || true
} | sort -V | tail -n 1 || true)"

SDK_ROOT="$({
    find '/mnt/c/Program Files (x86)/Windows Kits/10/Lib' -maxdepth 1 -mindepth 1 -type d 2>/dev/null || true
} | sort -V | tail -n 1 || true)"

if [[ -z "$MSVC_LIB" || -z "$SDK_ROOT" ]]; then
    echo "error: Visual Studio MSVC or Windows 10/11 SDK libs not found on /mnt/c" >&2
    exit 1
fi

SDK_UM="$SDK_ROOT/um/x64"
SDK_UCRT="$SDK_ROOT/ucrt/x64"

echo "Using lld-link : $LLD_LINK"
echo "Using MSVC lib : $MSVC_LIB"
echo "Using SDK um   : $SDK_UM"
echo "Using SDK ucrt : $SDK_UCRT"

# sherpa-onnx Windows prebuilt static libs use /MT (static CRT).
# Use CARGO_ENCODED_RUSTFLAGS (0x1f-separated) so spaces in "Program Files" survive intact.
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER="$LLD_LINK"
unset RUSTFLAGS
SEP=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="-C${SEP}linker-flavor=msvc${SEP}-C${SEP}target-feature=+crt-static${SEP}-L${SEP}native=${MSVC_LIB}${SEP}-L${SEP}native=${SDK_UM}${SEP}-L${SEP}native=${SDK_UCRT}${SEP}-C${SEP}link-arg=/DEFAULTLIB:libcmt.lib${SEP}-C${SEP}link-arg=/NODEFAULTLIB:msvcrt.lib"

cargo build --target x86_64-pc-windows-msvc ${PROFILE_FLAG}
echo "Built: target/x86_64-pc-windows-msvc/${PROFILE_DIR}/rime-voice.exe"
