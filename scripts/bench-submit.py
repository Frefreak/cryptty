#!/usr/bin/env python3
"""Measure PTY writes through Wayland surface commits on Linux.

Run with a Cryptty executable and a renderer (gpu or software).
Requires libwayland client traces with UTC HH:MM:SS timestamps.
Leave the test window untouched until it exits.
"""

import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import tempfile
import termios
import time
import tty


def write(data):
    view = memoryview(data)
    while view:
        view = view[os.write(1, view):]


def log(i):
    line = f'{i:05} \x1b[32mINFO request completed in 24ms\x1b[0m 任务 🧪\r\n'
    return line.encode()


def workload():
    grid = os.get_terminal_size(0)
    if grid.columns < 54 or grid.lines < 2:
        raise ValueError('trial requires at least 54 columns and two lines')
    write(b'\x1b[?25l\x1b[2J\x1b[H')
    time.sleep(1.15)
    write(b''.join(log(i) for i in range(120)))
    time.sleep(.22)
    changes = []
    for i in range(32):
        changes.append(('edit', f'\r{i:03} update\x1b[K'.encode()))
        changes.append(('scroll', log(i)))
        lines = (log(i * 61 + j) for j in range(grid.lines - 1))
        frame = b'\x1b[?2026h\x1b[H' + b''.join(lines) + b'\x1b[?2026l'
        changes.append(('tui', frame))

    signals = []
    for name, data in changes:
        time.sleep(.05)
        signals.append((name, time.monotonic_ns(), time.time_ns()))
        write(data)
    time.sleep(.18)
    if os.get_terminal_size(0) != grid:
        raise ValueError('window resized during measurement')
    return grid, signals


def commits(events):
    surfaces = [
        match[1] for _, line in events
        if (match := re.search(r'get_xdg_surface\(.* (wl_surface#\d+)\)', line))
    ]
    if len(surfaces) != 1:
        raise ValueError('expected one xdg_surface in the Wayland trace')
    attached = damaged = False
    for observed, line in events:
        if surfaces[0] + '.' not in line:
            continue
        attached |= '.attach(wl_buffer' in line
        damaged |= '.damage' in line
        if '.commit()' not in line:
            continue
        if attached and damaged:
            match = re.match(r'\[(\d+):(\d+):(\d+)\.(\d+)\]', line)
            if not match:
                raise ValueError('unsupported Wayland timestamp')
            hour, minute, second, fraction = match.groups()
            seconds = int(hour) * 3600 + int(minute) * 60 + int(second)
            yield observed, seconds * 10**9 + int(fraction.ljust(9, '0'))
        attached = damaged = False


def measure(signals, events):
    # Match by monotonic receipt time. Use trace timestamps for latency.
    frames = list(commits(events))
    day = 86400 * 10**9
    us = {'edit': [], 'scroll': [], 'tui': []}
    ambiguous = 0
    for i, (key, start, wall) in enumerate(signals):
        end = start + 50_000_000
        if i + 1 < len(signals):
            end = signals[i + 1][1]
        matches = [stamp for seen, stamp in frames if start <= seen < end]
        if len(matches) != 1:
            ambiguous += 1
            continue
        elapsed = (matches[0] - wall) % day
        if not 0 < elapsed < 50_000_000:
            raise ValueError('trace clock mismatch or update took over 50 ms')
        us[key].append(round(elapsed / 1000, 2))
    if ambiguous or not all(us.values()):
        raise ValueError(f'incomplete trial with {ambiguous} ambiguous writes')
    medians = {key: statistics.median(values) for key, values in us.items()}
    return {'ambiguous': ambiguous, 'median_us': medians, 'us': us}


def run(binary, renderer, output):
    command = [
        binary, '--renderer', renderer, '--', sys.executable,
        str(Path(__file__).resolve()), '--child', str(output),
    ]
    env = {**os.environ, 'WAYLAND_DEBUG': 'client'}
    events = []
    with subprocess.Popen(command, stderr=subprocess.PIPE, env=env) as p:
        for line in p.stderr:
            now = time.monotonic_ns()
            if b'get_xdg_surface(' in line or b'wl_surface#' in line:
                events.append((now, line.decode(errors='replace').strip()))
        if p.wait() or not output.exists():
            raise RuntimeError('terminal exited without completing the trial')
    grid, signals = json.loads(output.read_text())
    result = measure(signals, events)
    return {
        'binary': Path(binary).name,
        'renderer': renderer,
        'grid': grid,
        **result,
    }


if __name__ == '__main__':
    match sys.argv[1:]:
        case ['--child', path]:
            old = termios.tcgetattr(0)
            try:
                tty.setraw(0)
                data = workload()
            finally:
                termios.tcsetattr(0, termios.TCSANOW, old)
            Path(path).write_text(json.dumps(data))
        case [binary, ('gpu' | 'software') as renderer]:
            with tempfile.TemporaryDirectory() as d:
                result = run(binary, renderer, Path(d) / 'signals.json')
                print(json.dumps(result))
        case _:
            sys.exit('Usage: bench-submit.py CRYPTTY gpu|software')
