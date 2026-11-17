#!/usr/bin/env python3
"""Сколько команд процессора выполнено в каждом месте своего машинного кода (по callgrind).

Как найти, на что уходит время программы (счёт команд, а не времени — без шума):

    FLICK_OWN_CODE_DUMP=code.bin flick build -o program <путь>     # код программы в файл
    valgrind --tool=callgrind --dump-instr=yes --callgrind-out-file=cg.out ./program
    callgrind_annotate cg.out | grep "???:0x" | head               # адрес начала кода программы
    objdump -D -b binary -m i386:x86-64 code.bin > code.asm
    python3 tools/dev/callgrind/costs.py cg.out <адрес начала, hex> <размер code.bin> costs.txt
    python3 tools/dev/callgrind/annotate.py code.asm costs.txt annotated.asm

`annotated.asm` — дизассемблер, где у каждой команды стоит число исполнений и доля от всех.
"""

import collections
import re
import sys

costs = collections.Counter()
function_names = {}
last_address = 0
is_call_line = False
for line in open(sys.argv[1]):
    line = line.rstrip("\n")
    if not line or line.startswith("#"):
        continue
    if line.startswith("fn="):
        found = re.match(r"fn=\((\d+)\)(?: (.*))?", line)
        if found and found.group(2):
            function_names[found.group(1)] = found.group(2)
        continue
    if line.startswith("calls="):
        is_call_line = True
        continue
    if re.match(r"^[a-z]+=", line) or ":" in line.split()[0]:
        continue
    parts = line.split()
    position = parts[0]
    if position.startswith("0x"):
        address = int(position, 16)
    elif position.startswith("+"):
        address = last_address + int(position[1:])
    elif position.startswith("-"):
        address = last_address - int(position[1:])
    elif position == "*":
        address = last_address
    else:
        continue
    last_address = address
    if is_call_line:
        # Строка после `calls=` — цена вызова вместе с вызванным, а не самой команды.
        is_call_line = False
        continue
    if len(parts) >= 3:
        costs[address] += int(parts[2])
base = int(sys.argv[2], 16)
size = int(sys.argv[3]) if len(sys.argv) > 3 else 1 << 20
print("instructions executed in the code:", sum(cost for address, cost in costs.items() if base <= address < base + size))
if len(sys.argv) > 4:
    with open(sys.argv[4], "w") as out:
        for address, cost in sorted(costs.items()):
            if base <= address < base + size:
                out.write("%x %d\n" % (address - base, cost))
