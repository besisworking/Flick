#!/usr/bin/env python3
"""Дизассемблер с числом исполнений у каждой команды: см. `costs.py` рядом.

    python3 tools/dev/callgrind/annotate.py code.asm costs.txt annotated.asm
"""

import re
import sys

costs = {}
for line in open(sys.argv[2]):
    address, cost = line.split()
    costs[int(address, 16)] = int(cost)
total = sum(costs.values()) or 1
lines = []
for line in open(sys.argv[1]):
    found = re.match(r"\s*([0-9a-f]+):\t", line)
    if found:
        cost = costs.get(int(found.group(1), 16), 0)
        lines.append("%10d %5.2f%% %s" % (cost, 100.0 * cost / total, line.rstrip()))
    else:
        lines.append(" " * 18 + line.rstrip())
with open(sys.argv[3], "w") as out:
    out.write("\n".join(lines))
