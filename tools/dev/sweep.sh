#!/bin/bash
# Время задачи при разных сдвигах кода в памяти:
#   tools/dev/sweep.sh <файл.flick> <часть имени задачи benchmark>
# Один и тот же цикл отличается на 1–2% (с предсказателем переходов — до 8%) только из-за
# адреса кода, поэтому правки генератора сравнивают по среднему и лучшему из восьми сдвигов
# (`FLICK_OWN_CODE_SHIFT` сдвигает начало каждой функции на N байт).
root=$(cd "$(dirname "$0")/../.." && pwd)
flick=${FLICK:-${CARGO_TARGET_DIR:-$root/target}/release/flick}
pin=""
if command -v taskset > /dev/null && [ "$(nproc)" -gt 1 ]; then
    pin="taskset -c 1"
fi
for shift in 0 8 16 24 32 40 48 56; do
    FLICK_OWN_CODE_SHIFT=$shift $pin "$flick" benchmark "$1" "$2" 2>&1 | grep -E "$2" | sed -E 's/.*best ([0-9.]+) (ms|µs).*/\1/'
done | awk '{ sum += $1; if (min == "" || $1 < min) min = $1; if ($1 > max) max = $1; printf "%s ", $1 } END { printf "| mean %.3f min %.3f max %.3f\n", sum / NR, min, max }'
