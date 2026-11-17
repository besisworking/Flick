#!/bin/bash
# Машинный код своего генератора текстом:
#   tools/dev/dump-code.sh <путь> <модуль.Функция> [аргументы…]
# Собирает программу для запуска этой функции, запускает её и печатает дизассемблер всего
# кода (функция — в начале; встроенные в неё — внутри). Функции нужен запуск без региона в
# параметрах: для ядра с регионом напишите рядом обёртку, которая создаёт регион сама.
root=$(cd "$(dirname "$0")/../.." && pwd)
flick=${FLICK:-${CARGO_TARGET_DIR:-$root/target}/release/flick}
code=$(mktemp)
path=$1
shift
FLICK_OWN_CODE_DUMP="$code" "$flick" run "$path" "$@" > /dev/null || exit 1
objdump -D -b binary -m i386:x86-64 "$code"
rm -f "$code"
