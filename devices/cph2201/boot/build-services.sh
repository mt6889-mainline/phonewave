#!/usr/bin/env bash
# Build the AT and camera services alongside the kernel for the December rootfs.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
work=$1
sysroot=$work/sysroot
lib=$sysroot/usr/lib
pkg=.work/denial/pkgs/libgcc-16.1.1+r12+g301eb08fa2c5-1-aarch64.pkg.tar.xz
echo "0f98bdf94a6e2f6758b9ffe98cbc9391a109326ed23bd264cabe0a81a04d7ae4  $pkg" | sha256sum -c -
bsdtar -xf "$pkg" -C "$sysroot" usr/lib/libgcc_s.so.1
ln -s libgcc_s.so.1 "$lib/libgcc_s.so"
export CPH_SYSROOT=$sysroot
export CARGO_HOME="$ROOT/.work/md/cargo" CARGO_TARGET_DIR="$ROOT/.work/md/target"
export CARGO_BUILD_JOBS=${JOBS:-7} CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_OPT_LEVEL=1
export CC_aarch64_unknown_linux_gnu="$ROOT/clang/bin/clang"
export AR_aarch64_unknown_linux_gnu="$ROOT/clang/bin/llvm-ar"
export CFLAGS_aarch64_unknown_linux_gnu="--target=aarch64-linux-gnu --sysroot=$sysroot -isystem $RENO_BUILD/usr/include"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$here/link-aarch64.sh"
if [[ -d $ROOT/.work/md/rust/lib/rustlib/aarch64-unknown-linux-gnu ]]; then
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--sysroot=$ROOT/.work/md/rust"
fi
cargo build --locked --manifest-path "$here/../../../services/modem/dmail/Cargo.toml" \
    --release --target aarch64-unknown-linux-gnu --bin dmail
install -m755 "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/dmail" "$work/device/libexec/dmail"

CARGO_PROFILE_RELEASE_OPT_LEVEL=3 cargo build --locked \
    --manifest-path "$here/../../../services/camera/braun/Cargo.toml" \
    --release --target aarch64-unknown-linux-gnu --bin braun --bin braunctl
for bin in braun braunctl; do
    install -m755 "$CARGO_TARGET_DIR/aarch64-unknown-linux-gnu/release/$bin" "$work/device/libexec/$bin"
done
