# Синтаксис Flick, версия 1.1

Статус: заменён версией 1.2 (`syntax-v1.2.md`, волна 2). Оставлен для истории.

Статус: утверждён автором проекта. Заменяет версию 1.0. Изменения: условия в скобках, комментарии `//`, тип перед именем без двоеточия, схема C для различения типов и функций. Примеры остаются эскизами до появления формальной грамматики.

Правила именования и оформления из этого документа заменяют стиль примеров в ранних документах (устав, модель памяти, система типов).

## Оформление

- **Фигурные скобки блока всегда с новой строки**, на уровне объемлющей конструкции. Содержимое сдвинуто на 4 пробела, табуляций нет.
- **Скобки обязательны всегда**, даже вокруг одной команды. `else` пишется с новой строки.
- **Условия в круглых скобках:** `if (...)`, `for (...)`, `while (...)`, `match (...)`.
- **Без точек с запятой:** команда заканчивается концом строки.
- **Комментарии:** `//` обычный, `///` документирующий. Блочных `/* */` нет.
- **Один стиль механически:** `flick format` приводит любой файл к единому виду, а нарушение правил именования — ошибка компилятора (см. `names-v1.md`).
- **Цикл `while` в `realtime`** только с `maximum_iterations`. Бесконечный `loop` запрещён.

## Объявления: тип перед именем

Тип всегда пишется перед именем, без двоеточия: параметры, переменные, поля структур и полей регистров. Возвращаемый тип стоит после слова `function`.

```
function float32 Length(vector3_float32 value)
function void Reset(exclusive Counter counter)
```

- Для функции без результата используется `void`.
- Перед типом параметра можно указать способ передачи: `shared` (только чтение), `exclusive` (изменение, один писатель), `owned` (передача во владение).
- **Без пометки параметр считается `shared`.** Компилятор сам решает, как передать его эффективнее (малые значения в регистрах).
- В вызове функции именованные аргументы пишутся через двоеточие: `Modify(enable: true)`.

## Переменные

| Запись | Смысл |
|---|---|
| `let x = 5` | неизменяемая, тип выводится |
| `var x = 5` | изменяемая, тип выводится |
| `int32 x = 5` | неизменяемая, тип явный |
| `mutable int32 x = 5` | изменяемая, тип явный |

## Именование

| Что | Стиль | Примеры |
|---|---|---|
| Ключевые слова, эффекты, встроенные типы | строчные, слова через `_` | `function`, `realtime`, `may_block`, `int32`, `vector3_float32` |
| Типы (struct, enum, distinct, контракты) | PascalCase, существительные | `Projectile`, `InputEvent`, `Nanoseconds` |
| Функции и методы | PascalCase, начинаются с глагола | `AdvanceProjectiles`, `OpenFile`, `AddWrapping` |
| Константы | PascalCase | `SupportedFormatVersion` |
| Варианты `enum` | PascalCase | `KeyPressed`, `WindowLostFocus` |
| Переменные, параметры, поля | camelCase | `elapsedSeconds`, `remainingLifetimeSeconds` |
| Модули | строчные через точку | `game.simulation` |

Принцип: **строчные слова с `_` принадлежат языку, CamelCase принадлежит вам и библиотеке.**

### Схема C: как отличить тип от функции

- **После имени типа никогда не стоит круглая скобка.** После имени функции она стоит всегда (вызов или объявление).
- Значения типов создаются фигурными скобками, **прикреплёнными к имени типа**: `Microseconds{500}`, `Projectile{position: origin, velocity: direction, remainingLifetimeSeconds: 2.0}`.
- Блок кода открывается скобкой, которая **всегда первая на строке**. Литерал значения всегда прикреплён к имени типа. Так они не путаются.
- Варианты `enum` с данными вызываются как функции (`LoadError.UnsupportedVersion(version)`), это единственное исключение, и оно естественно: вариант это конструктор.
- Константы отличаются от типов позицией: тип стоит там, где ожидается тип (перед именем, внутри `<>`).
- Подсветку, различающую типы и функции, мы закладываем в инструменты Flick.

## Пример 1: обновление снарядов

```
module game.simulation

import engine.collections.Array

struct Projectile
{
    vector3_float32 position
    vector3_float32 velocity
    float32 remainingLifetimeSeconds
}

realtime function void AdvanceProjectiles(exclusive Array<Projectile> projectiles, float32 elapsedSeconds)
{
    for (exclusive Projectile projectile in projectiles)
    {
        projectile.position = projectile.position + projectile.velocity * elapsedSeconds
        projectile.remainingLifetimeSeconds = projectile.remainingLifetimeSeconds - elapsedSeconds
    }
}
```

## Пример 2: ошибки и перечисления

```
function Result<Level, LoadError> LoadLevel(exclusive Region levelRegion, Path path)
{
    let file = try OpenFile(path)
    let header = try file.ReadValue<LevelHeader>()

    if (header.formatVersion != SupportedFormatVersion)
    {
        return error(LoadError.UnsupportedVersion(header.formatVersion))
    }

    let level = try Level.BuildIn(levelRegion, file, header)
    return ok(level)
}

function Text DescribeInput(InputEvent event)
{
    return match (event)
    {
        KeyPressed(keyCode)         => DescribeKey(keyCode)
        MouseMoved(deltaX, deltaY)  => DescribeMouse(deltaX, deltaY)
        WindowLostFocus             => "focus lost"
    }
}
```

## Пример 3: ограниченный цикл и комментарии

```
// Перебираем не более 4096 элементов за вызов
while (elementsRemaining > 0) maximum_iterations 4096
{
    ...
}
```

## Ключевые слова

| Область | Слова |
|---|---|
| Объявления | `module`, `import`, `function`, `struct`, `enum`, `type`, `distinct`, `registers` |
| Переменные | `let`, `var`, `mutable`, `constant`, `void` |
| Передача данных | `shared`, `exclusive`, `owned` |
| Эффекты | `realtime`, `may_block`, `touches_hardware`, `compile_time`, `interrupt_handler` |
| Управление | `if`, `else`, `for`, `in`, `while`, `loop`, `match`, `return`, `break`, `continue`, `maximum_iterations` |
| Ошибки | `try`, `ok`, `error` |
| Железо | `hardware`, `hardware_permissions`, `bit`, `bits`, `at`, `read_only`, `write_only`, `write_one_to_clear` |
| Видимость | `public` |
| Методы | `extend`, `this` |

## Принятые решения

| Вопрос | Решение |
|---|---|
| Блоки | Фигурные скобки с новой строки, содержимое +4 пробела |
| Условия | В круглых скобках |
| Комментарии | `//` и `///` |
| Объявления | Тип перед именем, без двоеточия |
| Изменяемость | `let` / `var` / `mutable`, по умолчанию неизменяемо |
| Передача параметров | Без пометки `shared`, явно `exclusive` / `owned` |
| Типы и функции | Схема C: PascalCase, без префиксов, различие по `(` и `{` |
| Конец команды | Конец строки |
| Стиль | `flick format` |
| Циклы в `realtime` | `while` только с `maximum_iterations` |

## Открыто для формальной грамматики

- Точные правила переноса строк без точек с запятой.
- Разбор вариантов `enum` с данными в образцах `match` и в выражениях.
- Максимальная ширина строки и правила переноса списка параметров для `flick format`.
