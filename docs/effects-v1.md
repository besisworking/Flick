# Flick: проверка эффектов v1

Статус: составлено по рекомендациям архитектора в автономном режиме; **ждёт подтверждения
автора** (см. `open-questions.md`). Реализация: `crates/effect_checking`,
тесты: `crates/effect_checking/src/tests.rs`.

Эффекты — первая из пяти ключевых идей устава: функция заявляет, что ей разрешено,
а компилятор проверяет это по всему графу вызовов. Гарантируется структурная ограниченность,
а не точное число наносекунд.

## 1. Эффекты

Пишутся перед `function` или `task`, в любом порядке:

```
public realtime function Vector3 Scaled(this, float32 factor)
may_block function Result<Level, LoadError> LoadLevel(Path path)
realtime touches_hardware function void Acknowledge()
compile_time function int32 TableSize()
interrupt_handler touches_hardware function void OnDevice()
```

| Эффект | Обещание | Что проверяется |
|---|---|---|
| `realtime` | Работает ограниченное время, никогда не ждёт | Вызывает только `realtime`; `while` только с `maximum_iterations`; без `loop`; без рекурсии |
| `interrupt_handler` | Обработчик прерывания | Те же правила, что у `realtime` |
| `may_block` | Может ждать (блокировки, ввод-вывод) | Кто вызывает такую функцию, тоже помечен `may_block` |
| `touches_hardware` | Работает с железом | Есть блок `hardware` или вызов такой функции; вызывающие тоже помечены |
| `compile_time` | Может выполнить компилятор | Вызывает только `compile_time`; без `hardware` |

## 2. Правила

1. **`realtime` вызывает только `realtime`.** Иначе граница времени теряется. Встроенные методы
   (`int64.From`, `WrappingAdd` и другие) короткие и разрешены везде.
2. **В `realtime` циклы ограничены:** `for` по массиву или диапазону, `while` с
   `maximum_iterations`. Бесконечный `loop` и `while` без границы — ошибки.
3. **В `realtime` нет рекурсии**, даже через другие функции (`Ping` → `Pong` → `Ping`):
   глубина стека была бы не ограничена. Компилятор ищет циклы в графе вызовов.
4. **Ожидание видно в тексте.** Вызов `may_block`-функции требует `may_block` у вызывающей.
   Встроенные методы `may_block`: вывод `Console.Print` и `Console.PrintLine`. Остальные
   встроенные методы (математика, регистры, `Processor`) короткие и разрешены везде.
   Из `realtime` такой вызов невозможен — работу передают через очередь.
5. **Доступ к железу виден в тексте.** Блок `hardware` и вызов `touches_hardware`-функции
   требуют `touches_hardware`. Блок `hardware` требует ещё и манифеста `hardware_permissions`
   в модуле.
6. **`compile_time`** вызывает только `compile_time`-функции. Значение константы вычисляет
   компилятор (интерпретатором, один раз), поэтому константа тоже может вызывать только их. Функцию `compile_time` можно
   вызывать и во время работы программы.
7. **Несовместимые пары:** `realtime` + `may_block`, `interrupt_handler` + `may_block`,
   `compile_time` + `may_block` / `touches_hardware` / `interrupt_handler`.

## 3. Пока не проверяется

- Выделение памяти в `realtime` (правило G модели памяти) — вместе с регионами.
- Соответствие операций в `hardware` конкретным разрешениям манифеста — вместе с MMIO и
  ассемблерными вставками.
- Мьютексы и атомарные операции (`concurrency_primitives`) — вместе с библиотекой параллелизма.
