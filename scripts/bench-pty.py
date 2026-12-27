#!/usr/bin/env python3
"""Run directly under Cryptty on Linux. Pass one JSON output path.

Use Python 3.11 or newer. A shell or runner between Cryptty and Python
would cause the resource counters to sample the wrong parent process.
"""

import json
import os
from pathlib import Path
import re
import select
import statistics
import sys
import termios
import time
import tty

FRAMES = 360


def write(data):
    view = memoryview(data)
    while view:
        view = view[os.write(1, view):]


def sync():
    start = time.monotonic_ns()
    write(b'\x1b[6n')
    reply = b''
    while not reply.endswith(b'R'):
        if not select.select([0], [], [], 5)[0]:
            raise TimeoutError('cursor query timed out')
        chunk = os.read(0, 256)
        if not chunk:
            raise EOFError('terminal closed')
        reply += chunk
    if not re.fullmatch(rb'\x1b\[\d+;\d+R', reply):
        raise ValueError('unexpected input during cursor query')
    return (time.monotonic_ns() - start) / 1000, reply


def run():
    proc = Path('/proc') / str(os.getppid())
    first, _ = sync()
    result = {'first_us': first, 'ready_ns': time.monotonic_ns()}
    if proc.is_dir():
        result['parent'] = (proc / 'exe').readlink().name
    time.sleep(1)
    grid = os.get_terminal_size()
    result['grid'] = grid
    line = '0123 INFO service worker request completed in 42ms'
    records = {
        'ascii': line,
        'short': 'ok',
        'wrap': line * 8,
        'sgr': f'\x1b[32m{line}\x1b[0m',
        'unicode': '文档与终端 café e\u0301 世界 😀 编译完成',
        'redraw': f'\x1b[2K\r{line}\x1b[12Dupdated\x1b[K',
        'link': f'\x1b]8;;https://example.com/\x1b\\{line}\x1b]8;;\x1b\\',
        'rgb': f'\x1b[38;2;54;120;33m{line}\x1b[0m',
    }
    blocks = {k: ((v + '\r\n') * 512).encode() for k, v in records.items()}

    def usage():
        if not proc.is_dir():
            return {}
        main = int((proc / 'schedstat').read_text().split()[0])
        rss = int((proc / 'statm').read_text().split()[1])
        return {
            'main_ns': main,
            'rss_kib': rss * os.sysconf('SC_PAGE_SIZE') // 1024,
        }

    def measure(count, action, hz=0):
        elapsed = []
        before = usage()
        start = time.monotonic_ns()
        for i in range(count):
            if hz:
                deadline = start + i * 1_000_000_000 // hz
                if (wait := deadline - time.monotonic_ns()) > 0:
                    time.sleep(wait / 1e9)
            if (sample := action(i)) is not None:
                elapsed.append(sample)
        _, reply = sync()
        seconds = (time.monotonic_ns() - start) / 1e9
        stats = usage()
        if stats:
            stats['main_ms'] = (stats.pop('main_ns') - before['main_ns']) / 1e6
        if os.get_terminal_size() != grid:
            raise ValueError('terminal resized during measurement')
        if elapsed:
            stats['p50_us'] = statistics.median(elapsed)
            stats['p95_us'] = sorted(elapsed)[int(count * .95)]
        return stats, seconds, reply

    def frame(block):
        start = time.monotonic_ns()
        write(block)
        sync()
        return (time.monotonic_ns() - start) / 1000

    def log(i):
        return f'{i:05} \x1b[32m{line}\x1b[0m 任务 🧪\r\n'.encode()

    for i in range(256):
        write(log(i))
    sync()
    time.sleep(.25)
    result['idle'] = measure(1, lambda _: time.sleep(1.5))[0]
    scroll = [log(i) for i in range(FRAMES)]
    edits = [f'\r{i:03} update\x1b[K'.encode() for i in range(FRAMES)]
    redraws = [
        b'\x1b[?2026h\x1b[H'
        + b''.join(log(j) for j in range(i, i + grid.lines - 1))
        + b'\x1b[?2026l'
        for i in range(FRAMES)
    ]
    for key, frames in [('edit', edits), ('scroll', scroll), ('tui', redraws)]:
        if key == 'tui':
            write(b'\x1b[?1049h')
        result[key] = measure(len(frames), lambda i: frame(frames[i]), 90)[0]
    write(b'\x1b[?1049l')
    write(((line + '\r\n') * 20_000).encode())
    sync()
    result['rounds'] = []
    for _ in range(3):
        samples = {}
        for name, block in blocks.items():
            count = 18_000_000 // max(8192, len(block))
            stats, seconds, reply = measure(count, lambda _: write(block))
            if reply != f'\x1b[{grid.lines};1R'.encode():
                raise ValueError(f'unexpected cursor after {name}')
            stats['mb_s'] = len(block) * count / seconds / 1e6
            samples[name] = stats
        samples['query'] = measure(300, lambda _: sync()[0])[0]
        result['rounds'].append(samples)
    return result


if __name__ == '__main__':
    output = Path(sys.argv[1])
    old = termios.tcgetattr(0)
    try:
        tty.setraw(0)
        data = run()
    finally:
        termios.tcsetattr(0, termios.TCSANOW, old)
    output.write_text(json.dumps(data, indent=2) + '\n')
