#!/usr/bin/env python3
"""Испорченные программы: компилятор обязан ответить сообщениями об ошибках, а не упасть.

Берёт файлы Flick (и случайные программы `fuzz.py`), портит их — убирает, повторяет,
переставляет и подменяет токены и строки — и запускает `flick check` (иногда `flick run
--interpreter`). Находка — паника компилятора, «internal compiler error» или зависание проверки.
Испорченная случайная программа, которая всё же собралась, выполняется интерпретатором без
оптимизаций и своим генератором: ответы обязаны совпасть.

    python3 tools/fuzz/mutate.py --flick target/release/flick --count 2000 --out /tmp/mutants
"""

import argparse
import os
import random
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(__file__))
from fuzz import MODES, Generator, run  # noqa: E402

TOKEN = re.compile(r'\$?"(?:[^"\\\n]|\\.)*"|[A-Za-z_][A-Za-z_0-9]*|\d[\d_.xA-Fa-fe]*|\s+|.')
WORDS = [
    "function", "struct", "enum", "let", "var", "mutable", "if", "else", "for", "in", "while",
    "match", "return", "break", "continue", "try", "ok", "error", "region", "parallel", "this",
    "shared", "exclusive", "owned", "realtime", "may_block", "public", "extend", "contract",
    "fulfills", "dynamic", "true", "false", "int32", "uint8", "float32", "index", "Text",
    "Array", "Option", "Result", "void", "constant", "type", "distinct", "resource", "task",
    "hardware", "maximum_iterations", "import", "module", "split", "cleanup", "test",
    "(", ")", "{", "}", "[", "]", "<", ">", ",", ".", "..", "=", "==", "=>", "+", "-", "*", "/",
    "%", "&&", "||", "!", "&", "|", "^", "~", "<<", ":", "0", "1", "255", "1.5", '"x"', '$"{',
    "\n", "_", "x", "T", "Main", "9999999999999999999999", "0x", "'", ";", "\\", " ",
]


def mutate(rng, text):
    tokens = TOKEN.findall(text)
    lines = text.split("\n")
    for _ in range(rng.choice([1, 1, 1, 2, 3, 5])):
        choice = rng.random()
        names = [place for place, token in enumerate(tokens) if token[0].isalpha() or token[0] == "_"]
        numbers = [place for place, token in enumerate(tokens) if token[0].isdigit()]
        if rng.random() < 0.5 and len(names) > 1:
            # Программа остаётся правильной по форме, но не по смыслу: имя заменено
            # другим именем файла, число — другим числом. Так ошибка доходит до проверок
            # имён, типов, памяти и эффектов.
            if numbers and rng.random() < 0.2:
                tokens[rng.choice(numbers)] = rng.choice(["0", "1", "-1", "256", "1.5", "4294967296", "18446744073709551616"])
            else:
                tokens[rng.choice(names)] = tokens[rng.choice(names)]
        elif choice < 0.25 and tokens:
            del tokens[rng.randrange(len(tokens))]
        elif choice < 0.45 and tokens:
            tokens.insert(rng.randrange(len(tokens)), rng.choice(WORDS))
        elif choice < 0.60 and tokens:
            tokens[rng.randrange(len(tokens))] = rng.choice(WORDS)
        elif choice < 0.70 and len(tokens) > 2:
            first, second = rng.randrange(len(tokens)), rng.randrange(len(tokens))
            tokens[first], tokens[second] = tokens[second], tokens[first]
        elif choice < 0.80 and tokens:
            place = rng.randrange(len(tokens))
            tokens.insert(place, tokens[rng.randrange(len(tokens))])
        else:
            # Строки целиком: убрать, повторить, переставить.
            lines = "".join(tokens).split("\n")
            if len(lines) > 2:
                place = rng.randrange(len(lines))
                kind = rng.random()
                if kind < 0.4:
                    del lines[place]
                elif kind < 0.7:
                    lines.insert(rng.randrange(len(lines)), lines[place])
                else:
                    other = rng.randrange(len(lines))
                    lines[place], lines[other] = lines[other], lines[place]
            tokens = TOKEN.findall("\n".join(lines))
    return "".join(tokens)


def sources(root):
    found = []
    for folder in ["examples", "library", "compiler", "tools/fuzz/found"]:
        for base, _, names in os.walk(os.path.join(root, folder)):
            for name in sorted(names):
                if name.endswith(".flick"):
                    path = os.path.join(base, name)
                    if os.path.getsize(path) < 40000:
                        found.append(path)
    return sorted(found)


def check(arguments, files, seed):
    rng = random.Random(seed)
    is_generated = rng.random() < 0.4
    if is_generated:
        text = Generator(seed).program()
    else:
        text = open(rng.choice(files), encoding="utf-8").read()
        # Отдельный файл проверяется сам по себе: модуль — свой.
        text = re.sub(r"^module [\w.]+", "module mutant", text, count=1)
    text = mutate(rng, text)
    path = os.path.join(arguments.out, f"mutant{seed}.flick")
    with open(path, "w", encoding="utf-8") as file:
        file.write(text)
    command = [arguments.flick, "check", path]
    # Запускаются только случайные программы: они ничего не трогают вне себя (примеры
    # пишут файлы, и испорченный пример мог бы записать или удалить не то).
    if is_generated and rng.random() < 0.6:
        command = [arguments.flick, "run", "--interpreter", path]
    try:
        done = subprocess.run(command, capture_output=True, timeout=arguments.timeout)
    except subprocess.TimeoutExpired:
        if command[1] == "run":
            # Испорченный цикл может не кончаться — это не ошибка компилятора.
            os.remove(path)
            return None
        return f"seed {seed}: TIMEOUT {' '.join(command[1:-1])}"
    errors = done.stderr.decode("utf-8", "replace")
    if command[1] == "run" and "error(s)" not in errors and "panicked" not in errors:
        # Испорченная программа собралась: интерпретатор без оптимизаций и свой генератор
        # обязаны ответить одинаково.
        plain = run(arguments.flick, MODES["plain"], path, arguments.timeout)
        own = run(arguments.flick, MODES["own"], path, arguments.timeout)
        if plain != own and "TIMEOUT" not in (plain, own):
            with open(path + ".txt", "w", encoding="utf-8") as file:
                file.write(f"===== plain\n{plain}\n===== own\n{own}\n")
            return f"seed {seed}: differs"
    if "panicked" in errors or "internal compiler error" in errors or done.returncode < 0:
        line = next((line for line in errors.splitlines() if "panicked" in line or "internal" in line), "")
        with open(path + ".txt", "w", encoding="utf-8") as file:
            file.write(errors[-4000:])
        return f"seed {seed}: {' '.join(command[1:-1])}: {line[:160]} (code {done.returncode})"
    os.remove(path)
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--flick", default="target/release/flick")
    parser.add_argument("--count", type=int, default=500)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--out", default="/tmp/flick-mutants")
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 2)
    arguments = parser.parse_args()
    os.makedirs(arguments.out, exist_ok=True)
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
    files = sources(root)
    found = 0
    with ThreadPoolExecutor(arguments.jobs) as pool:
        seeds = range(arguments.seed, arguments.seed + arguments.count)
        for report in pool.map(lambda seed: check(arguments, files, seed), seeds):
            if report:
                found += 1
                print(report, flush=True)
    print(f"{arguments.count} mutants, {found} findings")


if __name__ == "__main__":
    main()
