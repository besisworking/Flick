#!/usr/bin/env python3
"""Уменьшает программу-находку `fuzz.py`: убирает строки и блоки, пока два способа
выполнения по-прежнему расходятся (и программа собирается).

    python3 tools/fuzz/reduce.py --flick target/release/flick case6.flick interpreter own
"""

import argparse
import os
import subprocess
import sys

sys.path.insert(0, os.path.dirname(__file__))
from fuzz import MODES, run  # noqa: E402


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--flick", default="target/release/flick")
    parser.add_argument("path")
    parser.add_argument("first")
    parser.add_argument("second")
    arguments = parser.parse_args()
    lines = open(arguments.path, encoding="utf-8").read().split("\n")
    trial = arguments.path + ".trial.flick"

    def differs(candidate):
        with open(trial, "w", encoding="utf-8") as file:
            file.write("\n".join(candidate))
        first = run(arguments.flick, MODES[arguments.first], trial, 20)
        if first.startswith(("COMPILE", "TIMEOUT")):
            return False
        second = run(arguments.flick, MODES[arguments.second], trial, 20)
        if second.startswith(("COMPILE", "TIMEOUT")):
            return False
        return first.replace(trial, "") != second.replace(trial, "")

    assert differs(lines), "the two ways agree on the original"

    def block_end(start):
        """Строка, где закрывается блок, открытый на `start + 1`."""
        depth = 0
        for number in range(start + 1, len(lines)):
            stripped = lines[number].strip()
            if stripped == "{":
                depth += 1
            elif stripped == "}":
                depth -= 1
                if depth == 0:
                    return number
        return None

    changed = True
    while changed:
        changed = False
        # Блоки целиком: заголовок, `{ ... }` (и `else { ... }`).
        number = 0
        while number < len(lines):
            if number + 1 < len(lines) and lines[number + 1].strip() == "{":
                end = block_end(number)
                if end is not None:
                    if end + 2 < len(lines) and lines[end + 1].strip() == "else":
                        other = block_end(end + 1)
                        if other is not None:
                            candidate = lines[:number] + lines[other + 1 :]
                            if differs(candidate):
                                lines = candidate
                                changed = True
                                continue
                    candidate = lines[:number] + lines[end + 1 :]
                    if differs(candidate):
                        lines = candidate
                        changed = True
                        continue
                    # Только обёртка: тело остаётся.
                    candidate = lines[:number] + lines[number + 2 : end] + lines[end + 1 :]
                    if differs(candidate):
                        lines = candidate
                        changed = True
                        continue
            number += 1
        # Куски строк: от больших к одной.
        size = max(1, len(lines) // 2)
        while size >= 1:
            number = 0
            while number < len(lines):
                candidate = lines[:number] + lines[number + size :]
                if differs(candidate):
                    lines = candidate
                    changed = True
                else:
                    number += size
            size //= 2
        print(f"{len(lines)} lines", flush=True)

    os.remove(trial)
    out = arguments.path + ".small.flick"
    with open(out, "w", encoding="utf-8") as file:
        file.write("\n".join(lines))
    print(out)


if __name__ == "__main__":
    main()
