#!/usr/bin/env bash
# Сравнение скорости Flick с другими языками на одних и тех же задачах (одинаковые
# алгоритмы и ответы). Каждый способ печатает «задача лучшее медиана ответ» в мс.
#   tools/compare/run.sh [папка для сборки]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
repository="$(cd "$here/../.." && pwd)"
build="${1:-$(mktemp -d)}"
mkdir -p "$build"
flick="$repository/target/release/flick"

flick_times() {
    "$flick" benchmark "$@" "$here/compare.flick" 2>&1 | awk '
        /MandelbrotSet/ {name="Mandelbrot"} /ProjectileSteps/ {name="Projectiles"}
        /HeapSorting/ {name="Sorting"} /ByteChecksums/ {name="Checksums"}
        /best/ {print name, $5, $8, "-"}'
}

run() {
    local title="$1"
    shift
    echo "## $title"
    "$@" 2>&1 | grep -v JAVA_TOOL_OPTIONS
}

if command -v cargo >/dev/null; then
    (cd "$repository" && cargo build --release -q -p driver)
fi
echo "answers: $("$flick" run "$here/compare.flick" | tr '\n' ' ')"
run "Flick (own code)" flick_times
run "Flick (Cranelift)" flick_times --cranelift

gcc -O2 -o "$build/c_gcc" "$here/compare.c"
run "C gcc -O2" "$build/c_gcc"
clang -O3 -march=x86-64-v3 -ffp-contract=off -o "$build/c_clang" "$here/compare.c"
run "C clang -O3 AVX2" "$build/c_clang"
rustc -C opt-level=3 -C target-cpu=x86-64-v3 -o "$build/rust" "$here/compare.rs"
run "Rust -O AVX2" "$build/rust"
(cd "$build" && cp "$here/compare.go" . && go build -o go_compare compare.go)
run "Go" "$build/go_compare"
mkdir -p "$build/java" && javac -d "$build/java" "$here/Compare.java" 2>&1 | grep -v JAVA_TOOL_OPTIONS || true
run "Java" java -cp "$build/java" Compare
run "JavaScript (Node)" node "$here/compare.js"
run "Python" python3 "$here/compare.py"
