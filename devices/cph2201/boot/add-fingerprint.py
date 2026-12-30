#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Add the handset's verified stock Trustonic registry and fingerprint profile."""
import hashlib
import os
from pathlib import Path
import re
import shutil
import sys

if len(sys.argv) != 2:
    raise SystemExit('usage: add-fingerprint.py DEVICE_TAIL')
root = Path(os.environ['ROOT'])
target = Path(sys.argv[1])
source = root / '.work/device/trustonic'
if (root / '.work/device/trustonic.serial').read_bytes() != (root / '.work/device/serial').read_bytes():
    raise SystemExit('Trustonic registry belongs to a different handset')
manifest = {}
for line in (root / '.work/device/trustonic.sha256').read_text().splitlines():
    digest, name = line.split('  ', 1)
    if not re.fullmatch(r'[0-9a-f]{64}', digest):
        raise SystemExit('invalid Trustonic checksum')
    manifest[name] = digest
files = sorted(source.iterdir())
required = {
    '020f0000000000000000000000000000.drbin',
    '030c0000000000000000000000000000.drbin',
    '05060000000000000000000000000000.tabin',
    '05070000000000000000000000000000.drbin',
    '05120000000000000000000000000000.drbin',
    '05120000000000000000000000000001.drbin',
    '07061000000000000000000000000000.tlbin',
}
if not required.issubset(p.name for p in files):
    raise SystemExit('incomplete stock Trustonic registry')
# Verify the complete set before making any changes to the staged tail.
for file in files:
    if file.is_symlink() or not file.is_file() or not re.fullmatch(r'[0-9a-f]{32}\.(drbin|tlbin|tabin)', file.name):
        raise SystemExit('invalid Trustonic registry entry')
    key = str(file.relative_to(root))
    if manifest.get(key) != hashlib.sha256(file.read_bytes()).hexdigest():
        raise SystemExit(f'Trustonic registry checksum mismatch for {file.name}')
if set(manifest) != {str(p.relative_to(root)) for p in files}:
    raise SystemExit('Trustonic registry differs from its checksum manifest')
conf = target / 'phone.conf'
text = conf.read_text()
for key in ('tee', 'gatekeeper'):
    line = f'{key}=trustonic'
    if not any(entry.startswith(key + '=') for entry in text.splitlines()):
        text = text.rstrip() + '\n' + line + '\n'
    elif line not in text.splitlines():
        raise SystemExit(f'conflicting {key} selection in staged phone.conf')
registry = target / 'firmware/trustonic'
registry.mkdir(parents=True, exist_ok=True)
for file in files:
    shutil.copyfile(file, registry / file.name)
    (registry / file.name).chmod(0o644)
profile = Path(__file__).resolve().parent / 'fingerprint'
shutil.copytree(profile, target, dirs_exist_ok=True)
units = Path(__file__).resolve().parents[3] / 'services/fingerprint/g3s/system'
system = target / 'systemd/system'
wants = system / 'multi-user.target.wants'
wants.mkdir(parents=True, exist_ok=True)
for unit in ('trustonic-daemon.service', 'g3s-resident.service'):
    shutil.copyfile(units / unit, system / unit)
    link = wants / unit
    if not link.is_symlink():
        link.symlink_to('../' + unit)
conf.write_text(text)
print(f'Fingerprint profile and {len(files)} verified stock registry files staged')
