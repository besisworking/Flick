#!/bin/bash
# Коммит и отправка только после успешной проверки:
#   tools/dev/commit.sh "текст коммита"
# Подпись (строки в конце текста коммита) берётся из переменной FLICK_COMMIT_TRAILER, если
# она задана. Пока скрипт идёт, файлы репозитория не менять: он делает `git add -A`.
root=$(cd "$(dirname "$0")/../.." && pwd)
if [ -z "$1" ]; then
    echo "usage: tools/dev/commit.sh \"message\""
    exit 1
fi
log=$(mktemp)
"$root/tools/dev/check.sh" > "$log" 2>&1
status=$?
tail -12 "$log"
rm -f "$log"
if [ $status -ne 0 ]; then
    echo "NOT COMMITTED"
    exit 1
fi
cd "$root" || exit 1
message="$1"
if [ -n "$FLICK_COMMIT_TRAILER" ]; then
    message="$message

$FLICK_COMMIT_TRAILER"
fi
git add -A
git commit -q -m "$message" || exit 1
git push -q origin HEAD 2>&1 | grep -v "moved\|new location\|\.git$" | tail -2
git log --oneline -1
