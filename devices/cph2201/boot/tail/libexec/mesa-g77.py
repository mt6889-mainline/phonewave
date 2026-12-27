# SPDX-License-Identifier: MIT
"""Supply G77 model data for known Phonewave and Droidloom Mesa builds."""
import sys
from hashlib import sha256
from pathlib import Path
from struct import pack


LIBS = {
    'libgallium-27.0.0_devel.20261103.98a55f45-denial.7.so':
        (0x1130710, '1c601c7fb7b7157efe072da58c13005caa6a4d2b233633e525797579711bb277'),
    'libvulkan_panfrost.so':
        (0xa41f80, '3ff15e63db3116c8b02c06a3f41f859af7f63983ee4d259a727155f1acc932f7'),
}


DROIDLOOM_LIBS = {
    'libgallium_dri.so':
        (0x162abb0, 'ed0c9ded61c3a5aafa54535bc3fc76bd6f06ffcdfb26a414d912ff7287f4409c'),
}


def prepare(source, target, models=LIBS):
    # Use the distribution's drivers unchanged after any package update.
    libraries = {}
    for name, (offset, digest) in models.items():
        path = source / name
        if not path.is_file() or sha256(data := path.read_bytes()).hexdigest() != digest:
            print('Mesa differs from the stock release, using installed drivers')
            return
        # This device only has a G77. Its model parameters and counters match
        # G57. Reuse the second G57 slot in a private copy of the release.
        if data[offset:offset + 8] != pack('<II', 0x90003, 0) or data.count(b'Mali-G57\0') != 1:
            raise ValueError(f'unexpected Panfrost table in {name}')
        data = data[:offset] + pack('<I', 0x90000) + data[offset + 4:]
        libraries[name] = data.replace(b'Mali-G57\0', b'Mali-G77\0')
    for name, data in libraries.items():
        (target / name).write_bytes(data)


if __name__ == '__main__':
    if sys.argv[1:] == ['--droidloom']:
        prepare(Path('/usr/lib/droidloom/runtime/lib64'),
                Path('/run/cph2201-droidloom-mesa'), DROIDLOOM_LIBS)
    else:
        prepare(Path('/usr/lib'), Path('/run/cph2201-mesa'))
