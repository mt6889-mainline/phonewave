# OPPO Reno5 Pro 5G (CPH2201)

Project 20255 uses the Dimensity 1000+ (MT6889), a Samsung ANA6705
command-mode panel and a Samsung S6SY792 touchscreen. The board is
identified by the first compatible, `oppo,cph2201`. The kernel exposes
MediaTek KMS and a separate Mali-G77 Panfrost render node. Denial
selects those nodes at launch. The panel's preferred timing is 163530 kHz
with totals of 1150 by 2430, or 58519 mHz rounded. Panel TE measures
about 60 Hz. The 90 Hz mode still needs a separate test.

## Build

The CPH2201 build uses the sibling Linux 7.4 port and its Reno5 Pro
packing tools. Start at the project root with the stock v2 template,
AIK split DT table, verified per-phone firmware and sensor calibration,
wireless-regdb package, LLVM and host erofs-utils available. Pass the
folder containing the Denial Mobile release and its SHA256SUMS.

```sh
bash reno5pro/phonewave.sh cph2201-1 /path/to/denial-mobile-2026.12.20
```

The build produces `out/boot-cph2201-1.img` and its checksum. Use a new
name per build. Keep this image private. It carries this phone's radio
calibration and Bluetooth address. The drivers are built in, so firmware
must be visible before the first userspace process starts. The ramdisk
provides it at `/lib/firmware` and the EROFS tail supplies it after the
switch to the installed root. The tail also holds the panel settings and
enables steinerd to read the NanoHub through IIO.

## Install

The phone has one 32 MiB `boot` partition. LK reads the v2 header, gzip
kernel, ramdisk and original DT table. The release's `init_boot.img` is
an input to the packer. There is no separate init_boot partition.

With a verified backup of the original boot partition and this unlocked
phone alone connected in LK fastboot, run the following from the project
root. Do not use fastboot boot or recovery for testing.

```sh
sha256sum -c out/boot-cph2201-1.img.sha256
fastboot flash boot out/boot-cph2201-1.img
fastboot reboot
```

The installer starts when there is no Phonewave root. Check that
`fastboot getvar denial-install` returns `yes` and that the product is
`OPPO Reno5 Pro 5G (CPH2201)` before proceeding.

**Installing the root erases Android apps and personal files.** There is
no dedicated denial partition. After backing up any data you need, run
these commands from the supplied release directory for a fresh install.

```sh
sha256sum -c SHA256SUMS
fastboot -S 256M flash userdata userdata.img
fastboot reboot
```

Kernel updates only need the boot step. Repeating the userdata step
would erase the installed system too. Restoring the original boot image
alone cannot recover Android data. Leave recovery, super, vbmeta, nvdata,
LK and the partition table untouched.

## Graphics on the 2026.12.20 image

This image includes the Valhall v9 PanVK backend but omits the G77 from
its GPU model table. The CPH2201 boot tail prepares private Gallium and
PanVK copies under /run/cph2201-mesa for the Denial session. It checks
both original SHA-256 digests before reusing a G57 slot with the G77
product key and name. The original packages stay intact. Other package
versions skip this step. When updating Mesa, build the G77-aware
mesa-denial recipe in this tree and update both packages together.
An upstream update lacking the G77 entry can leave the screen black.

The phone reports GPU ID 0x90800011. Mesa skips the architecture
revision nibble when it forms the product key (9, 0, 0). On this unit
PanVK enumerates Mali-G77 MC9 and Denial presents Vulkan frames at
1080 by 2400. The primary queue and optional overlay and underlay buffers
use more than 100 MiB of contiguous memory. The Phonewave kernel profile
reserves 160 MiB. Both CPU clusters report capacity 1024, so the service
passes their CPU numbers to Denial explicitly.
