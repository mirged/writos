#!/usr/bin/env python3
"""Boot WritOS on a virtio GPU and check that the driver draws the screen.

Twice: on `virtio-vga`, where the driver takes over from the boot loader's
framebuffer, and on `virtio-gpu-pci`, which has no framebuffer at all, so
whatever is on the screen came through the driver. Screenshots land in
build/gpu-*.ppm and the serial logs in build/gpu-*.log.
"""
import contextlib
import shutil
import subprocess
import sys
import tempfile
import time
from importlib import import_module
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
shell_test = import_module('shell-test')
BUILD = shell_test.BUILD
MACHINES = {
    'virtio-vga': ['-vga', 'virtio'],
    'virtio-gpu-pci': ['-vga', 'none', '-device', 'virtio-gpu-pci'],
}
SIZE = (1280, 800)


def screenshot(mon, path):
    """The screen as (width, height, RGB bytes)."""
    path.unlink(missing_ok=True)
    mon.hmp(f'screendump {path}')
    magic, size, depth, pixels = path.read_bytes().split(b'\n', 3)
    assert (magic, depth) == (b'P6', b'255'), f'{path}: not a screenshot'
    width, height = map(int, size.split())
    return width, height, pixels


def changed_rows(before, after):
    stride = before[0] * 3
    return [y for y in range(before[1])
            if before[2][y * stride:(y + 1) * stride] != after[2][y * stride:(y + 1) * stride]]


def check(name, flags, temp):
    log = BUILD / f'gpu-{name}.log'
    log.unlink(missing_ok=True)
    disk = temp / f'{name}.img'
    shutil.copyfile(BUILD / 'disk.img', disk)
    sock = temp / f'{name}.sock'

    def wait(marker, timeout=60):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            text = log.read_text(errors='replace') if log.exists() else ''
            assert 'kernel panic' not in text and ' panicked at ' not in text, text[-2000:]
            if marker in text:
                return
            time.sleep(.1)
        raise AssertionError(f'{name}: {marker!r} not in the log\n{text[-2000:]}')

    with (BUILD / 'gpu-qemu.log').open('wb') as errors:
        proc = subprocess.Popen(
            ['qemu-system-x86_64', '-machine', 'q35', '-accel', 'kvm', '-accel', 'tcg', '-cpu', 'max', '-smp', '4',
             '-m', '512M', '-boot', 'd', '-no-reboot', '-display', 'none', *flags,
             '-cdrom', str(BUILD / 'writos.iso'), '-drive', f'file={disk},if=virtio,format=raw',
             '-serial', f'file:{log}', '-qmp', f'unix:{sock},server=on,wait=off'],
            stdout=errors, stderr=subprocess.STDOUT)
        try:
            with contextlib.closing(shell_test.Monitor(sock, proc)) as mon:
                wait('display: virtio-gpu, %dx%d' % SIZE)
                wait('shell: ready (fullscreen)')
                time.sleep(1)
                boot = screenshot(mon, BUILD / f'gpu-{name}-boot.ppm')
                assert boot[:2] == SIZE, f'{name}: the mode is {boot[:2]}'
                assert len(set(boot[2])) > 2, f'{name}: the screen is blank'
                # A small update reaches the screen, and only where it belongs.
                mon.type('sysinfo')
                time.sleep(.5)
                typed = screenshot(mon, BUILD / f'gpu-{name}-typed.ppm')
                rows = changed_rows(boot, typed)
                assert rows, f'{name}: typing did not show'
                assert rows[-1] - rows[0] < 40, f'{name}: typing a word changed rows {rows[0]}-{rows[-1]}'
                mon.key('ret')
                wait('shell: completed /system/commands/sysinfo.nxf')
                # More updates at once than there are command slots.
                for _ in range(3):
                    mon.line('tree /system')
                time.sleep(2)
                busy = screenshot(mon, BUILD / f'gpu-{name}-busy.ppm')
                assert len(changed_rows(typed, busy)) > 100, f'{name}: output did not show'
                text = log.read_text(errors='replace')
                assert 'the GPU stopped' not in text and 'the GPU refused' not in text, text[-2000:]
        finally:
            proc.terminate()
            proc.wait(timeout=15)
    print(f'gpu-test: {name}: OK', flush=True)


def main():
    with tempfile.TemporaryDirectory(prefix='writos-gpu-') as temp:
        for name, flags in MACHINES.items():
            check(name, flags, Path(temp))
    print('gpu-test: PASS')


if __name__ == '__main__':
    main()
