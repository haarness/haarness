#!/usr/bin/env python3
"""A terminal chat ends with its terminal, and keeps what was typed.

Opens chats in terminals of their own under a shell's stand-in, types into
each, and closes the terminal while the events a closing window sends (pointer
motion, focus lost) are still being taken in; the hang-up signal follows from
the shell, as it does for a real one. Every chat's process must end by itself
with its unsent message saved. Set HAARNESS_BIN to a built CLI.
"""
import concurrent.futures
import fcntl
import os
import pathlib
import pty
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

import e2e_env
import e2e_scratch

ROOT = pathlib.Path(__file__).resolve().parent.parent
BINARY = pathlib.Path(os.environ.get('HAARNESS_BIN', ROOT / 'target/debug/haarness')).resolve()
CHATS = int(os.environ.get('HAARNESS_CLOSED_TERMINALS', '6'))
# The shell's stand-in: it leads the terminal's session, outlives the hang-up it is sent and passes on the
# chat's exit status. It writes the chat's process id to the first argument.
SHELL = """
import fcntl, os, signal, sys, termios
os.setsid()
fcntl.ioctl(0, termios.TIOCSCTTY, 0)
signal.signal(signal.SIGHUP, signal.SIG_IGN)
chat = os.fork()
if chat == 0:
    signal.signal(signal.SIGHUP, signal.SIG_DFL)
    os.execv(sys.argv[2], sys.argv[2:])
with open(sys.argv[1] + '.new', 'w') as file:
    file.write(str(chat))
os.rename(sys.argv[1] + '.new', sys.argv[1])
os._exit(os.waitstatus_to_exitcode(os.waitpid(chat, 0)[1]) & 255)
"""


def read(master, until, limit):
    seen, end = b'', time.monotonic() + limit
    while time.monotonic() < end:
        if select.select([master], [], [], 0.25)[0]:
            try:
                seen += os.read(master, 65536)
            except OSError:
                break
        if until(seen):
            return seen
    raise AssertionError(f'the chat did not draw in {limit} s: {seen[-300:]!r}')


def settle(master, limit=20):
    """Reads until nothing was drawn for a second: the chat has taken in all that was typed."""
    end = time.monotonic() + limit
    while time.monotonic() < end and select.select([master], [], [], 1.0)[0]:
        os.read(master, 65536)


def close_one(root, number):
    base = root / f'chat-{number}'
    (base / 'project/.haarness').mkdir(parents=True)
    (base / 'project/.haarness/config.toml').write_text('[defaults]\nprovider="echo"\nmodel="echo-1"\n[lsp]\nenabled=false\n')
    (base / 'home').mkdir()
    env = {**e2e_env.clean_env(), 'HOME': str(base / 'home'), 'HAARNESS_HOME': str(base / 'home'), 'HAARNESS_DATA_DIR': str(base / 'state'),
           'HAARNESS_TEST_PROVIDER': '1', 'HAARNESS_NO_CONNECT_PROMPT': '1', 'LANG': 'en_US.UTF-8', 'TERM': 'xterm-256color'}
    master, slave = pty.openpty()
    os.set_inheritable(master, False)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 30, 100, 0, 0))
    draft = f'unsent{number}words'
    pid_file = base / 'chat.pid'
    shell = subprocess.Popen(
        [sys.executable, '-c', SHELL, str(pid_file), str(BINARY),
         '--workspace', str(base / 'project'), '--trust-project'],
        stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True)
    os.close(slave)
    try:
        read(master, lambda seen: b'\x1b[?1004h' in seen and len(seen) > 4000, 120)
        settle(master)
        os.write(master, draft.encode())
        settle(master)
        chat = int(pid_file.read_text())
        # The pointer crosses the window to its close button and the window loses the keyboard.
        for column in range(5):
            os.write(master, b'\x1b[<35;%d;12M' % (20 + column))
        os.write(master, b'\x1b[O')
        os.close(master)
        master = None
        # The shell passes the hang-up on a moment later.
        time.sleep(1)
        started = time.monotonic()
        try:
            os.kill(chat, signal.SIGHUP)
        except ProcessLookupError:
            pass  # It left at the end of its input.
        try:
            shell.wait(12)
        except subprocess.TimeoutExpired:
            return f'chat {number} still runs 12 s after its terminal closed'
        took = time.monotonic() - started
        kept = any(draft.encode() in path.read_bytes() for path in base.rglob('*')
                   if path.is_file() and path.stat().st_size < 4_000_000)
        return None if kept else f'chat {number} ended after {took:.1f} s without saving {draft!r}'
    finally:
        if master is not None:
            os.close(master)
        if shell.poll() is None:
            if pid_file.exists():
                os.kill(int(pid_file.read_text()), signal.SIGKILL)
            else:
                shell.kill()
            shell.wait()
        # The project's background server, started by the chat.
        e2e_scratch.stop_server(BINARY, base / 'project', env)


def main():
    root = pathlib.Path(tempfile.mkdtemp(prefix='haarness-closed-terminal-')).resolve()
    try:
        with concurrent.futures.ThreadPoolExecutor(3) as pool:
            failures = [problem for problem in pool.map(lambda n: close_one(root, n), range(CHATS)) if problem]
        if failures:
            sys.exit('\n'.join([f'FAIL {len(failures)} of {CHATS}', *failures]))
        print(f'PASS {CHATS} chats ended with their terminals and kept their drafts')
    finally:
        shutil.rmtree(root, ignore_errors=True)


if __name__ == '__main__':
    main()
