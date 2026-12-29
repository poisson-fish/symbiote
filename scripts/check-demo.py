"""Exercise the real terminal and child gateway in a Linux network namespace."""
import fcntl
import os
from pathlib import Path
import pty
import re
import select
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import time


def visible_text(output):
    # Ratatui can redraw a status line between two fragments on another
    # row. Replay its absolute cursor writes before matching the answer.
    screen = [[" "] * 120 for _ in range(30)]
    row = col = 0
    for part in re.split(r"(\x1b\[[0-9;?]*[a-zA-Z])", output.decode(errors="replace")):
        if cursor := re.fullmatch(r"\x1b\[(\d+);(\d+)H", part):
            row, col = (int(n) - 1 for n in cursor.groups())
        elif part and not part.startswith("\x1b") and 0 <= row < len(screen):
            for char in part:
                if 0 <= col < len(screen[row]):
                    screen[row][col] = char
                col += 1
    return "".join("".join(line).replace(" ", "") for line in screen).encode()


def check_sockets(pid):
    # Each socket held by the client and its gateway must be a connected,
    # unnamed Unix socket. This excludes TCP, UDP and listening sockets.
    children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
    assert len(children) == 1, children
    sockets = set()
    for process in [pid, *children]:
        for fd in Path(f"/proc/{process}/fd").iterdir():
            try:
                target = os.readlink(fd)
            except FileNotFoundError:
                continue
            if target.startswith("socket:["):
                sockets.add(target[8:-1])
    connected = set()
    for line in Path("/proc/net/unix").read_text().splitlines()[1:]:
        fields = line.split()
        if len(fields) == 7 and fields[5] == "03":
            connected.add(fields[6])
    assert len(sockets) >= 2 and sockets <= connected, (sockets, connected)


def exercise(binary, state, reopen):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 120, 0, 0))
    proc = subprocess.Popen(
        [binary, "local", "--workspace", "./demo", "--provider", "mock"],
        env=dict(os.environ, XDG_STATE_HOME=state, TERM="xterm-256color"),
        stdin=slave, stdout=slave, stderr=slave,
    )
    os.close(slave)
    output = b""
    inspecting = False

    def wait_for(*phrases):
        nonlocal output
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if select.select([master], [], [], 0.1)[0]:
                output += os.read(master, 65536)
            visible = (re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]|\s", b"", output)
                       if inspecting else visible_text(output))
            if all(phrase in visible for phrase in phrases):
                check_sockets(proc.pid)
                return
        raise AssertionError((phrases, "worker panel" if inspecting else output[-2000:]))

    try:
        if reopen:
            wait_for(b"Restoredfromdisk")
        else:
            wait_for(b"Ready")
            os.write(master, b"Which test failed?\r")
            wait_for(b"Search", b"Read")
        wait_for(b"cart::reject_negative_quantity", b"Err(NegativeQuantity)", b"Complete")
        if not reopen:
            inspecting = True
            for key, label in [(b"\t", b"Workspace"), (b"2", b"Live"),
                               (b"3", b"Workertools"), (b"4", b"Interfaces"),
                               (b"5", b"processesbyCPU")]:
                output = b""
                os.write(master, key)
                wait_for(label, b"Live")
            output = b""
            os.write(master, b"\t")
            wait_for(b"SYMBIOTE")
        os.write(master, b"\x11")  # Ctrl+Q
        assert proc.wait(timeout=5) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
    with sqlite3.connect(Path(state) / "symbiote/sessions.sqlite3") as db:
        assert db.execute("SELECT finished FROM runs").fetchall() == [(1,)]
        return db.execute("SELECT payload FROM events ORDER BY seq").fetchall()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as state:
        first = exercise(sys.argv[1], state, False)
        assert first and first == exercise(sys.argv[1], state, True)
        print("PASS  search, read, streamed answer, worker panels, unchanged replay, only connected Unix sockets")
