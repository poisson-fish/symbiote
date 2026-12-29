"""Read the visible text of a Ratatui screen in the Linux PTY checks."""
import re


def visible_text(output, rows, cols):
    # Ratatui can redraw a status line between two fragments on another
    # row. Replay its absolute cursor writes before matching the answer.
    screen = [[" "] * cols for _ in range(rows)]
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
