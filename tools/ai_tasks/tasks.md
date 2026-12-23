# Задачи замера «ИИ пишет на Flick» (пакет 1.4)

40 задач от простых до средних. Каждая задача: условие (модель получает его вместе
с карточкой языка), блок ```flick tests — проверки, которые добавляются к ответу модели
перед `flick test`, и блок ```flick solution — образцовое решение (только для самопроверки
замеров, модели не показывается). Ответ модели — файлы модуля `answer`.

## 01 Add

Напиши модуль `answer` с открытой функцией `Add`: сумма двух чисел `int32`.
Подпись: `public function int32 Add(int32 first, int32 second)`.

```flick tests
module answer

test AddingWorks
{
    Test.ExpectEqual(Add(2, 2), 4)
    Test.ExpectEqual(Add(-3, 5), 2)
    Test.ExpectEqual(Add(0, 0), 0)
}
```

```flick solution
module answer

public function int32 Add(int32 first, int32 second)
{
    return first + second
}
```

## 02 MaxOfThree

Напиши модуль `answer` с открытой функцией `MaxOfThree`: наибольшее из трёх чисел `int32`.
Подпись: `public function int32 MaxOfThree(int32 first, int32 second, int32 third)`.

```flick tests
module answer

test MaxOfThreeWorks
{
    Test.ExpectEqual(MaxOfThree(1, 2, 3), 3)
    Test.ExpectEqual(MaxOfThree(9, 2, 3), 9)
    Test.ExpectEqual(MaxOfThree(1, 7, 3), 7)
    Test.ExpectEqual(MaxOfThree(-5, -2, -9), -2)
}
```

```flick solution
module answer

public function int32 MaxOfThree(int32 first, int32 second, int32 third)
{
    return first.Maximum(second).Maximum(third)
}
```

## 03 Sign

Напиши модуль `answer` с открытой функцией `Sign`: −1 для отрицательного числа,
0 для нуля, 1 для положительного. Подпись: `public function int32 Sign(int32 value)`.

```flick tests
module answer

test SignWorks
{
    Test.ExpectEqual(Sign(-42), -1)
    Test.ExpectEqual(Sign(0), 0)
    Test.ExpectEqual(Sign(7), 1)
}
```

```flick solution
module answer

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
```

## 04 SumTo

Напиши модуль `answer` с открытой функцией `SumTo`: сумма целых чисел от 1 до `limit`
включительно; `SumTo(0)` равен 0, отрицательный `limit` тоже даёт 0.
Подпись: `public function int32 SumTo(int32 limit)`.

```flick tests
module answer

test SumToWorks
{
    Test.ExpectEqual(SumTo(10), 55)
    Test.ExpectEqual(SumTo(0), 0)
    Test.ExpectEqual(SumTo(1), 1)
    Test.ExpectEqual(SumTo(-3), 0)
}
```

```flick solution
module answer

public function int32 SumTo(int32 limit)
{
    mutable int32 total = 0
    for (let number in 1..limit + 1)
    {
        total = total + number
    }
    return total
}
```

## 05 Factorial

Напиши модуль `answer` с открытой функцией `Factorial`: факториал числа `int64`
(0! = 1). Подпись: `public function int64 Factorial(int64 value)`.

```flick tests
module answer

test FactorialWorks
{
    Test.ExpectEqual(Factorial(0), 1)
    Test.ExpectEqual(Factorial(5), 120)
    Test.ExpectEqual(Factorial(10), 3628800)
}
```

```flick solution
module answer

public function int64 Factorial(int64 value)
{
    mutable int64 result = 1
    for (let factor in 2..value + 1)
    {
        result = result * factor
    }
    return result
}
```

## 06 CountEqual

Напиши модуль `answer` с открытой функцией `CountEqual`: сколько элементов массива
равны `target`. Подпись:
`public function int32 CountEqual(Array<int32> values, int32 target)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 1, 3, 0, 3]
constant Array<int32> Empty = []

test CountEqualWorks
{
    Test.ExpectEqual(CountEqual(Sample, 3), 3)
    Test.ExpectEqual(CountEqual(Sample, 0), 1)
    Test.ExpectEqual(CountEqual(Sample, 9), 0)
    Test.ExpectEqual(CountEqual(Empty, 3), 0)
}
```

```flick solution
module answer

public function int32 CountEqual(Array<int32> values, int32 target)
{
    mutable int32 found = 0
    for (let value in values)
    {
        if (value == target)
        {
            found = found + 1
        }
    }
    return found
}
```

## 07 ReverseInPlace

Напиши модуль `answer` с открытой функцией `Reverse`: переставляет элементы массива
в обратном порядке, меняя сам массив. Пустой массив и массив из одного элемента
остаются как есть. Подпись: `public function void Reverse(exclusive Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 1, 4, 1, 5]
constant Array<int32> Empty = []

test ReverseWorks
{
    region frame capacity 4096
    {
        var values = match (frame.CopyOf(Sample))
        {
            Ok(created) => created
            Error(_) => return
        }
        Reverse(values)
        Test.ExpectEqual(values[0], 5)
        Test.ExpectEqual(values[1], 1)
        Test.ExpectEqual(values[2], 4)
        Test.ExpectEqual(values[3], 1)
        Test.ExpectEqual(values[4], 3)
        var nothing = match (frame.CopyOf(Empty))
        {
            Ok(created) => created
            Error(_) => return
        }
        Reverse(nothing)
        Test.ExpectEqual(nothing.count, 0)
    }
}
```

```flick solution
module answer

public function void Reverse(exclusive Array<int32> values)
{
    if (values.count < 2)
    {
        return
    }
    mutable index left = 0
    mutable index right = values.count - 1
    while (left < right)
    {
        let saved = values[left]
        values[left] = values[right]
        values[right] = saved
        left = left + 1
        right = right - 1
    }
}
```

## 08 Sum

Напиши модуль `answer` с открытой функцией `Sum`: сумма элементов массива
(сумма пустого массива — 0). Подпись: `public function int32 Sum(Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 1, 4, 1, 5]
constant Array<int32> Empty = []

test SumWorks
{
    Test.ExpectEqual(Sum(Sample), 14)
    Test.ExpectEqual(Sum(Empty), 0)
}
```

```flick solution
module answer

public function int32 Sum(Array<int32> values)
{
    mutable int32 total = 0
    for (let value in values)
    {
        total = total + value
    }
    return total
}
```

## 09 MaximumOption

Напиши модуль `answer` с открытой функцией `Maximum`: наибольший элемент массива
или `None` для пустого массива. Подпись:
`public function Option<int32> Maximum(Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 9, 4, 1, 5]
constant Array<int32> Empty = []

test MaximumWorks
{
    let found = Maximum(Sample)
    Test.Expect(found.IsSome())
    Test.ExpectEqual(found.Or(0), 9)
    Test.Expect(Maximum(Empty).IsNone())
}
```

```flick solution
module answer

public function Option<int32> Maximum(Array<int32> values)
{
    if (values.count == 0)
    {
        return Option.None
    }
    mutable int32 best = values[0]
    for (let value in values)
    {
        best = best.Maximum(value)
    }
    return Option.Some(best)
}
```

## 10 LengthSquared

Напиши модуль `answer` с открытой структурой `Point` (открытые поля `float32 x`,
`float32 y`) и открытой функцией `LengthSquared`: квадрат длины вектора от начала
координат до точки. Подпись: `public function float32 LengthSquared(Point point)`.

```flick tests
module answer

test LengthSquaredWorks
{
    Test.ExpectEqual(LengthSquared(Point{x: 3.0, y: 4.0}), 25.0)
    Test.ExpectEqual(LengthSquared(Point{x: 0.0, y: 0.0}), 0.0)
    Test.ExpectEqual(LengthSquared(Point{x: -1.0, y: 2.0}), 5.0)
}
```

```flick solution
module answer

public struct Point
{
    public float32 x
    public float32 y
}

public function float32 LengthSquared(Point point)
{
    return point.x * point.x + point.y * point.y
}
```

## 11 ShapeArea

Напиши модуль `answer` с открытым перечислением `Shape`: варианты `Circle(float32 radius)`
и `Rectangle(float32 width, float32 height)`, и открытой функцией `Area`, которая
считает площадь фигуры (для круга используй число Пи = 3.14159).
Подпись: `public function float32 Area(Shape shape)`.

```flick tests
module answer

test AreaWorks
{
    Test.ExpectEqual(Area(Shape.Rectangle(3.0, 4.0)), 12.0)
    Test.ExpectEqual(Area(Shape.Circle(1.0)), 3.14159)
}
```

```flick solution
module answer

public enum Shape
{
    Circle(float32 radius)
    Rectangle(float32 width, float32 height)
}

public function float32 Area(Shape shape)
{
    return match (shape)
    {
        Circle(radius) => 3.14159 * radius * radius
        Rectangle(width, height) => width * height
    }
}
```

## 12 ParseDoubled

Напиши модуль `answer` с открытой функцией `ParseDoubled`: если текст — целое число
`int32`, вернуть удвоенное число, иначе `None`.
Подпись: `public function Option<int32> ParseDoubled(Text text)`.

```flick tests
module answer

test ParseDoubledWorks
{
    let found = ParseDoubled("21")
    Test.Expect(found.IsSome())
    Test.ExpectEqual(found.Or(0), 42)
    Test.Expect(ParseDoubled("привет").IsNone())
    Test.Expect(ParseDoubled("").IsNone())
}
```

```flick solution
module answer

public function Option<int32> ParseDoubled(Text text)
{
    return match (int32.Parse(text))
    {
        Some(value) => Option.Some(value * 2)
        None => Option.None
    }
}
```

## 13 Divide

Напиши модуль `answer` с открытым перечислением `DivideError` с единственным вариантом
`Zero` и открытой функцией `Divide`: деление нацело двух `int32`; деление на ноль —
ошибка `DivideError.Zero` (не остановка программы).
Подпись: `public function Result<int32, DivideError> Divide(int32 dividend, int32 divisor)`.

```flick tests
module answer

test DivideWorks
{
    let found = Divide(10, 3)
    Test.Expect(found.IsOk())
    Test.ExpectEqual(found.Or(0), 3)
    Test.Expect(Divide(1, 0).IsError())
}
```

```flick solution
module answer

public enum DivideError
{
    Zero
}

public function Result<int32, DivideError> Divide(int32 dividend, int32 divisor)
{
    if (divisor == 0)
    {
        return error(DivideError.Zero)
    }
    return ok(dividend / divisor)
}
```

## 14 CharacterCount

Напиши модуль `answer` с открытой функцией `CharacterCount`: число символов текста
(не байтов: у русской буквы два байта, у эмодзи четыре).
Подпись: `public function index CharacterCount(Text text)`.

```flick tests
module answer

test CharacterCountWorks
{
    Test.ExpectEqual(CharacterCount("ёж"), 2)
    Test.ExpectEqual(CharacterCount("abc"), 3)
    Test.ExpectEqual(CharacterCount(""), 0)
}
```

```flick solution
module answer

public function index CharacterCount(Text text)
{
    mutable index count = 0
    for (let _ in text.Characters())
    {
        count = count + 1
    }
    return count
}
```

## 15 IsPalindrome

Напиши модуль `answer` с открытой функцией `IsPalindrome`: читается ли текст одинаково
слева направо и справа налево (по символам, не байтам). Пустой текст — палиндром.
Подпись: `public function boolean IsPalindrome(Text text)`.

```flick tests
module answer

test IsPalindromeWorks
{
    Test.Expect(IsPalindrome("шалаш"))
    Test.Expect(IsPalindrome("abba"))
    Test.Expect(IsPalindrome(""))
    Test.Expect(!IsPalindrome("ёж"))
    Test.Expect(!IsPalindrome("ab"))
}
```

```flick solution
module answer

public function boolean IsPalindrome(Text text)
{
    mutable boolean palindrome = true
    region frame capacity 4096
    {
        var codes = match (frame.NewArray<uint32>(text.byteCount, 0))
        {
            Ok(created) => created
            Error(_) => return false
        }
        mutable index count = 0
        for (let character in text.Characters())
        {
            codes[count] = character
            count = count + 1
        }
        mutable index left = 0
        while (left < count / 2)
        {
            if (codes[left] != codes[count - 1 - left])
            {
                palindrome = false
                break
            }
            left = left + 1
        }
    }
    return palindrome
}
```

## 16 Fibonacci

Напиши модуль `answer` с открытой функцией `Fibonacci`: число Фибоначчи с номером
`number` (F(0) = 0, F(1) = 1), без рекурсии.
Подпись: `public function int64 Fibonacci(int32 number)`.

```flick tests
module answer

test FibonacciWorks
{
    Test.ExpectEqual(Fibonacci(0), 0)
    Test.ExpectEqual(Fibonacci(1), 1)
    Test.ExpectEqual(Fibonacci(10), 55)
    Test.ExpectEqual(Fibonacci(50), 12586269025)
}
```

```flick solution
module answer

public function int64 Fibonacci(int32 number)
{
    mutable int64 previous = 0
    mutable int64 current = 1
    for (let _ in 0..number)
    {
        let next = previous + current
        previous = current
        current = next
    }
    return previous
}
```

## 17 CollatzSteps

Напиши модуль `answer` с открытой функцией `CollatzSteps`: сколько шагов нужно числу
`start` (≥ 1), чтобы дойти до 1 по правилу Коллатца: чётное делится пополам,
нечётное становится `3 * value + 1`.
Подпись: `public function int32 CollatzSteps(int64 start)`.

```flick tests
module answer

test CollatzStepsWorks
{
    Test.ExpectEqual(CollatzSteps(1), 0)
    Test.ExpectEqual(CollatzSteps(6), 8)
    Test.ExpectEqual(CollatzSteps(27), 111)
}
```

```flick solution
module answer

public function int32 CollatzSteps(int64 start)
{
    mutable int64 value = start
    mutable int32 steps = 0
    while (value != 1)
    {
        if (value % 2 == 0)
        {
            value = value / 2
        }
        else
        {
            value = 3 * value + 1
        }
        steps = steps + 1
    }
    return steps
}
```

## 18 OnesCount

Напиши модуль `answer` с открытой функцией `OnesCount`: число единичных битов числа
`uint32`. Подпись: `public function uint32 OnesCount(uint32 value)`.

```flick tests
module answer

test OnesCountWorks
{
    Test.ExpectEqual(OnesCount(0), 0)
    Test.ExpectEqual(OnesCount(255), 8)
    Test.ExpectEqual(OnesCount(0xF0F0), 8)
    Test.ExpectEqual(OnesCount(0x80000000), 1)
}
```

```flick solution
module answer

public function uint32 OnesCount(uint32 value)
{
    return value.OnesCount()
}
```

## 19 ChecksumWrapping

Напиши модуль `answer` с открытой функцией `Checksum`: сумма байтов массива
по модулю 256 (переполнение заворачивается, а не останавливает программу).
Подпись: `public function uint8 Checksum(Array<uint8> bytes)`.

```flick tests
module answer

constant Array<uint8> Sample = [200, 100, 50]
constant Array<uint8> Empty = []

test ChecksumWorks
{
    Test.ExpectEqual(Checksum(Sample), 94)
    Test.ExpectEqual(Checksum(Empty), 0)
}
```

```flick solution
module answer

public function uint8 Checksum(Array<uint8> bytes)
{
    mutable uint8 total = 0
    for (let byte in bytes)
    {
        total = total.AddWrapping(byte)
    }
    return total
}
```

## 20 Clamp

Напиши модуль `answer` с открытой функцией `Clamp`: значение `float32`, ограниченное
снизу `low` и сверху `high`, без ветвлений.
Подпись: `public function float32 Clamp(float32 value, float32 low, float32 high)`.

```flick tests
module answer

test ClampWorks
{
    Test.ExpectEqual(Clamp(5.0, 0.0, 3.0), 3.0)
    Test.ExpectEqual(Clamp(-1.0, 0.0, 3.0), 0.0)
    Test.ExpectEqual(Clamp(2.0, 0.0, 3.0), 2.0)
}
```

```flick solution
module answer

public function float32 Clamp(float32 value, float32 low, float32 high)
{
    return value.Maximum(low).Minimum(high)
}
```

## 21 AdvancePositions

Напиши модуль `answer` с открытой realtime-функцией `Advance`: каждая позиция массива
сдвигается на `velocity.Scaled(seconds)` (векторы SIMD `vector3_float32`).
Подпись: `public realtime function void Advance(exclusive Array<vector3_float32> positions,
vector3_float32 velocity, float32 seconds)`.

```flick tests
module answer

test AdvanceWorks
{
    region frame capacity 4096
    {
        var positions = match (frame.NewArray(2, vector3_float32.Filled(0.0)))
        {
            Ok(created) => created
            Error(_) => return
        }
        Advance(positions, vector3_float32.Filled(2.0), 0.5)
        Test.ExpectEqual(positions[0].x, 1.0)
        Test.ExpectEqual(positions[1].z, 1.0)
    }
}
```

```flick solution
module answer

public realtime function void Advance(
    exclusive Array<vector3_float32> positions,
    vector3_float32 velocity,
    float32 seconds
)
{
    for (exclusive vector3_float32 position in positions)
    {
        position = position + velocity.Scaled(seconds)
    }
}
```

## 22 SquaresInRegion

Напиши модуль `answer` с открытой функцией `Squares`: выделяет в регионе вызывающего
массив из `count` элементов, где элемент с номером i равен i² (номера с нуля).
Подпись: `public function Result<Array<int32>, MemoryError> Squares(shared Region frame,
index count)`.

```flick tests
module answer

test SquaresWorks
{
    region frame capacity 4096
    {
        let squares = match (Squares(frame, 4))
        {
            Ok(created) => created
            Error(_) => return
        }
        Test.ExpectEqual(squares.count, 4)
        Test.ExpectEqual(squares[0], 0)
        Test.ExpectEqual(squares[1], 1)
        Test.ExpectEqual(squares[3], 9)
    }
}
```

```flick solution
module answer

public function Result<Array<int32>, MemoryError> Squares(shared Region frame, index count)
{
    var values = try frame.NewArray(count, 0)
    mutable int32 number = 0
    for (exclusive int32 value in values)
    {
        value = number * number
        number = number + 1
    }
    return ok(values)
}
```

## 23 ScaledCopy

Напиши модуль `answer` с открытой функцией `ScaledCopy`: копия массива в регионе
вызывающего, каждый элемент умножен на `factor`; исходный массив не меняется.
Подпись: `public function Result<Array<int32>, MemoryError> ScaledCopy(shared Region frame,
Array<int32> values, int32 factor)`.

```flick tests
module answer

constant Array<int32> Sample = [1, 2, 3]

test ScaledCopyWorks
{
    region frame capacity 4096
    {
        let copy = match (ScaledCopy(frame, Sample, 3))
        {
            Ok(created) => created
            Error(_) => return
        }
        Test.ExpectEqual(copy[0], 3)
        Test.ExpectEqual(copy[2], 9)
        Test.ExpectEqual(Sample[0], 1)
    }
}
```

```flick solution
module answer

public function Result<Array<int32>, MemoryError> ScaledCopy(
    shared Region frame,
    Array<int32> values,
    int32 factor
)
{
    var copy = try frame.CopyOf(values)
    for (exclusive int32 value in copy)
    {
        value = value * factor
    }
    return ok(copy)
}
```

## 24 ScoreText

Напиши модуль `answer` с открытой функцией `ScoreText`: текст вида `Счёт: 42`
(ровно такой вид, с пробелом после двоеточия), созданный в регионе вызывающего.
Подпись: `public function Result<Text, MemoryError> ScoreText(shared Region frame,
int32 score)`.

```flick tests
module answer

test ScoreTextWorks
{
    region frame capacity 4096
    {
        let line = ScoreText(frame, 42)
        Test.Expect(line.IsOk())
        Test.ExpectEqual(line.Or(""), "Счёт: 42")
    }
}
```

```flick solution
module answer

public function Result<Text, MemoryError> ScoreText(shared Region frame, int32 score)
{
    return frame.TextOf($"Счёт: {score}")
}
```

## 25 JoinWithSpace

Напиши модуль `answer` с открытой функцией `JoinWithSpace`: два текста через один
пробел, новый текст в регионе вызывающего.
Подпись: `public function Result<Text, MemoryError> JoinWithSpace(shared Region frame,
Text first, Text second)`.

```flick tests
module answer

test JoinWithSpaceWorks
{
    region frame capacity 4096
    {
        let line = JoinWithSpace(frame, "привет", "мир")
        Test.Expect(line.IsOk())
        Test.ExpectEqual(line.Or(""), "привет мир")
    }
}
```

```flick solution
module answer

public function Result<Text, MemoryError> JoinWithSpace(
    shared Region frame,
    Text first,
    Text second
)
{
    let joined = try frame.Concatenate(first, " ")
    return frame.Concatenate(joined, second)
}
```

## 26 WeekdayName

Напиши модуль `answer` с открытой функцией `WeekdayName`: название дня недели по номеру
(0 — «пн», 1 — «вт», … 6 — «вс»); номер вне 0..6 — `None`. Названия храни в постоянной
таблице. Подпись: `public function Option<Text> WeekdayName(index number)`.

```flick tests
module answer

test WeekdayNameWorks
{
    Test.ExpectEqual(WeekdayName(0).Or(""), "пн")
    Test.ExpectEqual(WeekdayName(6).Or(""), "вс")
    Test.Expect(WeekdayName(7).IsNone())
}
```

```flick solution
module answer

constant Array<Text> Names = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"]

public function Option<Text> WeekdayName(index number)
{
    if (number >= Names.count)
    {
        return Option.None
    }
    return Option.Some(Names[number])
}
```

## 27 WordCounts

Напиши модуль `answer` с открытой функцией `WordCounts`: хеш-таблица «слово → сколько раз
встретилось» в регионе вызывающего. Используй `standard.collections.HashMap`.
Подпись: `public function Result<HashMap<Text, int32>, MemoryError> WordCounts(
shared Region frame, Array<Text> words)`.

```flick tests
module answer

constant Array<Text> Words = ["кот", "пёс", "кот"]

test WordCountsWorks
{
    region frame capacity 65536
    {
        let counts = match (WordCounts(frame, Words))
        {
            Ok(created) => created
            Error(_) => return
        }
        Test.ExpectEqual(counts.Get("кот").Or(0), 2)
        Test.ExpectEqual(counts.Get("пёс").Or(0), 1)
        Test.Expect(counts.Get("лиса").IsNone())
    }
}
```

```flick solution
module answer

import standard.collections.HashMap

public function Result<HashMap<Text, int32>, MemoryError> WordCounts(
    shared Region frame,
    Array<Text> words
)
{
    var counts = try HashMap.Create(frame, words.count + 1, "", 0)
    for (let word in words)
    {
        let current = counts.Get(word).Or(0)
        let inserted = counts.Insert(word, current + 1)
        if (!inserted)
        {
            return error(MemoryError.RegionFull)
        }
    }
    return ok(counts)
}
```

## 28 QueueSum

Напиши модуль `answer` с открытой функцией `QueueSum`: сложи все числа массива в кольцевую
очередь `standard.collections.RingQueue` (создай её в регионе вызывающего), затем достань
все по порядку и верни их сумму.
Подпись: `public function Result<int32, MemoryError> QueueSum(shared Region frame,
Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 1, 4, 1, 5]

test QueueSumWorks
{
    region frame capacity 65536
    {
        let total = QueueSum(frame, Sample)
        Test.Expect(total.IsOk())
        Test.ExpectEqual(total.Or(0), 14)
    }
}
```

```flick solution
module answer

import standard.collections.RingQueue

public function Result<int32, MemoryError> QueueSum(shared Region frame, Array<int32> values)
{
    var queue = try RingQueue.Create(frame, values.count + 1, 0)
    for (let value in values)
    {
        let pushed = queue.Push(value)
        if (!pushed)
        {
            return error(MemoryError.RegionFull)
        }
    }
    mutable int32 total = 0
    while (!queue.IsEmpty())
    {
        total = total + queue.Pop().Or(0)
    }
    return ok(total)
}
```

## 29 SortWithLibrary

Напиши модуль `answer` с открытой функцией `SortAscending`: сортирует массив по возрастанию,
используя `Sort` из `standard.collections`.
Подпись: `public function void SortAscending(exclusive Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [5, 2, 9, 1, 7]

test SortAscendingWorks
{
    region frame capacity 4096
    {
        var values = match (frame.CopyOf(Sample))
        {
            Ok(created) => created
            Error(_) => return
        }
        SortAscending(values)
        Test.ExpectEqual(values[0], 1)
        Test.ExpectEqual(values[1], 2)
        Test.ExpectEqual(values[2], 5)
        Test.ExpectEqual(values[3], 7)
        Test.ExpectEqual(values[4], 9)
    }
}
```

```flick solution
module answer

import standard.collections.Sort

public function void SortAscending(exclusive Array<int32> values)
{
    Sort(values)
}
```

## 30 SortByHand

Напиши модуль `answer` с открытой функцией `SortByHand`: сортировка вставками, написанная
самостоятельно (без библиотечной сортировки), по возрастанию.
Подпись: `public function void SortByHand(exclusive Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [5, 2, 9, 1, 7]
constant Array<int32> Single = [42]

test SortByHandWorks
{
    region frame capacity 4096
    {
        var values = match (frame.CopyOf(Sample))
        {
            Ok(created) => created
            Error(_) => return
        }
        SortByHand(values)
        Test.ExpectEqual(values[0], 1)
        Test.ExpectEqual(values[4], 9)
        var single = match (frame.CopyOf(Single))
        {
            Ok(created) => created
            Error(_) => return
        }
        SortByHand(single)
        Test.ExpectEqual(single[0], 42)
    }
}
```

```flick solution
module answer

public function void SortByHand(exclusive Array<int32> values)
{
    mutable index place = 1
    while (place < values.count)
    {
        let current = values[place]
        mutable index hole = place
        while (hole > 0 && values[hole - 1] > current)
        {
            values[hole] = values[hole - 1]
            hole = hole - 1
        }
        values[hole] = current
        place = place + 1
    }
}
```

## 31 BinarySearch

Напиши модуль `answer` с открытой функцией `FindIndex`: двоичный поиск числа в массиве,
отсортированном по возрастанию; ответ — номер элемента или `None`.
Подпись: `public function Option<index> FindIndex(Array<int32> values, int32 target)`.

```flick tests
module answer

constant Array<int32> Sorted = [1, 3, 5, 7, 9]
constant Array<int32> Empty = []

test FindIndexWorks
{
    Test.ExpectEqual(FindIndex(Sorted, 5).Or(99), 2)
    Test.ExpectEqual(FindIndex(Sorted, 1).Or(99), 0)
    Test.ExpectEqual(FindIndex(Sorted, 9).Or(99), 4)
    Test.Expect(FindIndex(Sorted, 4).IsNone())
    Test.Expect(FindIndex(Empty, 1).IsNone())
}
```

```flick solution
module answer

public function Option<index> FindIndex(Array<int32> values, int32 target)
{
    mutable index low = 0
    mutable index high = values.count
    while (low < high)
    {
        let middle = low + (high - low) / 2
        if (values[middle] == target)
        {
            return Option.Some(middle)
        }
        if (values[middle] < target)
        {
            low = middle + 1
        }
        else
        {
            high = middle
        }
    }
    return Option.None
}
```

## 32 LargestGeneric

Напиши модуль `answer` с открытой обобщённой функцией `Largest`: наибольший элемент
массива или `None` для пустого; работает для любых сравниваемых типов (например,
`int32` и `Text`). Подпись:
`public function Option<T> Largest<Comparable T>(Array<T> values)`.

```flick tests
module answer

constant Array<int32> Numbers = [3, 9, 4]
constant Array<Text> Words = ["груша", "яблоко", "абрикос"]
constant Array<int32> Empty = []

test LargestWorks
{
    Test.ExpectEqual(Largest(Numbers).Or(0), 9)
    Test.ExpectEqual(Largest(Words).Or(""), "яблоко")
    Test.Expect(Largest(Empty).IsNone())
}
```

```flick solution
module answer

public function Option<T> Largest<Comparable T>(Array<T> values)
{
    if (values.count == 0)
    {
        return Option.None
    }
    mutable T best = values[0]
    for (let value in values)
    {
        if (value > best)
        {
            best = value
        }
    }
    return Option.Some(best)
}
```

## 33 Counter

Напиши модуль `answer` с открытой структурой `Counter` (закрытое поле `int32 value`)
и методами в блоке `extend Counter`: открытая функция `NewCounter()` без `this`
(счётчик с нуля), открытый метод `Increment(exclusive this)` (прибавляет 1),
открытый метод `Value(this)` (текущее значение). Снаружи поле менять нельзя.

```flick tests
module answer

test CounterWorks
{
    var counter = Counter.NewCounter()
    Test.ExpectEqual(counter.Value(), 0)
    counter.Increment()
    counter.Increment()
    Test.ExpectEqual(counter.Value(), 2)
}
```

```flick solution
module answer

public struct Counter
{
    int32 value
}

extend Counter
{
    public function Counter NewCounter()
    {
        return Counter{value: 0}
    }

    public function void Increment(exclusive this)
    {
        this.value = this.value + 1
    }

    public function int32 Value(this)
    {
        return this.value
    }
}
```

## 34 MetersAdd

Напиши модуль `answer` с открытым строгим типом `public distinct type Meters = float32`
и открытой функцией `AddMeters`: сумма двух расстояний в метрах.
Подпись: `public function Meters AddMeters(Meters first, Meters second)`.

```flick tests
module answer

test MetersAddWorks
{
    let total = AddMeters(Meters{1.5}, Meters{2.5})
    Test.ExpectEqual(float32.From(total), 4.0)
}
```

```flick solution
module answer

public distinct type Meters = float32

public function Meters AddMeters(Meters first, Meters second)
{
    return first + second
}
```

## 35 TotalAreaContract

Напиши модуль `answer` с открытым контрактом `Measurable` (метод
`function float32 Area(this)`), открытой структурой `Square` (открытое поле
`float32 side`), которая выполняет контракт (`extend Square fulfills Measurable`),
и открытой обобщённой функцией `TotalArea`: сумма площадей массива фигур.
Подпись: `public function float32 TotalArea<Measurable T>(Array<T> shapes)`.

```flick tests
module answer

constant Array<Square> Squares = [Square{side: 1.0}, Square{side: 2.0}]

test TotalAreaWorks
{
    Test.ExpectEqual(TotalArea(Squares), 5.0)
}
```

```flick solution
module answer

public contract Measurable
{
    function float32 Area(this)
}

public struct Square
{
    public float32 side
}

extend Square fulfills Measurable
{
    public function float32 Area(this)
    {
        return this.side * this.side
    }
}

public function float32 TotalArea<Measurable T>(Array<T> shapes)
{
    mutable float32 total = 0.0
    for (let shape in shapes)
    {
        total = total + shape.Area()
    }
    return total
}
```

## 36 ApplyTwice

Напиши модуль `answer` с открытой функцией `ApplyTwice`: применяет переданную
функцию-значение к числу дважды. Подпись: `public function int32 ApplyTwice(int32 value,
function int32(int32) transform)`.

```flick tests
module answer

function int32 Double(int32 value)
{
    return value * 2
}

test ApplyTwiceWorks
{
    Test.ExpectEqual(ApplyTwice(3, Double), 12)
    Test.ExpectEqual(ApplyTwice(0, Double), 0)
}
```

```flick solution
module answer

public function int32 ApplyTwice(int32 value, function int32(int32) transform)
{
    return transform(transform(value))
}
```

## 37 ParallelFill

Напиши модуль `answer` с открытой функцией `ParallelFill`: выделяет в регионе вызывающего
два массива по `count` элементов, в блоке `parallel` двумя задачами заполняет первый
единицами, второй двойками, и возвращает сумму первых элементов двух массивов.
Подпись: `public function Result<int32, MemoryError> ParallelFill(shared Region frame,
index count)`. Задачи объяви через `task void …(exclusive Array<int32> values, int32 filler)`.

```flick tests
module answer

test ParallelFillWorks
{
    region frame capacity 65536
    {
        let total = ParallelFill(frame, 100)
        Test.Expect(total.IsOk())
        Test.ExpectEqual(total.Or(0), 3)
    }
}
```

```flick solution
module answer

task void Fill(exclusive Array<int32> values, int32 filler)
{
    for (exclusive int32 value in values)
    {
        value = filler
    }
}

public function Result<int32, MemoryError> ParallelFill(shared Region frame, index count)
{
    var first = try frame.NewArray(count, 0)
    var second = try frame.NewArray(count, 0)
    parallel
    {
        Fill(first, 1)
        Fill(second, 2)
    }
    return ok(first[0] + second[0])
}
```

## 38 IncrementAllSplit

Напиши модуль `answer` с открытой функцией `IncrementAll`: прибавляет 1 к каждому элементу
массива, распределяя работу по ядрам через `parallel` и `split`.
Подпись: `public function void IncrementAll(exclusive Array<int32> values)`.

```flick tests
module answer

constant Array<int32> Sample = [3, 1, 4]

test IncrementAllWorks
{
    region frame capacity 4096
    {
        var values = match (frame.CopyOf(Sample))
        {
            Ok(created) => created
            Error(_) => return
        }
        IncrementAll(values)
        Test.ExpectEqual(values[0], 4)
        Test.ExpectEqual(values[1], 2)
        Test.ExpectEqual(values[2], 5)
    }
}
```

```flick solution
module answer

task void AddOne(exclusive Array<int32> part)
{
    for (exclusive int32 value in part)
    {
        value = value + 1
    }
}

public function void IncrementAll(exclusive Array<int32> values)
{
    parallel
    {
        AddOne(split values)
    }
}
```

## 39 CountParallel

Напиши модуль `answer` с открытой функцией `CountParallel`: создаёт в регионе вызывающего
атомарный счётчик `Atomic<int64>` и двумя задачами одного блока `parallel` прибавляет
к нему по `times` единиц; возвращает итог (ровно `2 * times`).
Подпись: `public function Result<int64, MemoryError> CountParallel(shared Region frame,
int64 times)`.

```flick tests
module answer

test CountParallelWorks
{
    region frame capacity 4096
    {
        let total = CountParallel(frame, 1000)
        Test.Expect(total.IsOk())
        Test.ExpectEqual(total.Or(0), 2000)
    }
}
```

```flick solution
module answer

task void Count(shared Atomic<int64> counter, int64 times)
{
    for (let _ in 0..times)
    {
        counter.AddWrapping(1)
    }
}

public function Result<int64, MemoryError> CountParallel(shared Region frame, int64 times)
{
    let counter = try frame.NewAtomic(int64.From(0))
    parallel
    {
        Count(counter, times)
        Count(counter, times)
    }
    return ok(counter.Load())
}
```

## 40 ColumnsTravelled

Напиши модуль `answer` со структурой `Body` (поля `vector3_float32 position`,
`vector3_float32 velocity`) и открытой функцией `Travelled`: создаёт в регионе вызывающего
`Columns<Body>` из `count` тел (позиции — нули, скорости — единицы по всем осям),
сдвигает каждое тело на `velocity.Scaled(seconds)` и возвращает координату x первого тела.
Подпись: `public function Result<float32, MemoryError> Travelled(shared Region frame,
index count, float32 seconds)`.

```flick tests
module answer

test ColumnsTravelledWorks
{
    region frame capacity 65536
    {
        let distance = Travelled(frame, 10, 0.5)
        Test.Expect(distance.IsOk())
        Test.ExpectEqual(distance.Or(0.0), 0.5)
    }
}
```

```flick solution
module answer

struct Body
{
    vector3_float32 position
    vector3_float32 velocity
}

public function Result<float32, MemoryError> Travelled(
    shared Region frame,
    index count,
    float32 seconds
)
{
    let start = Body{position: vector3_float32.Filled(0.0), velocity: vector3_float32.Filled(1.0)}
    var bodies = try frame.NewColumns(count, start)
    for (let place in 0..bodies.count)
    {
        bodies[place].position = bodies[place].position + bodies[place].velocity.Scaled(seconds)
    }
    return ok(bodies[0].position.x)
}
```