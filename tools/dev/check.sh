#!/bin/bash
# Проверка перед коммитом: формат, clippy без замечаний, все тесты.
#   tools/dev/check.sh
# Код выхода не 0 при любой ошибке. Первый запуск в новой копии собирает всё (несколько минут).
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root" || exit 1
cargo fmt || exit 1
lint=$(cargo clippy --all-targets 2>&1 | grep -E "^(warning|error)" -A6)
if [ -n "$lint" ]; then
    echo "CLIPPY:"
    echo "$lint" | head -40
    exit 1
fi
# Среда готовых программ без компилятора (`native_execution` без возможности `compiler`);
# своя папка сборки, чтобы два набора возможностей не пересобирали друг друга.
runtime_target="${CARGO_TARGET_DIR:-$root/target}-runtime"
lint=$(CARGO_TARGET_DIR="$runtime_target" cargo clippy -p native_execution --no-default-features --all-targets 2>&1 | grep -E "^(warning|error)" -A6)
if [ -n "$lint" ]; then
    echo "CLIPPY (no compiler):"
    echo "$lint" | head -20
    exit 1
fi
out=$(cargo test 2>&1)
if echo "$out" | grep -qE "FAILED|panicked|^error"; then
    echo "$out" | grep -E "FAILED|panicked|^error" -A4 | head -40
    exit 1
fi
echo "$out" | grep -E "test result" | awk '{ passed += $4 } END { print "all tests pass:", passed }'
