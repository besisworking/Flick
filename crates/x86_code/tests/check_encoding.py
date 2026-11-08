#!/usr/bin/env python3
"""Сверяет кодирование команд с ассемблером GNU.

Берёт из `tests/encoding.rs` пары «текст команды — ожидаемые байты», собирает каждую
команду через `as` (синтаксис Intel) и сообщает о расхождениях. Нужны `as` и `objcopy`.
Запуск: python3 crates/x86_code/tests/check_encoding.py [--fix]
(`--fix` записывает в тест байты, которые дал `as`).
"""
import os, re, subprocess, sys, tempfile

source_path = os.path.join(os.path.dirname(__file__), "encoding.rs")
source = open(source_path, encoding="utf-8").read()
cases = re.findall(r'^\s*"([^"]+)", "([0-9a-f?]*)", \|a\|', source, re.MULTILINE)

def assemble(text):
    with tempfile.TemporaryDirectory() as folder:
        assembly = os.path.join(folder, "a.s")
        objfile = os.path.join(folder, "a.o")
        binary = os.path.join(folder, "a.bin")
        open(assembly, "w").write(".intel_syntax noprefix\n" + text + "\n")
        subprocess.run(["as", "-o", objfile, assembly], check=True)
        subprocess.run(["objcopy", "-O", "binary", "-j", ".text", objfile, binary], check=True)
        return open(binary, "rb").read().hex()

mismatches = 0
for text, expected in cases:
    actual = assemble(text)
    if actual != expected:
        mismatches += 1
        print(f"{text}: test says {expected}, as says {actual}")
        if "--fix" in sys.argv:
            source = source.replace(f'"{text}", "{expected}",', f'"{text}", "{actual}",', 1)
if "--fix" in sys.argv:
    open(source_path, "w", encoding="utf-8").write(source)
print(f"{len(cases)} instructions, {mismatches} differ from as")
sys.exit(1 if mismatches and "--fix" not in sys.argv else 0)
