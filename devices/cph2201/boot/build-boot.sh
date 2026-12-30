#!/usr/bin/env bash
# Package the CPH2201 kernel and the shared Denial Mobile install ramdisk.
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd -P)
export RENO_DISPLAY=phonewave
source "${RENO_TOOLS:-$here/../../../../reno5pro}/env.sh"
name=${1:?usage: build-boot.sh NAME INIT_BOOT}
init_boot=${2:?supply the release init_boot.img}
init_boot=$(realpath -- "$init_boot")
cd "$ROOT"
[[ $name =~ ^[a-zA-Z0-9_-]+$ && $# == 2 ]]
img="out/boot-$name.img"
[[ ! -e $img ]] || { echo "$img already exists" >&2; exit 1; }
# Verify the release before extracting its archive.
(cd "$(dirname "$init_boot")" && grep -E '^[0-9a-f]{64}  init_boot.img$' SHA256SUMS | sha256sum -c -)
[[ ${init_boot##*/} == init_boot.img ]]
for opt in CGROUPS NAMESPACES USB_CONFIGFS_ECM USB_CONFIGFS_ACM USB_CONFIGFS_F_FS \
           NETDEVICES MTK_CCCI OVERLAY_FS FUSE_FS SECURITY_LANDLOCK SECCOMP_FILTER \
           EXT4_FS EROFS_FS_ZIP DRM_MEDIATEK_V2 DRM_PANFROST MTK_COMBO \
           SND_SOC_MT6885_MT6359 SND_SOC_TFA9874 \
           VIDEO_MEDIATEK_ISP6S_CAMSV VIDEO_OV64B VIDEO_LC898229 \
           VIDEO_IMX615 VIDEO_IMX319 VIDEO_GC02M1B VIDEO_OV02B10; do
    grep -qx "CONFIG_$opt=y" "$RENO_BUILD/.config" || { echo "Missing $opt" >&2; exit 1; }
done
if ! grep -Eq '^CONFIG_LSM="([^,"]+,)*landlock(,|")' "$RENO_BUILD/.config"; then
    echo 'Landlock must be active for the pacman download sandbox' >&2
    exit 1
fi
if grep -q '^CONFIG_CMDLINE=.*reno5pro_lk_test' "$RENO_BUILD/.config"; then
    echo 'Refusing a kernel with the 75-second reboot timer' >&2
    exit 1
fi
bash "$RENO_TOOLS/check-handoff.sh"
work=$(mktemp -d "$ROOT/.work/cph2201.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
release=$(cat "$RENO_BUILD/include/config/kernel.release")
mkdir -p "$work/release/artifacts" "$work/release/modules-root/lib/modules/$release"
chmod 755 "$work/release/modules-root/lib/modules/$release"
printf '{"release":"%s"}\n' "$release" >"$work/release/manifest.json"
cp "$RENO_BUILD/.config" "$work/release/artifacts/kernel.config"
cp "$RENO_BUILD/System.map" "$work/release/artifacts/"
cp -a "$here/tail" "$work/device"
if grep -qx CONFIG_TEE_FP=y "$RENO_BUILD/.config"; then
    for opt in TEE TRUSTONIC_TEE EROFS_FS_ZIP_LZMA; do
        grep -qx "CONFIG_$opt=y" "$RENO_BUILD/.config"
    done
    python3 "$here/add-fingerprint.py" "$work/device"
    # The signed optical application also has to fit in the 32 MiB boot image.
    export PHONEWAVE_TAIL_COMPRESSION=lzma
fi
# Keep the optional voltage controls with the kernel that provides their ABI.
install -Dm755 "$RENO_TOOLS/voltage.py" "$work/device/libexec/cph2201-voltage"
ucm="$here/../../../services/audio/ucm/ucm2"
for profile in conf.d/mt6885-mt6359/mt6885-mt6359.conf MediaTek/mt6885/oppo-cph2201/HiFi.conf; do
    install -Dm644 "$ucm/$profile" "$work/device/alsa-ucm2/$profile"
done
install -d -m755 "$work/device/braun-sensors"
for sensor in ov64b imx615 imx319 ov02b10 gc02m1b; do
    install -m644 "$here/../../../services/camera/braun/sensors/$sensor.toml" "$work/device/braun-sensors/"
done
# The December image has dmail but lacks the MediaTek filesystem proxy.
# Link against the same pinned Arch Linux ARM glibc used by the rootfs.
glibc=$(awk '/  glibc-/ {print $2}' "$RENO_TOOLS/arch-root.sha256")
(cd .work/arch/pkgs && grep '  glibc-' "$RENO_TOOLS/arch-root.sha256" | sha256sum -c -)
mkdir "$work/sysroot"
bsdtar -xf ".work/arch/pkgs/$glibc" -C "$work/sysroot" usr/include usr/lib/Scrt1.o usr/lib/crti.o usr/lib/crtn.o usr/lib/libc.so.6 \
    usr/lib/libc.so usr/lib/libc_nonshared.a usr/lib/ld-linux-aarch64.so.1 usr/lib/libm.so usr/lib/libm.so.6 usr/lib/libmvec.so.1 \
    usr/lib/libpthread.a usr/lib/libdl.a usr/lib/libutil.a usr/lib/librt.a
lib="$work/sysroot/usr/lib"
clang/bin/clang --target=aarch64-linux-gnu -fuse-ld=lld -O2 -Wall -Werror -pie -fPIE \
    --sysroot="$work/sysroot" -isystem "$RENO_BUILD/usr/include" -nostdlib \
    -Wl,-z,relro,-z,now -Wl,--dynamic-linker=/lib/ld-linux-aarch64.so.1 \
    "$lib/Scrt1.o" "$lib/crti.o" "$here/../../../services/modem/mtk-ccci-fsd/mtk-ccci-fsd.c" \
    "$lib/libc.so.6" "$lib/crtn.o" -o "$work/device/libexec/mtk-ccci-fsd"
chmod 755 "$work/device/libexec/mtk-ccci-fsd"

# Build against the target libc and the architecture-independent LV2 API.
install -Dm644 /usr/include/lv2/core/lv2.h "$work/sysroot/usr/include/lv2/core/lv2.h"
clang/bin/clang --target=aarch64-linux-gnu -fuse-ld=lld -O2 -Wall -Werror -fPIC -shared \
    --sysroot="$work/sysroot" -nostdlib -Wl,-z,defs,-z,relro,-z,now \
    "$here/../audio/speaker.c" "$lib/libc.so.6" -o "$work/device/lv2/cph2201.lv2/speaker.so"
chmod 755 "$work/device/lv2/cph2201.lv2/speaker.so"

"$here/build-services.sh" "$work"
unpack_bootimg --boot_img "$init_boot" --out "$work/unpacked" >/dev/null
mkdir "$work/root"
(cd "$work/root" && lz4 -dc ../unpacked/ramdisk | cpio -idm --quiet --no-absolute-filenames --no-preserve-owner)
[[ -x $work/root/init && -x $work/root/bin/fastboot ]]
# Built-in drivers need firmware before /init mounts the boot tail. Keep a
# second copy there for requests made after switch_root frees the ramdisk.
python3 "$RENO_TOOLS/radio-firmware.py" install "$work"
fw="$work/usr/lib/firmware"
# Android pre-creates an AP interface which rejects station scans.
printf '\r\nRegP2pIfAtProbe 0\r\n' >> "$fw/wifi.cfg"
cal=.work/device/sensor-cal
cmp "$cal.serial" .work/device/serial
[[ $(stat -c %s "$cal") == 28 ]]
install -m600 "$cal" "$fw/mediatek/cph2201-nanohub-cal.bin"
wave=.work/device/aw8697_haptic_235.bin
echo "293b0d5283f7e11364dfe44e43dd3ad99fc187d1ee1ee92a318b6ac4b6864d73  $wave" | sha256sum -c -
install -m644 "$wave" "$fw/"
regdb=$(awk '/  wireless-regdb-/ {print $2}' "$RENO_TOOLS/arch-root.sha256")
(cd .work/arch/pkgs && grep '  wireless-regdb-' "$RENO_TOOLS/arch-root.sha256" | sha256sum -c -)
bsdtar -xf ".work/arch/pkgs/$regdb" -C "$work" usr/lib/firmware/regulatory.db{,.p7s}
# VENC0 loads its rate-control image on the first frame, after switch_root.
if grep -qx CONFIG_VIDEO_MEDIATEK_MT6885_VENC=y "$RENO_BUILD/.config"; then
    python3 "$RENO_TOOLS/vcu-tools.py" install --firmware-only "$work"
fi
mkdir -p "$work/device/firmware"
cp -a "$fw/." "$work/device/firmware/"
mkdir -p "$work/root/lib"
mv "$fw" "$work/root/lib/firmware"
chmod 755 "$work/root" "$work/device/firmware" "$work/root/lib"
chmod 700 "$work/device/firmware/mediatek/mt6885"
(cd "$work/root" && find . -print0 | LC_ALL=C sort -z | cpio --null -o -H newc -R 0:0 --reproducible --quiet | gzip -n -9) >"$work/ramdisk.gz"
"$here/../../../image/boot-tail" "$work/release" "$work/device" "$work/tail.erofs"
fsck.erofs "$work/tail.erofs"
python3 -E "$RENO_TOOLS/pack.py" "$work/boot.img" "$work/ramdisk.gz" --tail "$work/tail.erofs"
key=.work/reno5pro-development.pem
[[ -f $key ]] || openssl genrsa -out "$key" 2048
avbtool add_hash_footer --image "$work/boot.img" --partition_name boot --partition_size 33554432 \
    --algorithm SHA256_RSA2048 --key "$key" --hash_algorithm sha256
avbtool verify_image --image "$work/boot.img" --key "$key"
[[ $(stat -c %s "$work/boot.img") == 33554432 ]]
mv "$work/boot.img" "$img"
sha256sum "$img" | tee "$img.sha256"
