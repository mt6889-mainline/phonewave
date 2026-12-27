#!/usr/bin/env bash
# rustc supplies GNU linker arguments for the aarch64-unknown-linux-gnu target.
set -eu
lib=$CPH_SYSROOT/usr/lib
exec "$ROOT/clang/bin/clang" --target=aarch64-linux-gnu -fuse-ld=lld -nostdlib --sysroot="$CPH_SYSROOT" -Wl,--dynamic-linker=/lib/ld-linux-aarch64.so.1 \
    "$lib/Scrt1.o" "$lib/crti.o" -L"$lib" "$@" "$lib/crtn.o"
