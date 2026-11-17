#!/bin/bash
# Сколько кода на Flick в репозитории — измеритель удобства языка (план, раздел 3):
#   tools/dev/measure-code.sh
# По папкам: файлы, строки, строки кода (не пустые и не комментарии), токены кода (лексер
# Flick, без переводов строк и комментариев) и байты. Один и тот же код после правок языка
# должен становиться короче; сравнивать с числами в журнале плана.
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root" || exit 1
flick=${FLICK:-${CARGO_TARGET_DIR:-$root/target}/release/flick}
printf "%-10s %6s %8s %10s %9s %9s\n" folder files lines code-lines tokens bytes
for folder in library compiler examples tools; do
    files=$(find "$folder" -name '*.flick' | sort)
    count=$(echo "$files" | wc -l)
    lines=$(cat $files | wc -l)
    code=$(cat $files | grep -cvE '^\s*(//.*)?$')
    bytes=$(cat $files | wc -c)
    tokens=0
    for file in $files; do
        tokens=$((tokens + $("$flick" tokens "$file" | grep -cvE '^ *[0-9]+:[0-9]+ +(Newline|DocumentationComment|EndOfFile)\b')))
    done
    printf "%-10s %6d %8d %10d %9d %9d\n" "$folder" "$count" "$lines" "$code" "$tokens" "$bytes"
done
