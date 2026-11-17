#!/bin/bash
# Скорость Flick против C на 14 ядрах (`tools/compare/kernels.c` и `kernels.flick`):
#   tools/dev/kernels.sh          таблица, среднее геометрическое и сравнение с базовой линией
#   tools/dev/kernels.sh --save   записать текущие числа базовой линией
# C собирается `clang -O3 -march=x86-64-v3 -ffp-contract=off` (те же правила дробных чисел,
# что у Flick). Отношение больше 1 — Flick медленнее.
#
# Облачная машина бывает в двух состояниях скорости (разница до 25%, меняется за секунды),
# поэтому каждое ядро мерится парой «C и сразу Flick», пять кругов, и берётся медиана
# отношений пары: состояние машины в паре одно и то же. Идёт около трёх минут. Отличие от
# базовой линии меньше 7% — не событие; заметное отличие стоит перепроверить вторым запуском.
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root" || exit 1
flick=${FLICK:-${CARGO_TARGET_DIR:-$root/target}/release/flick}
work=$(mktemp -d)
clang -O3 -march=x86-64-v3 -ffp-contract=off -o "$work/kernels_c" tools/compare/kernels.c -lm || exit 1
python3 - "$work/kernels_c" "$flick" tools/compare/kernels-baseline.txt "${FLICK_KERNEL_ROUNDS:-5}" "$1" <<'PYTHON'
import math
import os
import re
import shutil
import statistics
import subprocess
import sys

c_program, flick, baseline_path, rounds = sys.argv[1:5]
option = sys.argv[5] if len(sys.argv) > 5 else ""
# Имя ядра в C и имя его задачи `benchmark` во Flick.
KERNELS = [
    ("Sieve", "SieveOfPrimes"),
    ("MatrixProduct", "MatrixProducts"),
    ("Bodies", "BodySteps"),
    ("Fibonacci", "FibonacciCalls"),
    ("HashTable", "HashTables"),
    ("TextScan", "TextScans"),
    ("BinarySearch", "BinarySearches"),
    ("QuickSort", "QuickSorts"),
    ("Collatz", "CollatzChains"),
    ("BitMix", "BitMixes"),
    ("FloatArrays", "FloatArraySums"),
    ("Life", "LifeGenerations"),
    ("VirtualMachine", "VirtualMachines"),
    ("Tree", "TreeNodes"),
]


# Оба — на одном и том же ядре процессора: переезды между ядрами добавляют разброс.
PIN = ["taskset", "-c", "1"] if shutil.which("taskset") and (os.cpu_count() or 1) > 1 else []


def c_time(name):
    output = subprocess.run(PIN + [c_program, name], capture_output=True, text=True, check=True).stdout
    return float(output.split()[1])


def flick_time(name):
    output = subprocess.run(
        PIN + [flick, "benchmark", "tools/compare/kernels.flick", "kernels." + name],
        capture_output=True,
        text=True,
    )
    found = re.search(r"best ([0-9.]+) (ms|µs)", output.stdout + output.stderr)
    if not found:
        sys.exit(f"no time for {name}:\n{output.stdout}{output.stderr}")
    return float(found.group(1)) * (1.0 if found.group(2) == "ms" else 0.001)


results = {name: [] for name, _ in KERNELS}
for _ in range(int(rounds)):
    for name, benchmark in KERNELS:
        results[name].append((c_time(name), flick_time(benchmark)))
baseline = {}
try:
    for line in open(baseline_path, encoding="utf-8"):
        parts = line.split()
        if len(parts) >= 2 and not line.startswith("#"):
            baseline[parts[0]] = float(parts[1])
except FileNotFoundError:
    pass
rows = []
for name, _ in KERNELS:
    pairs = results[name]
    ratio = statistics.median(flick_best / c_best for c_best, flick_best in pairs)
    rows.append((name, min(c for c, _ in pairs), min(f for _, f in pairs), ratio))
mean = math.exp(sum(math.log(ratio) for _, _, _, ratio in rows) / len(rows))
print(f"{'kernel':16s} {'C, ms':>8s} {'Flick, ms':>10s} {'Flick/C':>8s}  baseline")
for name, c_best, flick_best, ratio in rows:
    note = ""
    if name in baseline:
        change = ratio / baseline[name]
        note = f"{baseline[name]:.2f}"
        if change > 1.07:
            note += f"  WORSE by {100 * (change - 1):.0f}%"
        elif change < 0.93:
            note += f"  better by {100 * (1 - change):.0f}%"
    print(f"{name:16s} {c_best:8.3f} {flick_best:10.3f} {ratio:8.2f}  {note}")
old_mean = baseline.get("GEOMETRIC_MEAN")
print(f"{'geometric mean':16s} {'':8s} {'':10s} {mean:8.2f}  {old_mean if old_mean else ''}")
if option == "--save":
    with open(baseline_path, "w", encoding="utf-8") as out:
        out.write("# Базовая линия `tools/dev/kernels.sh`: ядро, отношение Flick/C (медиана пар),\n")
        out.write("# лучшее время C и Flick в мс.\n")
        for name, c_best, flick_best, ratio in rows:
            out.write(f"{name} {ratio:.3f} {c_best:.3f} {flick_best:.3f}\n")
        out.write(f"GEOMETRIC_MEAN {mean:.3f}\n")
    print("saved:", baseline_path)
PYTHON
status=$?
rm -rf "$work"
exit $status
