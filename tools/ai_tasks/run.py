#!/usr/bin/env python3
# Замер «ИИ пишет на Flick» (пакет 1.4 плана).
#
#   python tools/ai_tasks/run.py --reference            самопроверка: образцовые решения
#                                                       проходят flick check и flick test
#   python tools/ai_tasks/run.py --model <имя модели>   прогон подопытной модели
#
# Подопытная модель получает только карточку языка и условие задачи, до двух кругов
# исправления по `flick check --json`. Считаем: компилируется с первой попытки; проходит
# проверки; круги; токены ответа; частоты кодов ошибок. Запуск подопытных — только
# с явного «да» автора в той сессии (правило плана). API — любой OpenAI-совместимый
# (облачный или локальный): адрес в AI_API_URL, ключ в AI_API_KEY.
import argparse
import collections
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import urllib.request

sys.stdout.reconfigure(encoding="utf-8")

ROOT = pathlib.Path(__file__).resolve().parents[2]
TASKS_FILE = ROOT / "tools" / "ai_tasks" / "tasks.md"
CARD_FILE = ROOT / "docs" / "flick-card.md"


def parse_tasks():
    """Задачи из tasks.md: номер, имя, условие, проверки, образцовое решение."""
    text = TASKS_FILE.read_text(encoding="utf-8")
    tasks = []
    for section in re.finditer(r"^## (\d+) (\w+)\n(.*?)(?=^## \d+ |\Z)", text, re.S | re.M):
        number, name, body = section.groups()
        tests = re.search(r"```flick tests\n(.*?)```", body, re.S)
        solution = re.search(r"```flick solution\n(.*?)```", body, re.S)
        if not tests or not solution:
            raise SystemExit(f"задача {number} {name}: нет блока tests или solution")
        tasks.append({
            "id": int(number),
            "name": name,
            "prompt": body[: tests.start()].strip(),
            "tests": tests.group(1),
            "solution": solution.group(1),
        })
    return tasks


def write_program(folder, code):
    """Файлы ответа: строка `// file: имя.flick` начинает следующий файл."""
    name = "main.flick"
    lines = []
    written = []
    for line in code.splitlines():
        if line.startswith("// file: "):
            if lines:
                (folder / name).write_text("\n".join(lines) + "\n", encoding="utf-8")
                written.append(name)
            name = line[len("// file: "):].strip()
            lines = []
        else:
            lines.append(line)
    (folder / name).write_text("\n".join(lines) + "\n", encoding="utf-8")
    written.append(name)
    return written


def run_flick(flick, folder, arguments):
    result = subprocess.run(
        [str(flick), *arguments, str(folder)],
        capture_output=True, text=True, encoding="utf-8", timeout=600,
    )
    return result.stdout, result.stderr, result.returncode


def check_report(flick, folder):
    stdout, stderr, _ = run_flick(flick, folder, ["check", "--json"])
    try:
        return json.loads(stdout)
    except json.JSONDecodeError:
        return {"errors": 1, "warnings": 0, "diagnostics": [],
                "parse_failure": stdout + stderr}


def flick_blocks(answer):
    return re.findall(r"```flick\n(.*?)```", answer, re.S)


def reference_mode(tasks, flick, interpreter):
    """Самопроверка задач: образцовое решение + проверки проходят."""
    failures = []
    for task in tasks:
        with tempfile.TemporaryDirectory(prefix="flick-ai-ref-") as temporary:
            folder = pathlib.Path(temporary) / "program"
            folder.mkdir()
            write_program(folder, task["solution"])
            (folder / "tests.flick").write_text(task["tests"], encoding="utf-8")
            _, errors, status = run_flick(flick, folder, ["check"])
            if status != 0:
                failures.append(f"{task['id']:02d} {task['name']}: check:\n{errors}")
                continue
            arguments = ["test", "--interpreter"] if interpreter else ["test"]
            output, errors, status = run_flick(flick, folder, arguments)
            if status != 0:
                failures.append(f"{task['id']:02d} {task['name']}: test:\n{output}\n{errors}")
                continue
            print(f"{task['id']:02d} {task['name']}: ok")
    if failures:
        print("\n".join(failures))
        raise SystemExit(f"провалено задач: {len(failures)}")
    print(f"все {len(tasks)} задач прошли самопроверку")


def answers_mode(tasks, flick, answers_folder, model_name):
    """Прогон готовых ответов из папки: подопытный — модель сессии, а не API.

    Папка answers_folder содержит подпапки `01`…`40` с файлами `.flick`. Круги исправления
    записываются вручную в `NN/rounds.txt` (число кругов, по умолчанию 0): исполнитель
    правит ответ и перезапускает замер. Токены ответа в этом режиме не измеряются.
    """
    answers_folder = pathlib.Path(answers_folder)
    results = []
    first_error_codes = collections.Counter()
    for task in tasks:
        task_folder = answers_folder / f"{task['id']:02d}"
        if not task_folder.is_dir():
            raise SystemExit(f"нет ответа: {task_folder}")
        rounds_file = task_folder / "rounds.txt"
        rounds = int(rounds_file.read_text(encoding="utf-8").strip()) if rounds_file.exists() else 0
        record = {"id": task["id"], "name": task["name"], "first_try": False,
                  "passed": False, "rounds": rounds, "output_tokens": None, "first_codes": []}
        with tempfile.TemporaryDirectory(prefix="flick-ai-ans-") as temporary:
            folder = pathlib.Path(temporary) / "program"
            folder.mkdir()
            for source in sorted(task_folder.glob("*.flick")):
                (folder / source.name).write_text(source.read_text(encoding="utf-8"),
                                                  encoding="utf-8")
            report = check_report(flick, folder)
            codes = [message["code"] for message in report.get("diagnostics", [])
                     if message.get("severity") == "error"]
            record["first_try"] = report.get("errors", 1) == 0 and rounds == 0
            record["first_codes"] = codes
            first_error_codes.update(codes)
            if report.get("errors", 1) == 0:
                (folder / "tests.flick").write_text(task["tests"], encoding="utf-8")
                output, errors, status = run_flick(flick, folder, ["test"])
                record["passed"] = status == 0
                if status != 0:
                    record["test_output"] = (output + errors)[-2000:]
        results.append(record)
        print(f"{task['id']:02d} {task['name']}: first_try={record['first_try']} "
              f"passed={record['passed']} rounds={rounds}", flush=True)
    save_results(results, first_error_codes, model_name)


def ask_model(system, messages, model):
    """Запрос к любому OpenAI-совместимому API (адрес — AI_API_URL, ключ — AI_API_KEY)."""
    payload = {"model": model, "max_tokens": 4096, "temperature": 0,
               "messages": [{"role": "system", "content": system}, *messages]}
    request = urllib.request.Request(
        os.environ["AI_API_URL"],
        data=json.dumps(payload).encode("utf-8"),
        headers={"content-type": "application/json",
                 "authorization": "Bearer " + os.environ["AI_API_KEY"]},
    )
    timeout = int(os.environ.get("AI_API_TIMEOUT", "600"))
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return json.load(response)


def model_mode(tasks, flick, model):
    if "AI_API_KEY" not in os.environ or "AI_API_URL" not in os.environ:
        raise SystemExit("нет доступа к API: задайте AI_API_URL (OpenAI-совместимый "
                         "адрес chat/completions) и AI_API_KEY")
    card = CARD_FILE.read_text(encoding="utf-8")
    instruction = (
        "\n\nОтветь только файлами программы в блоках ```flick. "
        "Модуль — `answer`. Несколько файлов разделяй строкой `// file: имя.flick` "
        "внутри блока. Пояснений не нужно."
    )
    results = []
    first_error_codes = collections.Counter()
    for task in tasks:
        print(f"{task['id']:02d} {task['name']} ...", flush=True)
        record = {"id": task["id"], "name": task["name"], "first_try": False,
                  "passed": False, "rounds": 0, "output_tokens": 0, "first_codes": []}
        messages = [{"role": "user", "content": task["prompt"] + instruction}]
        with tempfile.TemporaryDirectory(prefix="flick-ai-run-") as temporary:
            folder = pathlib.Path(temporary) / "program"
            folder.mkdir()
            for round_number in range(3):  # первая попытка + до двух кругов исправления
                try:
                    answer = ask_model(card, messages, model)
                except Exception as error:  # сбой сети записываем и идём дальше
                    record["api_error"] = str(error)
                    break
                record["output_tokens"] += answer.get("usage", {}).get("completion_tokens", 0)
                text = answer["choices"][0]["message"]["content"] or ""
                blocks = flick_blocks(text)
                if not blocks:
                    record["no_code"] = True
                    break
                for old in folder.glob("*.flick"):
                    old.unlink()
                write_program(folder, "\n".join(blocks))
                report = check_report(flick, folder)
                codes = [message["code"] for message in report.get("diagnostics", [])
                         if message.get("severity") == "error"]
                if round_number == 0:
                    record["first_try"] = report.get("errors", 1) == 0
                    record["first_codes"] = codes
                    first_error_codes.update(codes)
                if report.get("errors", 1) == 0:
                    break
                record["rounds"] = round_number + 1
                messages.append({"role": "assistant", "content": text})
                messages.append({"role": "user", "content":
                                 "Компилятор нашёл ошибки. Исправь программу и снова пришли "
                                 "все файлы целиком в блоках ```flick.\n\n"
                                 + json.dumps(report, ensure_ascii=False)})
            if not record.get("no_code") and not record.get("api_error"):
                (folder / "tests.flick").write_text(task["tests"], encoding="utf-8")
                output, errors, status = run_flick(flick, folder, ["test"])
                record["passed"] = status == 0
                if status != 0:
                    record["test_output"] = (output + errors)[-2000:]
        results.append(record)
        print(f"   first_try={record['first_try']} passed={record['passed']} "
              f"rounds={record['rounds']} tokens={record['output_tokens']}", flush=True)
    save_results(results, first_error_codes, model)


def save_results(results, first_error_codes, model):
    folder = ROOT / "tools" / "ai_tasks" / "results"
    folder.mkdir(exist_ok=True)
    stamp = time.strftime("%Y-%m-%d")
    name = f"{stamp}-{re.sub(r'[^a-zA-Z0-9.-]', '_', model)}"
    summary = {
        "model": model, "date": stamp, "tasks": len(results),
        "first_try": sum(1 for r in results if r["first_try"]),
        "passed": sum(1 for r in results if r["passed"]),
        "average_rounds": sum(r["rounds"] for r in results) / max(len(results), 1),
        "output_tokens": (sum(r["output_tokens"] for r in results)
                          if all(r["output_tokens"] is not None for r in results) else None),
        "first_error_codes": dict(first_error_codes.most_common()),
    }
    (folder / f"{name}.json").write_text(
        json.dumps({"summary": summary, "results": results}, ensure_ascii=False, indent=2),
        encoding="utf-8")
    lines = [f"# Замер {stamp}: {model}", "",
             f"- задач: {summary['tasks']}",
             f"- компилируется с первой попытки: {summary['first_try']}",
             f"- проходит проверки: {summary['passed']}",
             f"- среднее число кругов исправления: {summary['average_rounds']:.2f}",
             (f"- токенов ответа всего: {summary['output_tokens']}"
              if summary["output_tokens"] is not None
              else "- токены ответа: не измерялись (подопытный — модель сессии)"), "",
             "## Частые коды ошибок первой попытки", ""]
    lines += [f"- `{code}`: {count}" for code, count in first_error_codes.most_common()]
    (folder / f"{name}.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(json.dumps(summary, ensure_ascii=False, indent=2))


def main():
    parser = argparse.ArgumentParser(description="замер «ИИ пишет на Flick»")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--reference", action="store_true", help="самопроверка образцовых решений")
    mode.add_argument("--model", help="имя подопытной модели (OpenAI-совместимый API)")
    mode.add_argument("--answers", help="папка готовых ответов NN/*.flick (подопытный — модель сессии)")
    parser.add_argument("--model-name", default="self",
                        help="имя подопытного для отчёта в режиме --answers")
    parser.add_argument("--flick", default=str(ROOT / "target" / "release" / "flick.exe"))
    parser.add_argument("--interpreter", action="store_true",
                        help="самопроверка только интерпретатором")
    parser.add_argument("--only", type=int, help="одна задача по номеру")
    parser.add_argument("--limit", type=int, help="первые N задач")
    arguments = parser.parse_args()
    tasks = parse_tasks()
    if arguments.only is not None:
        tasks = [task for task in tasks if task["id"] == arguments.only]
    if arguments.limit is not None:
        tasks = tasks[: arguments.limit]
    flick = pathlib.Path(arguments.flick)
    if not flick.exists():
        raise SystemExit(f"нет компилятора: {flick} (cargo build --release -p driver)")
    if arguments.reference:
        reference_mode(tasks, flick, arguments.interpreter)
    elif arguments.answers:
        answers_mode(tasks, flick, arguments.answers, arguments.model_name)
    else:
        model_mode(tasks, flick, arguments.model)


if __name__ == "__main__":
    main()