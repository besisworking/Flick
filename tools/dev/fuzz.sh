#!/bin/bash
# Фаззер случайных программ со строгой сверкой регистров своего генератора:
#   tools/dev/fuzz.sh [число программ = 1500] [семя = по времени]
# Собирает `flick` (release), берёт его копию (сборка во время прогона не мешает) и гонит
# `tools/fuzz/fuzz.py`: каждая программа идёт интерпретатором без оптимизаций и с ними,
# Cranelift и своим генератором — ответы обязаны совпасть. Находки лежат в папке вывода.
# Находку сначала уменьшить (`tools/fuzz/reduce.py`), положить в `tools/fuzz/found/`
# (программа и её `.expected`) и только потом чинить.
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root" || exit 1
count=${1:-1500}
seed=${2:-$(date +%s)}
out=${FLICK_FUZZ_OUT:-$(mktemp -d)}
cargo build --release -q -p driver || exit 1
cp "${CARGO_TARGET_DIR:-$root/target}/release/flick" "$out/flick-fuzz" || exit 1
FLICK_STRICT_REGISTERS=1 python3 tools/fuzz/fuzz.py --flick "$out/flick-fuzz" --count "$count" --seed "$seed" --out "$out/cases" | tail -5
echo "seed $seed; findings (if any) are in $out/cases"
