# Flick: карточка языка

Весь язык на примерах — для человека и для ИИ, который пишет код на Flick. Карточка встроена
в компилятор: `flick card` печатает её, `flick new <имя>` создаёт программу с файлом `AGENTS.md`
(карточка и команды). Каждый блок ```flick ниже — целая программа, которая проходит `flick check`
без сообщений; это проверяет тест компилятора.

Flick — универсальный системный язык: максимально быстрый, понятный и удобный человеку, и
образцовый для работы с ИИ (минимум токенов, максимум скорости и правильности). Без сборщика
мусора, исключений и неопределённого поведения. Игры и Clutch OS — важнейшие, но не единственные
применения. Переполнение, номер за концом массива, деление на ноль останавливают программу
с указанием места в тексте. Одна программа идёт тремя исполнителями (интерпретатор IR — эталон
смысла, свой генератор x86-64, видеокарта через SPIR-V), и ответы обязаны совпадать.

## 1. Программа и модули

- Программа — файл `.flick` или папка с такими файлами (включая подпапки).
- Каждый файл начинается с `module путь`: строчные буквы через точку (`game.simulation`).
  Модуль — все файлы с одинаковым `module`; они видят закрытые объявления друг друга.
- `public` открывает объявление другим модулям. `import game.math.Double` подключает в файл
  одно открытое имя. Без импорта доступно полное имя: `game.math.Double(21)`.
- Порядок объявлений не важен. Скрытие имён запрещено: локальная переменная не может
  называться так же, как параметр или другое видимое имя.
- Стиль имён — ошибка компилятора: типы, функции, задачи, константы, варианты перечислений —
  PascalCase; переменные, параметры, поля — camelCase; модули и встроенные типы — строчные.
  Функция начинается с глагола (`Add`, `OpenFile`), тип — существительное (`Projectile`).

```flick
// file: math.flick
module game.math

/// Удваивает число.
public realtime function int32 Double(int32 value)
{
    return value * 2
}

// file: main.flick
module game

import game.math.Double

public may_block function void Main()
{
    Console.PrintLine(Double(21))
}
```

## 2. Значения и типы

Примитивы: `int8 int16 int32 int64`, `uint8 uint16 uint32 uint64`, `float32 float64`,
`index` (беззнаковое: числа элементов и номера в массиве), `boolean`, `Text` (неизменяемый
текст UTF-8), `void` (нет значения). Векторы SIMD: `vector2_float32`, `vector3_float32`,
`vector4_float32` — считаются одной командой на все числа.

- Переменные: `let x = 5` — неизменяемая, тип выводится; `var x = 5` — изменяемая;
  `int32 x = 5` — неизменяемая с явным типом; `mutable int32 x = 5` — изменяемая с явным типом.
- Литерал принимает ожидаемый тип: `uint8 b = 200`, `float32 half = 0.5`. Без ожидания целое
  становится `int32`, дробное — `float32`. Выход за диапазон — ошибка: `uint8 x = 300`.
- **Расширение без потерь — неявное:** `int32 + int64` само расширяет `int32` до `int64`;
  целое → шире того же знака, беззнаковое → шире знаковое, `float32` → `float64`,
  `int8/16`/`uint8/16` → `float32`, целые до 32 бит → `float64`. В аргументах, присваивании,
  `return`, операндах арифметики/сравнения. Не для `distinct` и вывода параметров типа.
  С потерей — явно: `int64.From(x)` (без потерь, проверяется), `uint8.FromChecked(x)` →
  `Option<uint8>`, `uint8.FromWrapping(x)` — младшие биты, `float32.FromNearest(x)` — ближайшее
  дробное. `int32.Parse(text)` → `Option<int32>`.
- `+ - * / %` у целых проверяют переполнение (остановка). Заворачивание: `a.AddWrapping(b)`,
  `SubtractWrapping`, `MultiplyWrapping`; насыщение: `AddSaturating`; проверка: `AddChecked`
  → `Option`. Ещё: `Minimum`, `Maximum`, `Absolute`, `OnesCount`, `LeadingZerosCount`,
  `TrailingZerosCount`. У дробных: `SquareRoot`, `Floor`, `Ceiling`, `Truncate`, `Round`.
- Сравнения `== != < <= > >=` дают `boolean`; логические `&& || !`; битовые `& | ^ ~ << >>`.
  Оба операнда одного типа. Структуры и перечисления сравниваются по полям, массивы — нет.
- Значения копируются: `let b = a` — два независимых значения. Массив и `Text` — ручки:
  копия ручки указывает на те же данные.
- `struct` — поля; `enum` — варианты, у варианта могут быть данные; `distinct type Meters = float32`
  — строгий тип над основой (с основой неявно не смешивается); `type Grid<T> = Array<Array<T>>`
  — псевдоним. `constant` вычисляет компилятор (в том числе вызовами `compile_time`-функций).
- Литерал значения — фигурные скобки, прикреплённые к имени типа: `Point{x: 0.0, y: 1.0}`;
  у типа с одним полем имя поля можно опустить: `Meters{2.5}`. Поля обязательны, кроме
  полей с умолчанием: `float32 mass = 1.0` в структуре — константа, такое поле можно
  не писать в литерале. Перечисление создаётся вариантом: `Shape.Circle(1.5)`,
  `Option.Some(42)`, `Option.None`.
- **Типизированный литерал:** `uint8{200}`, `float64{1.5}` — число сразу нужного типа.
- **Сокращение полей:** `Point{x, y}` — это `Point{x: x, y: y}` (голое имя = поле с тем же
  именем); порядок не важен, сопоставление по имени.
- Поля структуры по умолчанию закрыты: снаружи модуля их не видно, и литералом такую
  структуру не собрать — только функцией её модуля. `public` у поля открывает его.

```flick
module sample.types

public struct Point
{
    public float32 x
    public float32 y
}

public enum Shape
{
    Circle(float32 radius)
    Rectangle(float32 width, float32 height)
}

public distinct type Meters = float32

public constant float32 Pi = 3.14159

public function float32 Area(Shape shape)
{
    return match (shape)
    {
        Circle(radius) => Pi * radius * radius
        Rectangle(width, height) => width * height
    }
}

public function Point Origin()
{
    return Point{x: 0.0, y: 0.0}
}
```

## 3. Функции и способы передачи

- Объявление: `function результат Имя(параметры)`; без результата — `void`. Эффекты (§7)
  пишутся перед `function`. Тело — блок с новой строки.
- Способ передачи пишется перед типом параметра: без пометки — `shared` (только чтение),
  `exclusive` (меняет, один писатель), `owned` (забирает во владение). В вызове слова не нужны.
- Именованные аргументы — через двоеточие, после позиционных: `Modify(enable: true)`.
- Методы — в блоке `extend Тип { ... }` в модуле типа. Метод с `this` вызывается у значения
  (`v.Scaled(2.0)`), без `this` — через тип (`Vector3.Zero()`). Передача `this` — как у параметра.
- Обобщения: `function T Max<Comparable T>(T first, T second)`. Параметры типа выводятся
  из аргументов или пишутся явно: `Max<int32>(a, b)`. Контракты: `Equatable` (`==`),
  `Comparable` (ещё `<`), `Number` (ещё арифметика), `Hashable` (`Hash.Of`). Свой контракт —
  `contract Имя { подписи методов }`, тип выполняет его через `extend Тип fulfills Контракт`.
  Обобщения разворачиваются, вызовы статические — это основной путь.
- Функция как значение: тип `realtime function boolean(int32, int32)`, значение — имя функции
  или метода без `this` (без захвата: данные передаются параметрами). Выбор метода
  во время работы — только явный `dynamic Контракт` (дороже: косвенный вызов).
- Лямбда `(a, b) => выражение` или `(a, b) => { … }` — только аргументом параметра-функции:
  `SortBy(values, (a, b) => a < b)`. Видит локальные переменные вызывающего (захват: читает
  как `shared`, меняет как `exclusive` — изменение доходит до вызывающего); вызываемый
  разворачивается под неё — вызов прямой, памяти под замыкание нет. Эффекты тела должны
  укладываться в тип параметра (`realtime`-параметр — только `realtime`-тело). Захват —
  аргумент вызова: правило C действует (те же данные нельзя передать в вызов ещё раз).
  Сохранить, вернуть или отдать задаче лямбду нельзя: она живёт только в вызове.
- `resource struct` / `resource enum` — ресурс: один владелец, копию не сделать. Владелец
  отдаёт (`owned`-параметр, `return`, поле нового значения) или одалживает (`shared`,
  `exclusive`). `cleanup function void Close(owned this)` компилятор вызывает сам в конце
  области владельца — забыть закрыть файл нельзя.

```flick
module sample.shapes

public struct Vector3
{
    public float32 x
    public float32 y
    public float32 z
}

extend Vector3
{
    public realtime function Vector3 Scaled(this, float32 factor)
    {
        return Vector3{x: this.x * factor, y: this.y * factor, z: this.z * factor}
    }

    public realtime function void Reverse(exclusive this)
    {
        this.x = -this.x
        this.y = -this.y
        this.z = -this.z
    }

    public function Vector3 Zero()
    {
        return Vector3{x: 0.0, y: 0.0, z: 0.0}
    }
}

public realtime function T Max<Comparable T>(T first, T second)
{
    if (first > second)
    {
        return first
    }
    return second
}

public may_block function void Main()
{
    var velocity = Vector3.Zero()
    velocity = velocity.Scaled(2.0)
    velocity.Reverse()
    Console.PrintLine(Max(velocity.x, 0.0))
}
```

```flick
module sample.lambdas

import standard.collections.SortBy

/// Сортировка по близости к limit: лямбда видит его из вызывающего (захват).
public function void SortByDistance(exclusive Array<int32> values, int32 limit)
{
    SortBy(values, (a, b) => (a - limit) * (a - limit) < (b - limit) * (b - limit))
}
```

## 4. Управление

- Фигурные скобки блока — всегда с новой строки и всегда есть, даже у одной команды.
  Условия в круглых скобках. Точек с запятой нет: команда заканчивается концом строки.
  Комментарии `//` и `///` (документирующий). Отступ — 4 пробела.
- `if (условие) { ... }` / `else { ... }` / `else if (...)`. Выбор значения — условное
  выражение `условие ? a : b`: вычисляется только нужная ветвь, ветви одного типа;
  вложенное — только в скобках: `a ? b : (c ? d : e)`.
- **Шаблон в условии:** `if (map.Find(key) is Some(slot)) { ... }` — тело идёт, только если
  шаблон подошёл, имена шаблона (`slot`) видны в теле; можно продолжить через
  `&&`: `if (found is Some(slot) && slot > 0)`. То же в `while (cursor.Next() is Some(item))`.
- **Ранний выход:** `let Some(slot) = map.Find(key) else { return false }` — если шаблон
  не подошёл, блок `else` обязан уйти (`return`, `break`, `continue`); иначе имена шаблона
  видны до конца блока.
- `for (let item in items)` — по массиву (копия элемента); `for (exclusive T item in items)` —
  сам элемент, можно менять; `for (let i in 0..count)` — диапазон, конец не включён;
  `for (let _ in 0..times)` — когда номер шага не нужен; `for (let entry in map.Entries())` —
  по курсору коллекции.
- `while (условие) maximum_iterations N { ... }` — в `realtime` предел обязателен;
  `loop { ... }` — бесконечный, в `realtime` запрещён. `break`, `continue` — как обычно.
- `match (значение)` — команда или выражение (`return match (...)`). Шаблоны: вариант
  с переменными `Some(value)`, `_`, константа, несколько значений `match (mode, key)`
  с шаблоном `(Menu, Enter)`, условие ветки `Some(speed) if speed > limit`, несколько
  шаблонов `Circle(_) | Square(_)`. Полнота проверяется: все варианты или `_`.
  В шаблоне имя со строчной буквы — новая переменная, с заглавной — вариант.
- Присваивание: `x = значение`, `state.buttons = ...`, `values[i] = ...`. Менять можно только
  изменяемое (`var`, `mutable`, `exclusive`). Составное: `x += y`, `-= *= /= %= &= |= ^= <<= >>=`
  — смысл как у `x = x + y` (с проверкой переполнения), место вычисляется один раз.
  Привычные `x++`/`x--` принимаются как `x += 1`/`x -= 1` (предупреждение с правкой);
  канон — `x += 1`.
- Функция с результатом обязана вернуть значение на каждом пути; `return` без значения —
  только в `void`-функции.

```flick
module sample.control

public function int32 Sign(int32 value)
{
    if (value < 0)
    {
        return -1
    }
    else if (value == 0)
    {
        return 0
    }
    else
    {
        return 1
    }
}

public function int32 CountPositive(Array<int32> values)
{
    mutable int32 found = 0
    for (let value in values)
    {
        if (value > 0)
        {
            found = found + 1
        }
    }
    return found
}

public function int32 SumOfSquares(int32 count)
{
    mutable int32 total = 0
    for (let number in 1..count + 1)
    {
        total = total + number * number
    }
    return total
}

public function int32 OrZero(Option<int32> found)
{
    return match (found)
    {
        Some(value) => value
        None => 0
    }
}
```

## 5. Ошибки

- `Result<T, E>` — значение или ошибка; `Option<T>` — `Some(значение)` или `None`.
  Исключений нет: ожидаемая неудача (нет памяти, плохой формат) — значение `Result`.
- `ok(значение)`, `ok()`, `error(значение)` — собрать результат (тип берётся из ожидания).
  `try выражение` — unwrap: при ошибке функция сама возвращает её, поэтому `try` возможен
  только в функции, возвращающей `Result` **с тем же типом ошибки**. В ветке `match`
  допустимо `Error(_) => return error(...)`.
- **Автовложение ошибки:** если ошибка функции — перечисление с единственным вариантом
  из одного поля типа пришедшей ошибки, `try` оборачивает сам: `FileError` → `LoadError.File(…)`
  (у `LoadError` один вариант `File(FileError)`).
- **`try` в `test` и `benchmark`:** при ошибке проверка проваливается и печатает место
  (как несбывшееся `Test.Expect`); при успехе — значение разматывается.
- **`Main` может возвращать `Result`:** при ошибке она печатается и код завершения 1,
  при успехе — 0. Компилятор сам открывает коробку внутри программы (наружу идёт число).
- **Отброшенный `Result` — ошибка компиляции**: ошибку нельзя тихо потерять. Разбирается
  `try` или `match`. Отброшенное значение другого типа — предупреждение.
- Короткие проверки: `found.IsSome()`, `found.IsNone()`, `loaded.IsOk()`, `loaded.IsError()`,
  `found.Or(запасное)` — значение или запасное того же типа.
- Остановка (переполнение, номер за концом, деление на ноль, предел повторов) — не `Result`:
  программа останавливается и называет место. Ловить остановки нельзя.

```flick
module sample.errors

public enum ParseError
{
    Empty
    NotANumber
}

public function Result<int32, ParseError> ParsePositive(Text text)
{
    if (text.byteCount == 0)
    {
        return error(ParseError.Empty)
    }
    let number = match (int32.Parse(text))
    {
        Some(value) => value
        None => return error(ParseError.NotANumber)
    }
    if (number <= 0)
    {
        return error(ParseError.NotANumber)
    }
    return ok(number)
}

public function Result<int32, ParseError> DoubleParsed(Text text)
{
    let number = try ParsePositive(text)
    return ok(number * 2)
}
```

## 6. Регионы и память

- Кучи и сборщика мусора нет. Новые данные (массивы, текст) живут в **регионе**:
  `region frame capacity 65536 { ... }` — память возвращается целиком в конце блока,
  любым путём выхода (`return`, `break`, ошибка `try`). Ёмкость пишет человек,
  `flick memory <путь>` подсказывает, сколько нужно на самом деле.
- `frame.NewArray(count, initial)` → `Result<Array<T>, MemoryError>` — массив из `count`
  копий `initial`. Выделение — сдвиг указателя, несколько команд: разрешено в `realtime`.
  Создание самого региона берёт память у системы — в `realtime` нельзя.
- **`frame.NewArray<T>(count)` без заполнителя** — нули типа `T` (числа, `boolean`, векторы,
  структуры из них): `frame.NewArray<uint8>(count)`. Тип элемента пишется в `< >`.
- `region scratch capacity 4096 in frame { ... }` — регион внутри региона: память кадра
  без запросов к системе, можно в `realtime`. `frame.NewPartition(n)` — раздел региона
  со своим счётчиком: две задачи выделяют одновременно.
- Функция может выделять в регионе вызывающего: параметр `shared Region frame`.
  Так созданное функцией возвращается: оно живёт в регионе вызывающего.
- **Данные региона не переживают регион**: нельзя вернуть массив из своего региона
  или положить его в данные, живущие дольше, — ошибка компиляции.
- **Правило C — одна изменяющая ссылка**: два имени одних данных нельзя отдать двум
  `exclusive`-параметрам (или двум задачам одного `parallel`). Непересекающиеся срезы —
  разные данные. Срез `values[start..end]` — те же данные без копии; `values.count` — `index`;
  массив индексируется только `index`.
- Постоянная таблица: `constant Array<int32> Primes = [2, 3, 5, 7]` — только чтение, живёт
  всю программу; изменяемая копия — `try frame.CopyOf(Primes)`. Литералов массивов при работе
  программы нет — только `NewArray` / `NewColumns`.
- `Columns<T>` (`frame.NewColumns(count, initial)`) — массив структур по столбцам: каждое
  поле своим массивом. Код тот же (`bodies[i].position`), но цикл, который трогает два поля
  из десяти, идёт по плотной памяти — заметно быстрее. Столбец целиком: `bodies.position`.
- `Text`: `name.byteCount` (байты, не символы), `name.Part(start, end)` (часть без копии),
  `name.Characters()` (коды Unicode для `for`), `frame.Concatenate(a, b)`, `frame.TextOf(значение)`
  — новый текст в регионе. `$"Счёт: {score}"` — текст со значениями; пишется только туда,
  где идёт: в `Console.Print`/`PrintLine`, в `frame.TextOf` или в `Text`-параметр функции
  (временная память на время вызова). `{time:2}` — ровно две цифры после точки.
- `Console.PrintLine(значение)` показывает любое значение видом литерала Flick:
  `Point{x: 4, y: 5}`, `Option.Some(42)`, `[1, 2, 3]` — структуры, перечисления, массивы
  из печатаемых частей; вложенный текст — в кавычках.

```flick
module sample.regions

struct Body
{
    vector3_float32 position
    vector3_float32 velocity
}

realtime function void Move(exclusive Array<Body> bodies, float32 seconds)
{
    for (exclusive Body body in bodies)
    {
        body.position = body.position + body.velocity.Scaled(seconds)
    }
}

public function Result<float32, MemoryError> Travelled(index count, float32 seconds)
{
    mutable float32 distance = 0.0
    region frame capacity 65536
    {
        let start = Body{position: vector3_float32.Filled(0.0), velocity: vector3_float32.Filled(1.0)}
        var bodies = try frame.NewArray(count, start)
        Move(bodies, seconds)
        distance = bodies[0].position.x
    }
    return ok(distance)
}
```

```flick
module sample.text

public may_block function void Main()
{
    let name = "игрок"
    let score = 42
    Console.PrintLine($"Игрок {name}: {score}")
    Console.PrintLine($"Время: {1.5:2} с")
}
```

## 7. Эффекты

Функция заявляет, что ей разрешено; компилятор проверяет по всему графу вызовов.
Эффекты пишутся перед `function` (и перед `task`), в любом порядке:

| Эффект | Обещание | Проверка |
|---|---|---|
| `realtime` | работает ограниченное время, никогда не ждёт | вызывает только `realtime`; `while` только с `maximum_iterations`; без `loop` и рекурсии; без создания региона |
| `may_block` | может ждать (вывод, файлы, сеть) | вызывающие тоже `may_block`; несовместим с `realtime` |
| `touches_hardware` | работает с железом | вызывающие тоже помечены; блок `hardware` требует манифеста `hardware_permissions` |
| `compile_time` | может выполнить компилятор | вызывает только `compile_time`; так считаются константы |

- Без эффектов функция обычная: может вызывать обычных и `realtime`, но не `may_block`
  и не `touches_hardware`. `Console.Print` / `Console.PrintLine` — `may_block`.
- `flick fix` дописывает недостающие `may_block` / `touches_hardware` по цепочке сам.

```flick
module sample.effects

realtime function int32 Clamp(int32 value, int32 limit)
{
    return value.Minimum(limit)
}

may_block function void Report(int32 value)
{
    Console.PrintLine(value)
}

public may_block function void Main()
{
    Report(Clamp(500, 100))
}
```

## 8. Параллельность

- `task void Имя(...)` — задача. Блок `parallel { ... }` содержит только вызовы задач;
  они действительно идут на разных ядрах. Что задача читает (`shared`) и меняет
  (`exclusive`), видно в её подписи. **Гонка данных — ошибка компиляции**: одни данные
  не могут попасть двум задачам блока, если хоть одна их меняет (правило C).
- `split` — один массив на все ядра: `parallel { Move(split positions, split velocities, settings) }`.
  Массивы делятся на непересекающиеся куски, каждый кусок — своя задача; остальные аргументы
  получают все куски и менять их нельзя. Несколько массивов `split` делятся одинаково.
- `Atomic<T>` — общая ячейка: `let counter = try frame.NewAtomic(0)`, ручку можно дать
  нескольким задачам как `shared`. Операции неделимы: `Load`, `Store`, `Exchange`,
  `ExchangeIfEqual`, `AddWrapping`, `SubtractWrapping`. Разрешены в `realtime`.
- Канал `standard.concurrency.Channel`: один отправитель, один получатель, без блокировок;
  `Send` даёт `false` при полном канале, `Receive` — `None` при пустом. Концы — ресурсы.
- В `realtime` блокировок нет: очереди, неизменяемые данные, атомарные счётчики.

```flick
module sample.tasks

task void Fill(exclusive Array<int32> values, int32 filler)
{
    for (exclusive int32 value in values)
    {
        value = filler
    }
}

public function Result<int32, MemoryError> Sum()
{
    region frame capacity 4096
    {
        var first = try frame.NewArray(100, 0)
        var second = try frame.NewArray(100, 0)
        parallel
        {
            Fill(first, 1)
            Fill(second, 2)
        }
        return ok(first[0] + second[0])
    }
}
```

## 9. Проверки и замеры

- `test Имя { ... }` — проверка: функция без параметров и результата, вызывает только
  `flick test`. Лежит рядом с кодом (обычно файл `имя_tests.flick` того же модуля),
  видит закрытые объявления. `Test.Expect(условие)`, `Test.ExpectEqual(полученное, ожидаемое)`
  (числа, `boolean`, `Text`). Проверка считается `may_block`.
- Каждая проверка идёт **дважды**: интерпретатором и машинным кодом; ответы и вывод
  обязаны совпасть. Расхождение — ошибка компилятора. `--interpreter` — только эталон.
- `test Имя stops { ... }` — проходит, только если программа останавливается
  (переполнение, номер за концом…). Несбывшееся `Test.Expect` остановкой не считается.
- `benchmark Имя { ... }` — замер: `flick benchmark` гоняет машинный код и печатает лучшее
  время и медиану. `Benchmark.Keep(значение)` — «использовать» результат, чтобы работу
  не выкинули.
- `Trace.Hit()` / `Trace.Value("подпись", значение)` — отметки для `flick trace`: записывает
  интерпретатор, машинный код игнорирует (вывод всех исполнителей одинаков); значение — видом литерала.

```flick
module sample.checked

public realtime function int32 Square(int32 value)
{
    return value * value
}

test SquareMatchesMultiplication
{
    for (let number in 0..20)
    {
        Test.ExpectEqual(Square(number), number * number)
    }
}

test OverflowStops stops
{
    let big = Square(50000)
    Test.Expect(big > 0)
}

benchmark SquareMany
{
    mutable int32 total = 0
    for (let number in 0..1000)
    {
        total = total + Square(number)
    }
    Benchmark.Keep(total)
}
```

## 10. Инструменты и библиотека

Команды компилятора (`flick` без аргументов печатает список):

- `flick check <путь>` — проверить программу; `--json` — сообщения одним объектом JSON
  для программ и ИИ: у каждого устойчивый `code`, место, подсказка `help`, готовые правки `fixes`.
- `flick explain <код>` — объяснить код сообщения на примере; без кода — список всех кодов.
- `flick fix <путь>` — применить готовые правки (стиль имён, недостающий/лишний `import`,
  недостающие эффекты), до 5 кругов; `--dry-run` — только показать; `--upgrade` — ещё и
  привести к канону (`x = x + y` → `x += y`, `match (b) { true => a false => c }` → `b ? a : c`,
  лишний `T.From(x)` → `x`, где тип уже фиксирован контекстом и расширение без потерь).
- `flick test <путь> [часть имени]` — проверки двумя исполнителями; `flick benchmark` — замеры.
- `flick run <путь> <модуль.Функция> [аргументы]` — выполнить одну функцию; `--interpreter` —
  эталон; `--time` — сколько заняло; `flick run <путь> -- аргументы` — выполнить `Main`.
- `flick trace <путь> --at файл:строка [--print "a; b"] [--when "условие"] [--limit N] [--json]` —
  значения в точке без правки кода: локальные (или `--print`) на каждом проходе; цикл — его тело.
- `flick build <путь>` — готовый исполняемый файл программы (её `Main`).
- `flick format <путь>` — единый вид кода; `--check` — только перечисляет файлы, которые изменятся.
- `flick memory <путь>` — сколько байтов нужно каждому региону.
- `flick ir <путь>` — промежуточное представление после оптимизаций (`--unoptimized` — до).
- `flick types <путь>` — тип каждого выражения; `flick names` — куда ссылается каждое имя.
- `flick doc <путь> <файл.html>` — справочник по открытым объявлениям с комментариями `///`.
- `flick describe [--json] <путь> <имя>` — подпись, описание и место объявления программы
  или библиотеки (`RingQueue`, `RingQueue.Push` или полное имя).
- `flick search <путь> <слова>` — поиск по именам и описаниям библиотеки и программы.
- `flick eval '<выражение>'` — вычислить выражение интерпретатором и напечатать значение.
- `flick card` — эта карточка; `flick new <имя>` — новая программа с `AGENTS.md`.
- `flick lsp` — сервер языка: расширение VS Code даёт ошибки при наборе, типы, переходы,
  быстрые исправления.

Рабочий цикл: код → `flick check --json` → `flick fix` → снова `check`, пока есть ошибки
(у каждого сообщения подсказка и `flick explain`) → `flick test`. Ошибки исправляются
по одной: первая часто порождает остальные.

Стандартная библиотека встроена в компилятор, подключается через `import standard.…`:
`standard.collections` (`RingQueue`, `HashMap`, `FixedList`, `List` (растущий, `try list.Add(frame, x)`),
`PriorityQueue`, `BitSet`, `SlotPool`, сортировки, запросы с лямбдами `Find`/`Any`/`All`/`CountWhere`/`Each`), `standard.text` (`TextBuilder`, поиск и разбиение текста, таблицы),
`standard.math` (тригонометрия, кривые, шум, матрицы, кватернионы), `standard.concurrency`
(`Channel`), `standard.time`, `standard.random`, `standard.bytes`, `standard.compression`,
`standard.image`, `standard.font`, `standard.audio`, `standard.network`, `standard.json`,
`standard.geometry`, `standard.processor`. Справочник: `flick doc library/standard api.html`.

Коллекции создаются своим `Create` в регионе вызывающего, он возвращает `Result`:
`RingQueue<int32> queue = try RingQueue.Create(frame, 16)`; у очереди `Push(x)` — `boolean`
(место кончилось), `Pop()` — `Option<T>`. Так же `FixedList.Create`, `HashMap.Create`, `List.Create`;
растущие методы берут регион: `try list.Add(frame, x)`, `try map.Add(frame, key, value)`.

## 11. Частые ошибки — и как правильно

| Неверно | Верно | Почему |
|---|---|---|
| `let x = 5;` | `let x = 5` | точек с запятой нет |
| `let x: int32 = 5` | `int32 x = 5` или `let x = 5` | тип перед именем, без двоеточия |
| `function f() -> i32` | `function int32 F()` | тип результата после `function`, имя PascalCase |
| `x++`, `x--` | `x += 1`, `x -= 1` | привычная форма принимается, канон — составное присваивание |
| `a ? b : c ? d : e` | `a ? b : (c ? d : e)` | вложенное условное — только в скобках |
| `if x > 0 { }` | `if (x > 0)` + блок с новой строки | условие в скобках, скобки блока с новой строки |
| `int32 x = int64Value` (с потерей) | `int32.FromChecked(x).Or(0)` | неявно только расширение без потерь |
| `snake_case` функция, `PascalCase` переменная | `DoWork`, `workCount` | стиль имён — ошибка компилятора |
| `import game.math` | `import game.math.Double` | импорт подключает одно имя |
| `let a = 1` … `a = 2` | `var a = 1` … `a = 2` | `let` неизменяема |
| отброшенный `Result` | `try` или `match` | ошибку нельзя потерять |
| `while (x > 0)` в `realtime` | `while (x > 0) maximum_iterations N` | предел обязателен |
| вернуть массив из своего региона | параметр `shared Region frame`, выделять в нём | данные не переживают регион |
| `a + b` у `Text` | `frame.Concatenate(a, b)` или `$"{a}{b}"` | текст не складывается знаком |
| `frame.NewRingQueue(n)` | `try RingQueue.Create(frame, n)` | коллекцию создаёт её `Create`, не метод региона |
| `[x, y]` при работе программы | `frame.NewArray(...)` | литералы массивов — только константы |
| сохранить лямбду в переменную | функция-значение + данные параметром | лямбда живёт только в вызове |
| `let count = count + 1` (то же имя) | другое имя | скрытие имён запрещено |
| `Point(1, 2)` | `Point{x: 1, y: 2}` | значение — фигурные скобки у имени типа |
| `Some(42)` в выражении | `Option.Some(42)` | краткое имя варианта — только в шаблоне `match` |
| `values[i]` с `int32 i` | `index i` или `for (let i in 0..values.count)` | номер элемента — `index` |