# Стандартная библиотека Flick, версия 1

> Библиотека написана на самом Flick: `library/standard`. Её тексты встроены в компилятор,
> поэтому модули `standard.*` доступны любой программе без настройки. Обобщённые функции
> переводятся в машинный код, только если программа ими пользуется.

Подключение — обычным `import` (или полным путём `standard.collections.RingQueue`):

```flick
import standard.collections.RingQueue
import standard.math.Clamp
```

Проверки библиотеки: `flick test library/standard` (выполняются и при `cargo test`).

## `standard.collections`

Поля коллекций закрыты: их меняют только методы, поэтому очередь и список всегда
согласованы. Коллекции не выделяют память сами: место берётся один раз в регионе при создании, а
добавление и удаление — несколько команд процессора. Поэтому все их методы, кроме
`Create`, — `realtime`. `filler` в `Create` — значение для свободных мест (его никто не
прочитает); так в массиве никогда не бывает неинициализированной памяти.

### `RingQueue<T>` — очередь по кругу

| Метод | Что делает |
|---|---|
| `RingQueue.Create(frame, capacity, filler)` | `Result<RingQueue<T>, MemoryError>`: пустая очередь в регионе |
| `queue.Push(value)` | `boolean`: положить в конец; `false` — очередь полна |
| `queue.Pop()` | `Option<T>`: достать самое старое |
| `queue.Peek()` | `Option<T>`: посмотреть самое старое, не доставая |
| `queue.IsEmpty()`, `queue.IsFull()`, `queue.Capacity()`, `queue.Count()` | состояние |
| `queue.Clear()` | очистить |

Для событий ввода, команд потоку отрисовки, звука: производитель кладёт, потребитель
достаёт, память не растёт.

Проход по очереди без извлечения — курсор `Items()`: `for (let event in events.Items())`.

### `FixedList<T>` — список с постоянной ёмкостью

| Метод | Что делает |
|---|---|
| `FixedList.Create(frame, capacity, filler)` | `Result<FixedList<T>, MemoryError>` |
| `list.Add(value)` | `boolean`: добавить в конец; `false` — список полон |
| `list.RemoveLast()` | `Option<T>` |
| `list.RemoveBySwap(position)` | убрать за постоянное время: на место встаёт последний |
| `list.At(position)` | элемент; номер за пределами списка — остановка программы |
| `list.Items()` | срез всех элементов: для `for` и `for (exclusive ...)` |
| `list.IsEmpty()`, `list.Capacity()`, `list.Count()`, `list.Clear()` | состояние |

Элементы лежат подряд — проход по частицам, снарядам, видимым объектам кадра идёт по
памяти без скачков, это самый быстрый случай для кэша процессора.

### `List<T>` — растущий список

| Метод | Что делает |
|---|---|
| `List.Create(frame, capacity, filler)` | `Result<List<T>, MemoryError>` |
| `list.Add(frame, value)` | `Result<void, MemoryError>`: добавить в конец; когда места нет, массив растёт |
| `list.RemoveLast()` | `Option<T>` |
| `list.RemoveBySwap(position)` | убрать за постоянное время: на место встаёт последний |
| `list.At(position)` | элемент; номер за пределами списка — остановка программы |
| `list.Items()` | срез всех элементов: для `for` и `for (exclusive ...)` |
| `list.IsEmpty()`, `list.Capacity()`, `list.Count()`, `list.Clear()` | состояние |

Рост: если массив списка — последнее выделение региона, он продлевается на месте
(`frame.GrowArray`), иначе выделяется новый блок вдвое больше и элементы копируются
(старый блок остаётся занятым до конца региона). Регион передаётся в `Add`: выделение
памяти видно в вызове (решение автора 02.01.2027). `filler` заполняет новые места при росте.
Все методы `realtime`: рост — сдвиг указателя, копирование ограничено числом элементов.

### `HashMap<Hashable K, V>` — хеш-таблица

| Метод | Что делает |
|---|---|
| `HashMap.Create(frame, capacity, keyFiller, valueFiller)` | `Result<HashMap<K, V>, MemoryError>`: мест вдвое больше `capacity` (степень двойки) |
| `map.Insert(key, value)` | `boolean`: положить или заменить; `false` — таблица полна (без выделения памяти) |
| `map.Add(frame, key, value)` | `Result<void, MemoryError>`: положить или заменить; когда места нет, таблица растёт вдвое |
| `map.Get(key)` | `Option<V>` |
| `map.Contains(key)`, `map.Remove(key)`, `map.Count()`, `map.Capacity()`, `map.Clear()` | |

Открытая адресация с линейным поиском, заполнение не больше половины. Все методы, кроме
`Create`, — `realtime`: поиск ограничен числом мест. Ключ — любой `Hashable` тип.

Рост (`Add`): новый блок вдвое больше в регионе `frame`, все пары перекладываются — места
считаются заново (старый блок остаётся занятым до конца региона). `Insert` остаётся строгим:
без выделения памяти, `false` при заполнении — для кода, где память распределена заранее.

Проход по всем парам — курсор `Entries()`: `for (let entry in scores.Entries())`, у пары
поля `key` и `value`; порядок — по местам таблицы, не по порядку вставки.

### Запросы к массиву с лямбдами

| Функция | Что делает |
|---|---|
| `Find(values, (x) => правило)` | `Option<T>`: первый подошедший элемент, иначе `None` |
| `Any(values, (x) => правило)` | `boolean`: есть ли хоть один (пустой — `false`) |
| `All(values, (x) => правило)` | `boolean`: все ли (пустой — `true`) |
| `CountWhere(values, (x) => правило)` | `index`: сколько подошло |
| `Each(values, (x) => { … })` | действие для каждого элемента; элемент `exclusive` — можно менять |
| `SortBy(values, (a, b) => a < b)` | сортировка по своему правилу (`SortByKey`, `SortByStable` — рядом) |

Правило — лямбда прямо в вызове, она видит локальные переменные вызывающего:
`Find(bodies, (body) => body.distance < limit)`. Для списка — срез: `Find(list.Items(), ...)`.
Все функции `realtime`; вызываемый разворачивается под лямбду — вызов прямой, без замыканий.

### `PriorityQueue<Comparable P, V>` — очередь с приоритетом

| Метод | Что делает |
|---|---|
| `PriorityQueue.Create(frame, capacity, priorityFiller, valueFiller)` | `Result<PriorityQueue<P, V>, MemoryError>` |
| `queue.Add(priority, value)` | `boolean`: `false` — очередь полна |
| `queue.First()`, `queue.RemoveFirst()` | `Option<PriorityQueueEntry<P, V>>` (поля `priority`, `value`): наименьший приоритет — первым |
| `queue.Count()`, `queue.Capacity()`, `queue.IsEmpty()`, `queue.Clear()` | |

Двоичная пирамида: добавление и извлечение за O(log n), без памяти после создания. Для
поиска пути (A*, Дейкстра: приоритет — длина пути), таймеров и событий (приоритет —
время). Порядок равных приоритетов не задан.

### `BitSet` — множество номеров по биту

| Метод | Что делает |
|---|---|
| `BitSet.Create(frame, capacity)` | `Result<BitSet, MemoryError>`: ёмкость округляется вверх до кратной 64 |
| `set.Include(n)`, `set.Exclude(n)`, `set.Contains(n)` | один номер; номер за ёмкостью останавливает программу |
| `set.Count()`, `set.IsEmpty()`, `set.IncludeAll()`, `set.ExcludeAll()` | `Count` — командой `popcnt` по словам |
| `set.IncludeAllOf(other)`, `set.KeepOnlyIn(other)`, `set.ExcludeAllOf(other)` | объединение, пересечение, разность (множества одной ёмкости) |
| `set.ContainsAllOf(other)`, `set.Overlaps(other)` | «есть все компоненты», «есть общий» |
| `set.NextFrom(n)` | `Option<index>`: наименьший номер не меньше `n` |
| `for (let n in set.Items())` | номера по возрастанию; пустые слова пропускаются, номер в слове находит `tzcnt` |

Маски компонентов сущностей (`entity.ContainsAllOf(required)`), видимые объекты кадра,
занятые клетки. Копия `BitSet` делит слова с оригиналом (как любой массив региона).

### `SlotPool<T>` и `Handle` — объекты с дескрипторами

| Метод | Что делает |
|---|---|
| `SlotPool.Create(frame, capacity, filler)` | `Result<SlotPool<T>, MemoryError>` |
| `pool.Add(value)` | `Option<Handle>`: положить объект; `None` — мест нет |
| `pool.Get(handle)` | `Option<T>`: объект или `None`, если его удалили |
| `pool.Set(handle, value)`, `pool.Remove(handle)` | `boolean`: `false`, если дескриптор устарел |
| `pool.Contains(handle)`, `pool.Count()`, `pool.Capacity()` | состояние |

Дескриптор — номер места и поколение (8 + 4 байта). Удаление увеличивает поколение,
поэтому старый дескриптор не находит объект, который потом занял то же место. Так
связываются долгоживущие объекты (снаряд → цель) вместо ссылок.

### Сортировка

| Функция | Что делает |
|---|---|
| `Sort(values)` | по возрастанию на месте, для любого `Comparable` (и срезов: `Sort(values[10..20])`) |
| `IsSorted(values)` | проверка порядка |
| `FirstNotLess(values, value)` | двоичный поиск в отсортированном: номер первого элемента, не меньшего `value` (место вставки) |
| `FindSorted(values, value)` | `Option<index>`: номер равного элемента (первого из равных) |

| `SortBy(values, isBefore)` | любой тип по правилу `realtime function boolean(T, T)`: `SortBy(enemies, IsCloser)` |
| `SortByKey(values, key)` | по числу-ключу `realtime function float32(T)`: `SortByKey(sprites, DepthOf)` — ключ считается заново при каждом сравнении, поэтому дешёвый (поле) |
| `SortByStable(values, scratch, isBefore)` | как `SortBy`, но равные остаются в исходном порядке; `scratch` — массив той же длины (обычно из кадрового региона) |

`Sort`, `SortBy`, `SortByKey` — пирамидальная сортировка: O(n log n) в худшем случае, без
рекурсии и без памяти — `realtime`. `SortByStable` — слияние: вставками по 16, затем
слияние снизу вверх через `scratch`; тоже O(n log n) и `realtime`. Стабильность нужна,
когда порядок равных виден: прозрачные спрайты одной глубины не должны мерцать от кадра к кадру.

## `standard.math`

| Функция | Что делает |
|---|---|
| `Minimum(a, b)`, `Maximum(a, b)` | для любого `Comparable` типа |
| `Clamp(value, lowest, highest)` | значение в границах (включительно) |
| `Sum(values)` | сумма массива любого числового типа (`<Number T>`); у пустого — 0 |
| `Interpolate(from, to, amount)` | точка между `from` и `to` (`float32`) |
| `Sine(radians)`, `Cosine(radians)` | `float32`, погрешность < 10⁻⁶; только сложения и умножения — ответ одинаков на любом процессоре, можно в константах |
| `Tangent(radians)`, `TangentInverse(value)`, `TangentInverse2(y, x)`, `SineInverse(value)`, `CosineInverse(value)` | `float32`, погрешность < 10⁻⁶, тоже только сложения, умножения, деления (и корень у `SineInverse`/`CosineInverse`) — одинаково везде; `TangentInverse2` — угол точки от −π до π |
| `Pi`, `PiHalf`, `PiDouble` | постоянные |
| `Exponential(x)`, `Logarithm(x)`, `Power(base, exponent)`, `LogarithmOfTwo` | eˣ, ln x, xʸ (`float32`): только сложения, умножения и биты числа — одинаково везде, можно в константах; погрешность eˣ и ln x — меньше единицы последнего знака `float32` (≈10⁻⁷), у `Power` растёт с \|y·ln x\| |
| `InterpolateInverse(from, to, value)`, `Remap(value, fromLow, fromHigh, toLow, toHigh)` | где значение между концами; перевод из одного отрезка в другой |
| `SmoothStep(low, high, value)`, `SmoothStepSmoother(...)` | плавные ступеньки 0 → 1 (`3t² − 2t³`, `6t⁵ − 15t⁴ + 10t³`) |
| `Damp(current, target, rate, seconds)`, `DampVector3(...)` | приближение к цели, не зависящее от частоты кадров: за секунду остаётся `e^(−rate)` расстояния (камера, сглаживание ввода) |
| `MoveTowards(current, target, maximumStep)`, `WrapAngle(radians)` | шаг к цели без перелёта; угол в −π…π |
| `CatmullRom(a, b, c, d, amount)`, `CubicBezier(start, startHandle, endHandle, end, amount)` | точки кривых `vector3_float32`: сплайн через все точки пути (от `b` к `c`) и кривая Безье |
| `EaseIn/Out/InOutQuadratic`, `EaseIn/Out/InOutCubic`, `EaseBackOut`, `EaseElasticOut`, `EaseBounceOut` | кривые движения 0 → 1 для интерфейса и анимации |
| `Noise3(point)`, `Noise2(point)`, `NoiseFractal3(point, octaves)`, `NoiseFractal2(...)` | градиентный шум Перлина (улучшенный, 2002): плавное поле около −1…1, ноль на целой решётке, период 256; фрактальный — слои вдвое мельче и слабее. Рельеф, облака, огонь, дрожание камеры; совпадает с образцом Перлина до 10⁻⁶ |

`Matrix4` — матрица 4×4 по столбцам (`column0`…`column3` — `vector4_float32`):
`Identity()`, `Translation(x, y, z)`, `Scaling(x, y, z)`, `RotationAroundX/Y/Z(radians)`,
`matrix * point` (`Transform`; точка — `w = 1`, направление — `w = 0`), `a * b`
(`Multiply`: сначала `b`, потом `a`), `Transposed()`, `Inverse()` (`Option`: у сплющивающей
матрицы обратной нет), камера: `LookAt(eye, target, up)` (мир → пространство камеры, она смотрит
вдоль −Z) и `Perspective(verticalRadians, aspect, near, far)` (для Vulkan: глубина 0…1, ось Y
экрана вниз). Всё `realtime` и `compile_time`: матрицы-константы считает компилятор.

`Quaternion` — поворот в 3D четырьмя числами (`parts`: `x, y, z` — ось × синус половины
угла, `w` — косинус половины угла), без «складывания осей» углов Эйлера:
`Identity()`, `AroundAxis(axis, radians)` (ось любой ненулевой длины), `a * b`
(`Multiply`: сначала `b`, потом `a`), `Inverse()`, `Normalized()` (после многих умножений),
`rotation * point` (`Rotate`), `Interpolate(target, amount)` (по кратчайшему пути; нормированное
смешивание — коротко и одинаково на любом процессоре), `ToMatrix()`. Там же
`Cross(left, right)` — векторное произведение `vector3_float32`. Всё `realtime` и
`compile_time`.

## `standard.geometry`

Фигуры для проверок «что где»: отбрасывание невидимого до отправки видеокарте (главный
способ держать FPS в большой сцене), столкновения, выбор мышью и выстрелы. Всё `realtime` и
`compile_time`.

| Тип | Что умеет |
|---|---|
| `Box` (`lowest`, `highest`) — коробка вдоль осей | `Box.Around(center, halfSize)`, `Center()`, `HalfSize()`, `Contains(point)`, `Overlaps(box)`, `Merged(box)`, `Transformed(matrix)` — коробка вокруг повёрнутой и сдвинутой (не меньше точной фигуры) |
| `Sphere` (`center`, `radius`) | `Contains(point)`, `Overlaps(sphere)`, `OverlapsBox(box)`, `OverlapsTriangle(triangle)`, `PushOutOfTriangle(triangle)` |
| `Plane` (`normal` длины 1, `offset`) | `Plane.Through(point, normal)`, `Plane.FromParts(a, b, c, d)`, `DistanceTo(point)` — со знаком |
| `Ray` (`origin`, `direction`) | `PointAt(t)`, `HitPlane(plane)`, `HitSphere(sphere)`, `HitBox(box)`, `HitTriangle(triangle)` (с любой стороны; Мёллер — Трумбор) → `Option<float32>`: первое `t ≥ 0` (в долях `direction`; луч изнутри — точка выхода у шара, 0 у коробки) |
| `Triangle` (`first`, `second`, `third`; лицо — против часовой стрелки) | `Normal()` (длины 1; у вырожденного — нули), `ClosestPoint(point)` (Эриксон, без корней), `Bounds()` — коробка для `SpatialGrid` |
| `Capsule` (`start`, `end`, `radius`) — тело персонажа | `ClosestAxisPoint(point)`, `Contains(point)`, `OverlapsSphere(sphere)`, `OverlapsCapsule(capsule)`, `PushOutOfTriangle(triangle)` |
| `Frustum` — видимая камерой область | `Frustum.FromMatrix(projection * view)` (по правилам Vulkan, глубина 0…1), `MayContainSphere(sphere)`, `MayContainBox(box)` |

```flick
let camera = Frustum.FromMatrix(Matrix4.Perspective(fov, aspect, 0.1, 500.0) * view)
for (let model in models.Items())
{
    if (camera.MayContainBox(model.bounds.Transformed(model.place)))
    {
        visible.Add(model)
    }
}
```

Проверки видимости осторожные: у угла пирамиды фигура, которая чуть снаружи, может
получить «да» (её просто нарисуют), но видимая никогда не получит «нет».

**Персонаж и стены.** `PushOutOfTriangle` у шара и капсулы — самый короткий сдвиг, после
которого фигура только касается треугольника (`None` — не пересекаются); центр в самой
плоскости выталкивается к лицу. Шаг персонажа: сдвинуть капсулу, взять из `SpatialGrid`
треугольники рядом и прибавить сдвиги от каждого задетого — персонаж стоит на полу и
скользит вдоль стен. `ClosestPointOnSegment(start, end, point)` — общая функция. Проверено
против перебора точек треугольника и отрезков.

### `SpatialGrid` — поиск соседей

Кто может касаться этой коробки — без перебора всех пар (10 000 объектов — 50 миллионов
пар; с сеткой — несколько ячеек на объект). Мир делится на кубы со стороной `cellSize`;
ячейки не хранятся все — номер ячейки перемешивается в номер корзины, поэтому мир не
ограничен.

| Метод | Что делает |
|---|---|
| `SpatialGrid.Create(frame, objectCapacity, entryCapacity, cellSize)` | `Result<SpatialGrid, MemoryError>`: объекты с номерами `0..objectCapacity`, записей — `entryCapacity` (объект на границе ячеек — несколько записей) |
| `grid.Insert(object, box)` | `boolean`: `false` — номер вне сетки, коробка задевает больше 64 ячеек или записи кончились |
| `grid.Query(box, found)` | объекты, чьи коробки пересекаются с `box`, — в `FixedList<uint32>`, каждый один раз |
| `grid.Clear()`, `grid.EntryCount()` | новый кадр: всё убрать, память остаётся |

```flick
grid.Clear()
for (let place in 0..bodies.count)
{
    let _ = grid.Insert(uint32.FromWrapping(place), bodies[place].box)
}
found.Clear()
let _ = grid.Query(player.box, found)
for (let other in found.Items())
{
    // точная проверка и ответ на столкновение
}
```

Сторона ячейки — примерно размер типичного объекта. Все методы, кроме `Create`, —
`realtime`. Проверено против перебора всех объектов.

## `standard.compression`

Распаковка DEFLATE (RFC 1951) — то, чем сжаты PNG, zip и gzip:
`InflateZlib(frame, data, capacity)` (с заголовком и суммой Adler-32, RFC 1950) и
`InflateRaw(frame, data, capacity)` → `Result<Array<uint8>, InflateError>`; `InflateError`:
`Damaged`, `TooLarge` (распакованное длиннее `capacity`), `RegionFull`. Результат — в регионе,
размер места задаёт вызывающий (у форматов он известен заранее): память берётся один раз.
`Adler32(bytes)` и `Crc32(bytes)` — контрольные суммы (CRC-32 — та же у PNG, zip, gzip).
Проверено на данных настоящего zlib: несжатые блоки, постоянные и свои коды, длинные
повторы, поток из нескольких блоков.

Сжатие: `DeflateZlib(frame, data)` и `DeflateRaw(frame, data)` →
`Result<Array<uint8>, MemoryError>`; результат — в `frame` ровно своей длины, рабочие
таблицы (около 400 КБ и выход с запасом) — во внутреннем регионе только на время сжатия.

- Повторы ищутся по цепочкам мест с тем же началом из трёх байтов (окно 32 КБ, до 128
  мест), с «ленивым» выбором: если со следующего байта повтор длиннее, текущий байт идёт как есть.
- Каждый блок (16384 символа) записывается самым коротким из трёх способов: свои коды
  Хаффмана (длина кода — не больше 15 битов, код всегда полный), постоянные коды или как
  есть (случайные данные почти не растут).
- Сжатое распаковывает и `InflateZlib`, и zlib. Степень сжатия — как у zlib уровня 6
  (исходники компилятора: 586 992 → 115 070 байтов, у zlib — 115 607); скорость около
  12 МБ/с.

## `standard.image`

`DecodePng(frame, bytes)` → `Result<Image, ImageError>` — картинка PNG: все виды цвета
(серый, RGB, палитра, серый с прозрачностью, RGBA), прозрачность `tRNS`, глубины 1, 2, 4,
8, 16 бит (16 — старший байт), все пять фильтров строк, данные в нескольких кусках `IDAT`;
контрольные суммы CRC-32 проверяются. Картинка через строку (Adam7) — `Unsupported`.
Сжатые и распакованные строки живут во временном регионе внутри функции; в `frame` остаётся
только готовая картинка. Проверено на файлах всех видов, сверенных с независимым декодером.

`EncodePng(frame, image)` → `Result<Array<uint8>, MemoryError>` — запись картинки в PNG
(RGBA по 8 бит): для скриншотов, сохранений, отладки шейдеров. Фильтр каждой строки — тот
из пяти, после которого сумма модулей байтов меньше (как в libpng); сжатие — `DeflateZlib`.
Размер — как у Pillow; файл читают `DecodePng` и Pillow.

`DecodeQoi(frame, bytes)` → `Result<Image, ImageError>` — картинка формата QOI
(qoiformat.org): без потерь, как PNG, но устроен проще и разбирается в разы быстрее. `Image` — `width`, `height` и `pixels`: байты RGBA строками сверху вниз, как
у текстуры видеокарты. `ImageError`: `WrongFormat`, `Unsupported`, `Damaged`, `RegionFull`. Точки и таблица
недавних цветов (256 байт) — в регионе `frame`.

`TextureFromImage(image, mipmaps)` → `Result<GpuTexture, GpuError>` — картинка сразу в
текстуру sRGB (`Gpu.NewTextureSrgb` + `WritePixels`; байты PNG и QOI — уже sRGB, чтение даёт
линейную яркость); `mipmaps = true` — ещё и уровни детализации (`BuildMipmaps`, для 3D).
Пример ниже делает то же вручную — с текстурой UNORM, где байты читаются как есть.

```flick
may_block function Result<GpuTexture, LoadError> LoadTexture(shared Region level, Text path)
{
    let bytes = match (level.ReadFile(path))
    {
        Ok(bytes) => bytes
        Error(_) => return error(LoadError.Missing)
    }
    let image = match (DecodePng(level, bytes))
    {
        Ok(image) => image
        Error(_) => return error(LoadError.Broken)
    }
    let black = vector4_float32{x: 0.0, y: 0.0, z: 0.0, w: 1.0}
    var texture = match (Gpu.NewTexture(image.width, image.height, black))
    {
        Ok(texture) => texture
        Error(_) => return error(LoadError.NoMemory)
    }
    if (!texture.WritePixels(image.pixels))
    {
        return error(LoadError.Broken)
    }
    return ok(texture)
}
```

## `standard.audio`

Звук — вычисления: разбор файлов и смешивание голосов. Вывод на звуковую карту — дело
системы (этап Clutch OS); ей достаётся готовый буфер.

### Звук и WAV

| Что | Что делает |
|---|---|
| `Sound` | `sampleRate`, `channels` (1 или 2), `samples` — `float32` от −1 до 1, по каналам подряд (левый, правый, …) |
| `sound.FrameCount()`, `sound.Seconds()` | моментов на канал и длина в секундах |
| `DecodeWav(frame, bytes)` | `Result<Sound, AudioError>`: целые отсчёты 8 (без знака), 16, 24, 32 бита и дробные 32 бита; моно и стерео; вид `WAVE_FORMAT_EXTENSIBLE` с теми же данными; лишние блоки (`LIST` и др.) пропускаются |
| `AudioError` | `WrongFormat`, `Unsupported` (сжатие, больше двух каналов), `Damaged`, `RegionFull` |

### Ogg Vorbis

| Что | Что делает |
|---|---|
| `DecodeOggVorbis(frame, bytes)` | `Result<Sound, AudioError>`: весь файл сразу в `float32` — для коротких звуков. Моно и стерео, любые размеры блоков, пол вида 1, остатки видов 0, 1 и 2, связанные пары каналов. Длина — по отметке времени последней страницы, как у libvorbis. Пол вида 0 (устаревший, кодировщики его не пишут) и больше двух каналов — `Unsupported` |
| `OpenOggVorbis(frame, bytes)` | `Result<VorbisStream, AudioError>`: поток для музыки — сжатые пакеты, настройка и буферы в `frame`, звук кусками по запросу. Байты файла после открытия не нужны (пакеты скопированы) |
| `OggVorbisMemory(bytes)` | `Result<index, AudioError>`: сколько байтов региона займёт `OpenOggVorbis` (по заголовкам, без декодирования; с запасом около 0,5 МБ на полы и остатки) |
| `stream.Read(output)` | следующие `output.count / Channels()` моментов (по каналам подряд); ответ — сколько записано, меньше — поток кончился. `realtime`, память не выделяет |
| `stream.ReadLooping(output)` | то же по кругу: после конца — сразу начало, `output` заполняется всегда |
| `stream.Rewind()`, `Position()`, `FrameCount()`, `SampleRate()`, `Channels()` | в начало (дальше — те же отсчёты до бита), где поток, его длина и вид |

Музыка обычно открывается функцией, которая читает файл во временный регион, а поток кладёт
в регион уровня:

```flick
may_block function Result<VorbisStream, AudioError> LoadMusic(shared Region level, Text path)
{
    region file capacity 16 * 1024 * 1024
    {
        let bytes = match (file.ReadFile(path))
        {
            Ok(found) => found
            Error(_) => return error(AudioError.Damaged)
        }
        return OpenOggVorbis(level, bytes)
    }
}
```

Читается первый логический поток файла; контрольная сумма каждой страницы Ogg проверяется.
Испорченный заголовок — `Damaged`; испорченный пакет звука пропускается (как у libvorbis),
программа не останавливается ни на каких данных. Поток занимает примерно размер файла плюс
0,3–1 МБ (книги кодов и буферы блоков) — в 10–20 раз меньше, чем звук целиком в `float32`.

Обратное MDCT — через комплексное БПФ на N/4 точек (O(N log N)). Проверки: файлы libvorbis
(качество −1, 6, 10; 8000…48000 Гц; короткие и длинные блоки) и встроенного кодировщика
ffmpeg совпадают с декодером libvorbis с точностью до 7·10⁻⁷ (ошибка округления `float32`),
целиком, кусками любой длины и по кругу; около 2400 испорченных вариантов (с верными
контрольными суммами) читаются без остановки. Скорость: 12 секунд стерео 44,1 кГц —
примерно 0,3–0,8 с (собственный кодогенератор).

### `Mixer` — смешивание голосов

| Метод | Что делает |
|---|---|
| `Mixer.Create(frame, voiceCount, outputRate)` | `Result<Mixer, MemoryError>`: голоса и частота вывода (48000 — обычная) |
| `mixer.Play(sound, volume:, pan:, speed:, looping:)` | `Option<VoiceHandle>`; `None` — все голоса заняты. `pan` от −1 (только левый) через 0 (оба на полную) до 1; `speed` — скорость и высота (до 16) |
| `mixer.Stop(handle)`, `mixer.StopAll()`, `mixer.IsPlaying(handle)`, `mixer.PlayingCount()` | старый дескриптор не находит голос, занявший то же место |
| `mixer.SetVolume(handle, volume, pan)`, `mixer.SetSpeed(handle, speed)` | менять на ходу |
| `mixer.Mix(output)` | следующие `output.count / 2` моментов в стерео-буфер; итог ограничен от −1 до 1; доигравшие голоса освобождаются |
| `mixer.MixOnto(output)` | то же, но голоса добавляются к тому, что уже в `output` (к музыке), и ограничивается всё вместе |
| `mixer.SetVolumeMaster(volume)`, `mixer.VolumeMaster()` | общая громкость всего вывода (вместе с музыкой в `MixOnto`) |
| `mixer.SetMuted(muted)`, `mixer.IsMuted()` | заглушить: голоса идут дальше (звук не начинается заново, когда его вернут), вывод — тишина; так делается «без звука в фоне» |
| `ConvertToSigned16(samples, output)` | в 16-битные целые для звуковой карты |

Звук любой частоты пересчитывается к частоте вывода линейной интерполяцией. Место в звуке —
целое с 32 битами дробной части: оно точное и одинаковое на любом процессоре, ошибка не
копится и за час звучания. `Mix` — `realtime`, без выделения памяти.

### `MusicPlayer` — музыка из потока

| Метод | Что делает |
|---|---|
| `MusicPlayer.Create(frame, stream, outputRate)` | `Result<MusicPlayer, MemoryError>`: музыка из `VorbisStream`; в `frame` — буфер куска (1025 моментов) |
| `music.Play(volume, pan, looping)` | с начала; `looping` — по кругу без паузы на стыке |
| `music.Pause()`, `Resume()`, `Stop()`, `IsPlaying()` | пауза с того же места, остановка |
| `music.SetVolume(volume, pan)`, `FadeTo(volume, pan, seconds)`, `FadeOut(seconds)` | громкость сразу, плавно (прямой линией) и затихание с остановкой |
| `music.PlayedFrames()` | сколько моментов потока прозвучало |
| `music.Add(output)` | следующие моменты музыки — добавкой к стерео-буферу, без ограничения итога. `realtime`, память не выделяет |

Кадр звука с музыкой и сменой дорожки:

```flick
realtime function void SoundFrame(
    exclusive Mixer mixer,
    exclusive MusicPlayer calm,
    exclusive MusicPlayer battle,
    exclusive Array<float32> output
)
{
    for (let place in 0..output.count)
    {
        output[place] = 0.0
    }
    calm.Add(output)
    battle.Add(output)
    mixer.MixOnto(output)
}
```

Переход: `calm.FadeOut(2.0)` и `battle.Play(0.0, 0.0, true)` с `battle.FadeTo(1.0, 0.0, 2.0)`.
Пересчёт частоты — та же линейная интерполяция, что у голосов микшера: музыка из потока
совпадает до бита с тем же звуком целиком в голосе `Mixer` (проверено на стыке повтора).

## `standard.font`

Шрифты TrueType (`.ttf`) — для текста в играх и интерфейсе. Шрифт разбирается прямо в байтах
файла (без копирования); глифы рисуются по контуру, без подсказок шрифта (hinting) —
одинаково на любом процессоре.

| Что | Что делает |
|---|---|
| `Font.Parse(bytes)` | `Result<Font, FontError>`: таблицы `head`, `hhea`, `maxp`, `cmap` (форматы 4 и 12 — символы и за пределами BMP), `loca` (обеих длин), `glyf`, `hmtx`, `kern`. `FontError`: `WrongFormat`, `Unsupported` (контуры CFF), `Damaged`, `RegionFull`. Испорченный файл — ошибка, а не остановка программы |
| `font.GlyphOf(character)` | номер глифа символа Unicode (0 — нет в шрифте) |
| `font.Advance(glyph)`, `BearingLeft(glyph)`, `Kerning(left, right)` | шаг глифа, отступ до него, поправка шага пары — в единицах шрифта. Кернинг — из `GPOS` (возможность `kern`: пары глифов и классов, расширения), а если её нет — из таблицы `kern`; совпадает с HarfBuzz на всех проверенных парах |
| `font.UnitsPerEm()`, `Ascent()`, `Descent()`, `LineGap()`, `LineStep()` | размеры шрифта |
| `font.ScaleForPixelsPerEm(pixels)`, `ScaleForPixelHeight(pixels)` | масштаб «точек на единицу» |
| `font.RenderGlyph(frame, glyph, scale)` | `GlyphBitmap` (`width`, `height`, `left`, `top`, `coverage` 0…255): покрытие по точной площади контура; кривые — отрезками с отклонением меньше 1/64 точки; составные глифы со сдвигом, масштабом и поворотом |
| `font.PlaceText(text, scale, placed)` | раскладка строк (`\n` — новая строка) с шагами и кернингом: `GlyphPlaced` (`glyph`, `character`, `x`, `y`) |
| `font.TextWidth(text, scale)` | ширина самой длинной строки |
| `GlyphAtlas.Create(frame, width, height, capacity, scale)` | атлас глифов одного размера на одной картинке покрытия (полками, с промежутком в точку) |
| `atlas.Add(font, glyph)`, `AddText(font, text)`, `Find(glyph)` | положить глиф, все глифы текста, найти место (`GlyphAtlasEntry`: прямоугольник и смещение от пера). Поиск — по таблице, без перебора; при добавлении атлас запоминает шаг глифа, а `AddText` — и символ |
| `atlas.PlaceText(font, text, placed)`, `atlas.TextWidth(font, text)` | раскладка и ширина, как у шрифта (с масштабом атласа, места — те же до бита), но глиф, шаг и кернинг — из таблиц атласа: строка из 60 символов — около 0,6 мкс вместо 18–55. Кернинг всех пар глифов атласа считается, когда глиф добавляется (у первых 512 мест — до 512 КБ; дальше — из шрифта); символы, которых в атласе нет, ищутся в шрифте. Этим путём раскладывают `ShowText` и `TextSlot` |
| `atlas.ToRgba(pixels)` | атлас как RGBA для `GpuTexture.WritePixels`: белый, прозрачность — покрытие |
| `ShowText(corners, start, font, atlas, placed, text, origin, color)` | текст поверх кадра: углы глифов (`TextCorner`, шесть на глиф — два треугольника с картинкой из атласа) в `GpuArray` с места `start`; `origin` — начало линии первой строки в точках кадра; ответ — где продолжать (несколько текстов — один массив) |
| `HideTextAfter(corners, end)` | остаток массива — пустые треугольники: один массив служит текстам разной длины |
| `TextSlot.Create(frame, start, glyphCapacity)`, `slot.ShowText(corners, font, atlas, text, origin, color)`, `slot.HideText(corners)`, `slot.End()`, `slot.RelaidGlyphCount()` | место текста в массиве углов: показывает текст и **раскладывает и перекладывает только изменившийся хвост** — глифы до первого отличного символа стоят на прежних местах (место глифа зависит лишь от символов перед ним), раскладка продолжается с пера после них (`Font.PlaceTextFrom`); сменились начало, цвет или атлас — всё заново. Цена — память прошлого показа (около 20 байтов на глиф) и сравнение строки; не нужно — `ShowText` (раскладывает всё заново, без памяти). Проверено: углы хвоста — и после переводов строк — равны углам полной раскладки |
| `ShadeTextCorner`, `ShadeTextPixel` | шейдеры текста для `Gpu.Draw(ShadeTextCorner, ShadeTextPixel, corners, frame, frameSize, atlasTexture)`: точки кадра → экран, покрытие атласа — прозрачность цвета (`blend: alpha`) |

Рамка картинки — по точкам контура (с управляющими), округлённым до 1/64 точки, как у
FreeType. Проверки — на проверочном шрифте (`tools/font_tests`): картинки глифов совпадают с
FreeType (в худшей точке — до нескольких ступеней из 255), метрики и номера — с fontTools;
300 испорченных копий шрифта программу не останавливают. Сверка на настоящих шрифтах
(DejaVu Sans и Serif, Caladea, Carlito — около 8000 глифов в размерах 9–40 точек): среднее
расхождение с FreeType — около одной ступени из 255, рамка совпадает у 98–100% глифов
(остальные — на 1/64 точки у частей составных глифов). Кернинг тех же шрифтов (5476 пар,
из них 1016 с поправкой) совпадает с HarfBuzz полностью. Испорченная `GPOS` не превращает
вызов в долгий цикл: один вызов просматривает не больше 8 возможностей `kern` и 2048
подтаблиц.

**Сколько это стоит** (строка из 60 символов, машинный код). Раскладка шрифтом
(`font.PlaceText`) — 300–400 нс на символ: номер глифа и кернинг ищутся в таблицах шрифта
(18–23 мкс на строку). Раскладка атласом (`atlas.PlaceText`, ею пользуются `ShowText` и
`TextSlot`) — около 10 нс на символ (0,55–0,6 мкс на строку, в 30–40 раз быстрее): всё
найдено заранее. Цена — один раз, при добавлении глифов: кернинг новой буквы со всеми
прежними (150 символов — 7–10 мс при запуске; новая буква чата в атласе из 150 — около
0,1 мс). `TextSlot`: текст не изменился — 0,2 мкс, изменился последний символ — доли
микросекунды.

**Что повторяется каждый кадр.** Углы — только у изменившегося хвоста текста (`TextSlot`):
у неизменной надписи процессор не перекладывает ничего. Рисование — каждый кадр:
кадр под текстом новый, а это два треугольника на букву (доли микросекунды). Не рисовать
неизменное вовсе можно аппаратными слоями экрана (видеовыход накладывает слой сам) — это
задача драйвера Clutch OS.

Текст кадра — одним рисованием на видеокарте: атлас (глифы — заранее или по мере появления, после
новых — `ToRgba` и `WritePixels` заново), углы всех строк кадра в один массив, один
`Gpu.Draw`. Проверка: точки нарисованной буквы совпадают с покрытием атласа. Пример —
`examples/screen/hud.flick` (частота кадров и строка чата поверх игры, системный шрифт).

Пример — `examples/text`: строка шрифтом TrueType в картинку PNG
(`flick run examples/text -- шрифт.ttf "текст" картинка.png 48`).

## `standard.model`

3D-модели из файлов glTF 2.0 в двоичном виде (`.glb`) — формат, в котором модели отдают
Blender и другие редакторы. Модель читается в один список вершин и один список номеров: узлы
сцены (переносы, повороты, масштабы, вложенность) уже применены, так что вся модель рисуется
одной матрицей.

| Что | Что делает |
|---|---|
| `Model.Parse(frame, bytes)` | `Result<Model, ModelError>`: вершины, номера, части и материалы — в регионе; картинки ссылаются на `bytes` |
| `model.Vertices()` | `Array<ModelVertex>`: `position`, `normal` (длина 1), `textureCoordinate` (0…1, `y` вниз по картинке) |
| `model.Indices()` | `Array<uint32>`: по три номера на треугольник, лицевая сторона — обход против часовой стрелки |
| `model.Parts()` | `Array<ModelPart>`: `firstIndex`, `indexCount`, `material` (`Option<uint32>`) — куски одним материалом |
| `model.Materials()` | `Array<ModelMaterial>`: `baseColor`, `baseColorImage` (`Option<uint32>`), `metallic`, `roughness` |
| `model.ImageCount()`, `ImageBytes(n)` | картинки файла байтами (PNG — `DecodePng`, затем `TextureFromImage`); во внешнем файле — `None` |
| `model.Bounds()` | `Box` вокруг всех вершин — поставить камеру, проверить столкновение |
| `model.TriangleCorners(frame)` | вершины треугольников подряд (по три) — для `Gpu.Draw`, который рисует список треугольников без номеров |

Что читается: сцена `scene` (или первая), узлы с `matrix` или переносом · поворотом ·
масштабом; примитивы-треугольники (точки и линии пропускаются); места `float32`; нормали из
файла (повёрнутые обратной транспонированной матрицей узла — верны и при неравном масштабе)
или, если их нет, по треугольникам (с весом по площади); координаты текстуры `float32` или
целыми с `normalized`; номера `uint8`/`uint16`/`uint32` или без номеров; данные вперемешку
(`byteStride`). `ModelError`: `WrongFormat` (не `.glb`), `Unsupported` (версия не 2,
разреженные данные, внешние файлы буферов, места не `float32`), `Damaged`, `RegionFull`.
Морфы — следующий шаг.

**Скелет и анимация.** У модели со скелетом (первый `skin` файла) вершины несут четыре кости
и их веса (`ModelVertex.joints`, `weights`); такие сетки узел не двигает — их сгибают кости
(так велит glTF). Анимации — переносы, повороты и масштабы узлов по ключам (линейно,
ступенькой, кубические — по самим значениям; повороты — по кратчайшему пути).

| Что | Что делает |
|---|---|
| `model.JointCount()`, `AnimationCount()`, `AnimationDuration(n)` | костей, анимаций, длительность в секундах |
| `ModelPose.Create(frame, model)` | поза: память на узлы и кости, сначала — положение привязки |
| `pose.Update(model, animation, time)` | поза анимации в момент `time` (`realtime`: без памяти); номер за концом списка — положение привязки; по кругу — `time % длительность` |
| `pose.Joints()` | матрицы костей (`мир кости · обратная матрица привязки`) — в `GpuArray<Matrix4>` для вершинного шейдера: место = Σ вес · (кость · место) |
| `pose.NodeMatrix(n)` | мировая матрица узла — предмет в руке, камера на кости |

Пример — `examples/model` с `examples/model/tube.glb` (цилиндр с тремя костями качается).
Проверка — модель с двумя костями и анимацией (линейный поворот, перенос ступенькой) в
шести моментах сверена с позами, посчитанными независимо.

Каждое чтение проверяет границы: испорченный файл даёт `Damaged`, а не остановку. Проверки —
на модели из `tools/model_tests` (узлы, все виды номеров, вперемешку, нормированные
координаты, вычисленные нормали, материалы, картинка PNG) и 300 испорченных копиях.

## `standard.json`

JSON (RFC 8259) — настройки, сохранения, данные уровней, обмен с инструментами.

**Чтение.** `JsonDocument.Parse(frame, text)` разбирает текст за два прохода (проверка
и подсчёт, затем заполнение) в плоский массив узлов ровно нужной длины — около 40 байтов на
значение. Строки без `\` не копируются: это части исходного текста.

| Что | Что делает |
|---|---|
| `JsonDocument.Parse(frame, text)` | `Result<JsonDocument, JsonError>`; `JsonError` — `problem` и `position` (номер байта): `UnexpectedEnd`, `UnexpectedCharacter`, `BadNumber` (`01`, `1.`, `.5`, `+1`), `BadEscape` (в том числе одиночная половина суррогатной пары), `ControlCharacter`, `TooDeep` (глубже 512), `TrailingCharacters`, `RegionFull` |
| `document.Root()`, `ValueCount()` | корневое значение, число значений |
| `value.Kind()` | `JsonKind`: `Null`, `Boolean`, `Number`, `Text`, `Array`, `Object` |
| `value.Boolean()`, `Number()`, `Integer()`, `IsNull()` | значение или `None`, если вид не тот; `Integer` — только целые, точные в `float64` (до 2⁵³) |
| `value.TextIn(frame)` | текст: без `\` — часть исходного, иначе раскрытая копия в регионе |
| `value.Count()`, `Item(n)` | элементы массива (у объекта — значения пар по порядку) |
| `value.Field(name)`, `KeyAt(n)` | поле объекта по имени (ключи сравниваются раскрытыми: `"\u0041"` — это `A`), ключ пары |
| `value.Position()` | номер байта значения в тексте — для сообщений об ошибках в данных |

Числа читаются ближайшим `float64` (как в JavaScript); слишком большие — бесконечность.

**Запись.** `JsonWriter` пишет в буфер постоянной ёмкости: значения, ключи и скобки по
порядку, запятые, кавычки и экранирование — сам. Первая ошибка запоминается, дальнейшие вызовы
ничего не пишут, `Finish` её возвращает — проверять каждый вызов не нужно.

| Что | Что делает |
|---|---|
| `JsonWriter.Create(frame, byteCapacity, indent)` | писатель; `indent` — пробелов на уровень (0 — одной строкой, как `separators=(',',':')` в Python; иначе — как `indent=n`) |
| `BeginObject()`, `EndObject()`, `BeginArray()`, `EndArray()`, `AddKey(name)` | скобки и ключи |
| `AddNull()`, `AddBoolean(value)`, `AddInteger(int64)`, `AddNumber(float64)`, `AddText(text)` | значения; дробные — кратчайшими цифрами (`AppendFloat64`) |
| `Finish(frame)` | `Result<Text, JsonWriteProblem>`: `Full`, `Misplaced` (значение вместо ключа, не та скобка, второй корень, незакрытые скобки), `TooDeep`, `NotFinite` (`NaN` и бесконечности) |
| `Problem()`, `ByteCount()`, `Clear()` | первая ошибка, сколько написано, начать заново |

```flick
var json = try JsonWriter.Create(frame, 4096, 2)
json.BeginObject()
json.AddKey("level")
json.AddInteger(3)
json.AddKey("position")
json.BeginArray()
json.AddNumber(1.5)
json.AddNumber(-0.25)
json.EndArray()
json.EndObject()
let saved = try json.Finish(frame)

let document = try JsonDocument.Parse(frame, saved)
let level = document.Root().Field("level")
```

Проверки: значения, раскрытие `\` и пар суррогатов, правила чисел, 44 неверных текста
с видом ошибки и местом, предел вложенности, точный вид записи (одной строкой и с отступами),
300 случайных `float64` пишутся и читаются обратно до бита, 300 испорченных копий документа
программу не останавливают (а принятые читаются целиком).

## `standard.random`

`RandomNumbers` — xorshift64*, 8 байт состояния: `RandomNumbers.Seeded(seed)`,
`NextUInt64()`, `NextUInt32()`, `NextFloat32()` (0 ≤ x < 1), `NextBelow(limit)` (без
перекоса). Одно зерно — одна последовательность на любом процессоре (повторы, сетевая
игра). Не для криптографии.

## `standard.bytes`

Значения байтами — для файлов сохранений и сетевых пакетов. Числа — «младший байт
первым» (как в памяти x86-64 и ARM; «сетевой» порядок старым байтом вперёд — наследие, нам
не нужен), без выравнивания.

`ByteWriter` — буфер постоянной ёмкости в регионе, запись разрешена в `realtime`:
`ByteWriter.Create(frame, byteCapacity)`, `WriteUInt8/16/32/64`, `WriteInt8/16/32/64`,
`WriteFloat32/64` (биты IEEE 754 — `-0.0` и NaN точно), `WriteBoolean` (байт 0/1),
`WriteCompactUnsigned(uint64)` и `WriteCompactInteger(int64)` (1–10 байтов, LEB128; у
целых со знаком знак в младшем бите — малые по модулю числа короткие), `WriteBytes(bytes)`
(как есть), `WriteText(text)` (длина компактно, затем UTF-8). Запись ничего не отвечает:
если места не хватило, сборщик это помнит и дальше не пишет, а `Bytes()` →
`Result<Array<uint8>, ByteWriteError>` даёт `Full` — проверка одна, и её не забыть.
`IsIncomplete()`, `ByteCount()`, `ByteCapacity()`, `Clear()`.

`ByteReader.Create(bytes)` читает по порядку теми же именами (`ReadUInt32`, `ReadFloat32`,
`ReadCompactInteger`, …), каждое чтение — `Result<T, ByteReadError>`: `TooShort` (байты
кончились), `Invalid` (у `boolean` не 0/1, компактное число длиннее 10 байтов или больше
`uint64`, текст — не UTF-8), `RegionFull`. Испорченный пакет — ошибка, а не остановка; при
ошибке место чтения не сдвигается. `ReadBytes(count)` — срез без копии, `ReadText(frame)` —
копия в регион. `Position()`, `RemainingCount()`, `IsAtEnd()`.

```flick
function Result<PlayerState, ByteReadError> ReadPlayer(exclusive ByteReader packet)
{
    let x = try packet.ReadFloat32()
    let health = try packet.ReadUInt16()
    return ok(PlayerState{x: x, health: health})
}
```

## `standard.time`

Дата и время по календарю — из часов системы (`Clock.UnixNanoseconds`,
`Clock.LocalOffsetSeconds`, ниже). Для промежутков (кадр, таймер) — только
`Clock.Nanoseconds`: часы системы могут перевести.

| Вызов | Что делает |
|---|---|
| `DateTimeOf(unixNanoseconds, offsetSeconds)` | `DateTime` момента в поясе со сдвигом от UTC; `realtime`, `compile_time` |
| `UnixNanosecondsOf(moment, offsetSeconds)` | обратно → `Option<int64>`; `None` — 30 февраля, 13-й месяц или момент вне 1677–2262 |
| `UtcNow()` | сейчас по UTC; `realtime` |
| `LocalNow()` | сейчас по местному времени системы (с летним); `may_block` |
| `IsLeapYear(year)`, `DaysInMonth(year, month)` | правила григорианского календаря |
| `moment.AppendTo(builder)` | `2026-11-07 20:24:05` в `TextBuilder` (ISO 8601 с пробелом) |
| `moment.AppendDateTo(builder)`, `AppendTimeTo(builder)` | `2026-11-07` и `20:24:05` по отдельности |

`DateTime`: `year` (`int32`), `month` 1…12, `day` 1…31, `hour`, `minute`, `second`
(`uint8`), `nanosecond` (`uint32`), `weekday` — `Weekday.Monday` … `Weekday.Sunday` (неделя
по ISO 8601). Календарь — григорианский и до 1582 года (пролептический); счёт — Говарда
Хиннанта, без таблиц и циклов. Сверено с Python `datetime` (века 1700, 1900, 2100, край
2262); туда и обратно — 16 000 моментов на всём диапазоне `int64` в четырёх поясах.

## `standard.text`

`TextBuilder` собирает текст из частей в буфере постоянной ёмкости: добавление не выделяет
память и разрешено в `realtime`, готовый текст копируется в регион один раз.

| Метод | Что делает |
|---|---|
| `TextBuilder.Create(frame, byteCapacity)` | пустой сборщик в регионе: `Result<TextBuilder, MemoryError>` |
| `Append(text)`, `AppendCharacter(code)` | текст, символ по коду Unicode; `false` — не поместилось (или не символ), ничего не добавлено |
| `AppendInteger(int64)`, `AppendUnsigned(uint64)` | число десятичными цифрами, как у `Console.Print` |
| `AppendDecimal(float32, digits)` | дробное с `digits` знаками после точки (0…9), до ближайшего, посередине — к чётному (`3.14`, `60.0`); одинаково на любом процессоре; `NaN`, `inf`, `-inf` |
| `AppendFloat64(value)`, `AppendFloat32(value)` | дробное кратчайшими цифрами, которые читаются обратно в то же число до бита (`0.1`, а не `0.1000000000000000055…`; у `float32` — по его точности), в записи JavaScript и JSON: `100`, `1.5e-7`, `1e+21`, `-0`. Цифры ищутся точно (большие целые, алгоритм Бёргера — Дибвига), ровно посередине — чётная. Сверено с Python и numpy на 1254 числах |
| `ByteCount()`, `ByteCapacity()`, `Clear()` | сколько собрано, сколько помещается, начать заново |
| `RemoveLastCharacter()` | убирает последний символ (все его байты UTF-8) — Backspace в поле ввода; `false` — пусто |
| `Truncate(byteCount)` | оставляет первые `byteCount` байтов (граница символа, например прежний `ByteCount()`) — отмена добавленного после |
| `ToText(frame)` | `Result<Text, TextError>`: копия собранного в регионе |

```flick
var line = try TextBuilder.Create(frame, 64)
line.Append("Счёт: ")
line.AppendInteger(score)
match (line.ToText(frame)) { ... }
```

Функции текста: `CharacterCount(text)` (символы, не байты), `StartsWith(text, prefix)`,
`EndsWith(text, suffix)`, `Contains(text, part)`, `FindByte(text, part)` → `Option<index>`
(номер байта), `CharacterByteCount(code)` (сколько байтов UTF-8 у символа).

Разбор текста без копирования — каждая часть есть `Part` исходного текста и живёт столько
же, сколько он; всё `realtime`:

| Функция | Что даёт |
|---|---|
| `Lines(text)` | курсор строк: разделитель `\n`, `\r` перед ним отбрасывается; перевод строки в конце не даёт пустой строки |
| `Split(text, separator)` | курсор частей между разделителями; пустые части сохраняются (`"a,,b"` → три части) |
| `Words(text)` | курсор слов между пробелами, табуляциями и переводами строк; пустых нет |
| `Trim(text)`, `TrimStart(text)`, `TrimEnd(text)` | текст без пробельных символов по краям |

```flick
for (let line in Lines(settings)) maximum_iterations 1000
{
    let clean = Trim(line)
    if (clean.byteCount == 0 || StartsWith(clean, "#"))
    {
        continue
    }
    for (let word in Words(clean)) maximum_iterations 16 { ... }
}
```

Числа из частей — `int32.Parse(part)`, `float32.Parse(part)`.

### `Table` — таблицы в консоли и файлах

Строки добавляются по одной, ширина столбца — по самому длинному значению: столбцы ровные,
даже если длина значений заранее неизвестна. Ячейки строки разделяет `|`, пробелы вокруг
значений и `|` по краям не важны; первая строка — заголовок.

```flick
var table = try Table.Create(frame, 100, 4096)     // строк, байтов значений
table.SetStyle(TableStyle.Simple)                  // по желанию: рамка — по умолчанию
table.AddRow("Тип | Скорость | Цена")
for (let unit in units)
{
    table.AddRow($"{unit.name} | {unit.speed:1} | {unit.price}")
}
table.AddLine()
table.AddRow($"Итого | {total}")
table.MergeCells(TableArea.Row(table.RowCount() - 1).InColumns(0, 1))   // «Итого» на два
table.Print()
```

```
┌──────────┬──────────┬──────┐
│ Тип      │ Скорость │ Цена │
├──────────┼──────────┼──────┤
│ Танк     │     12.5 │  300 │
│ Вертолёт │    150.0 │ 1200 │
├──────────┴──────────┼──────┤
│ Итого               │ 1500 │
└─────────────────────┴──────┘
```

| Метод | Что делает |
|---|---|
| `Table.Create(frame, rowCapacity, byteCapacity)` | `Result<Table, MemoryError>`: память — сразу, дальше таблица её не берёт |
| `AddRow(row)` | строка из ячеек через `|` (короткая дополняется пустыми). Не поместилась (строки, байты или больше 32 столбцов) — не добавляется, а считается: `SkippedRowCount()`, вывод кончается строкой `…` |
| `AddLine()` | линия между строками |
| `SetStyle(style)` | `TableStyle.Lines` (рамка, по умолчанию), `Simple` (столбцы через два пробела, под заголовком — чёрточки), `Markdown` |
| `SetAlignment(area, alignment)` | как стоят значения части таблицы: `TableAlignment.Automatic` (по умолчанию: числовой столбец — справа, остальные — слева), `Left`, `Right`, `Center`; правила складываются, позднее важнее |
| `MergeCells(area)` | в каждой строке части её столбцы — одна ячейка (не в Markdown); значения строки заполняют ячейки по порядку; ячейка шире своих столбцов расширяет последний из них |
| `MergeCellsDown(area)` | каждая ячейка верхней строки части занимает и строки под ней (не в Markdown): значение — вверху, ниже пусто, линии `AddLine` её обходят; значения нижних строк заполняют их остальные ячейки по порядку. Вместе с `MergeCells` верхней строки — ячейка на несколько столбцов и строк |
| `ClearLayout()` | убрать объединения и выравнивания |
| `SetHeaderRowCount(count)` | сколько первых строк — заголовок; 0 — без заголовка |
| `SetSeparator(byte)` | другой разделитель ячеек (например, табуляция `0x09` — для значений с `|`) |
| `Print()` | вывод в консоль, с цветами (`may_block`) |
| `AppendTo(builder)`, `AppendColoredTo(builder)` | таблица текстом в `TextBuilder` — без цветов (для файла) или с кодами цвета консоли; `realtime` |
| `SetTextColor(area, color)`, `SetBackgroundColor(area, color)` | цвет текста или фона ячеек части таблицы (фон — вместе с полями у значения); правила складываются, позднее важнее; до 64 правил |
| `SetBorderColor(color)`, `ClearColors()` | цвет рамки (линии, `│`, чёрточки под заголовком); убрать все цвета |
| `Clear()`, `RowCount()` | убрать строки (настройки остаются); сколько строк со значениями (только что добавленная — `RowCount() - 1`) |

**Цвета.** Цвет — `0xRRGGBB` (любой из 16 миллионов) или готовый: `ColorRed`, `ColorGreen`,
`ColorBlue`, `ColorYellow`, `ColorOrange`, `ColorCyan`, `ColorMagenta`, `ColorWhite`,
`ColorGray`, `ColorDarkGray`, `ColorBlack`. Часть таблицы — `TableArea`: строки и столбцы с
0, строка 0 — первая добавленная (обычно заголовок), линии `AddLine` не считаются.

| Часть | Что это |
|---|---|
| `TableArea.All()` | вся таблица |
| `TableArea.Row(row)`, `Rows(first, last)`, `RowsFrom(first)` | строка, строки с `first` по `last`, строки с `first` до конца |
| `TableArea.Column(column)`, `Columns(first, last)`, `ColumnsFrom(first)` | так же для столбцов |
| `TableArea.Cell(row, column)` | одна ячейка |
| `area.InColumn(column)`, `InColumns(first, last)`, `InRow(row)`, `InRows(first, last)` | сузить часть: `TableArea.RowsFrom(1).InColumn(2)` — третий столбец без заголовка |

```flick
units.SetBorderColor(ColorDarkGray)
units.SetTextColor(TableArea.Row(0), ColorYellow)                 // заголовок
units.SetTextColor(TableArea.RowsFrom(1).InColumn(2), ColorCyan)  // цены
units.SetTextColor(TableArea.Cell(2, 3), ColorGreen)              // одна ячейка
units.SetBackgroundColor(TableArea.Row(5), 0x332222)              // строка итога
units.Print()
```

Цвета — коды ANSI с 24 битами на цвет: их понимают Windows Terminal, консоль Windows 10 и
новее (компилятор включает её режим цветов сам), терминалы Linux и macOS.

Число — знак, цифры с одной точкой или запятой и, может быть, `%` в конце. Ширина значения —
число символов: широкие символы (иероглифы, эмодзи) на экране займут больше места.

`Console.PrintUtf8(bytes)` выводит байты UTF-8 без копии в регион; `builder.Bytes()` —
собранные байты `TextBuilder` для него.

## `standard.processor`

`DetectProcessorFeatures()` → `ProcessorFeatures` — что умеет процессор, с учётом того, что
включила система: `sse42`, `populationCount`, `avx`, `avx2`, `fusedMultiplyAdd`,
`bitManipulation1`/`2`, `halfFloatConversion`, `avx512Foundation`, `avx512VectorLength`,
`avx512ByteWord`, `avx512DoubleQuad`, `avx512NeuralNetwork`, `vectorAes`. `HasAvx512()` — весь
набор x86-64-v4. Нужна, чтобы при запуске выбрать вариант функции (`hardware-access-v1.md`,
раздел SIMD). Под ней — встроенная `Processor.Features()` (биты в том же порядке).

## `standard.concurrency`

`Channel<T>` — канал между ядрами: один отправитель (`channel.sender`, `ChannelSender<T>`),
один получатель (`channel.receiver`, `ChannelReceiver<T>`). `Channel.Create(frame,
capacity, filler)`, `sender.Send(value)` → `boolean` (`false` — полон),
`receiver.Receive()` → `Option<T>` (`None` — пуст), `Capacity()`. Всё `realtime`.
Подробно — `concurrency-v1.md`, «Канал между ядрами».

## Встроенные службы: файлы, время, точка входа

Эти типы встроены в язык (как `Console`): их делает среда выполнения, импорт не нужен.
Всё, кроме `Clock.Nanoseconds` и `Clock.UnixNanoseconds`, ждёт систему, поэтому требует `may_block` и недоступно в
`realtime`-коде.

| Вызов | Результат |
|---|---|
| `frame.ReadFile(path)` | `Result<Array<uint8>, FileError>` — байты файла в регионе `frame` |
| `frame.ReadFileText(path)` | `Result<Text, FileError>` — то же с проверкой UTF-8 |
| `File.Write(path, bytes)` | `Result<void, FileError>` — создаёт или заменяет файл |
| `File.WriteText(path, text)` | `Result<void, FileError>` |
| `frame.ReadFolder(path)` | `Result<Text, FileError>` — имена в папке по алфавиту, по одному на строку (`"a.txt\nsub/\n"`); у папок в конце `/` |
| `File.Exists(path)` | `boolean` — файл или папка есть |
| `File.IsFolder(path)` | `boolean` — это папка |
| `File.Delete(path)` | `Result<void, FileError>` — удаляет файл |
| `File.CreateFolder(path)` | `Result<void, FileError>` — создаёт папку вместе с недостающими родителями; если есть — `Ok` |
| `File.DeleteFolder(path)` | `Result<void, FileError>` — удаляет только **пустую** папку: случайно стереть дерево нельзя |
| `File.Rename(path, newPath)` | `Result<void, FileError>` — переименовывает или переносит файл или папку |
| `Clock.Nanoseconds()` | `uint64` — монотонное время: только растёт, не зависит от часов системы; `realtime` можно |
| `Clock.UnixNanoseconds()` | `int64` — наносекунды от 1970-01-01 00:00 UTC (настоящая дата; часы могут перевести — промежутки им не мерить); `realtime` можно |
| `Clock.LocalOffsetSeconds()` | `int32` — на сколько секунд местное время впереди UTC сейчас, с летним временем (Москва — 10800); 0, если пояс неизвестен |
| `Clock.Sleep(microseconds)` | `void` — уступает ядро системе |

`FileError`: `NotFound`, `AccessDenied`, `RegionFull` (файл не поместился в регион — память
не берётся «втихую»), `InvalidUtf8`, `Failed` (прочие ошибки системы).

Чтение файла кладёт данные **в регион вызывающего**, как `Concatenate`: размер памяти по-
прежнему виден в коде, а прочитанное живёт ровно столько, сколько регион. Для игры это
значит: уровень читается в регион уровня и освобождается вместе с ним.

```flick
may_block function int32 Main(Array<Text> arguments)
{
    region level capacity 64 * 1024 * 1024
    {
        for (let path in arguments)
        {
            match (level.ReadFile(path))
            {
                Ok(bytes) => Console.PrintLine(bytes.count)
                Error(NotFound) => { return 2 }
                Error(_) => { return 1 }
            }
        }
    }
    return 0
}
```

**Точка входа.** `flick run <путь> [-- аргументы…]` запускает единственную функцию `Main`
программы. `Main()` или `Main(Array<Text> arguments)`; целый результат становится кодом
завершения процесса. В Clutch OS тот же `Main` будет точкой входа приложения.

## Экран и ввод: `Screen`

Экран — один на программу, как у игровой приставки: игра владеет им целиком. `Screen` встроен
в язык (как `Console`); в Windows это окно, в Clutch OS — весь дисплей.

| Вызов | Что делает |
|---|---|
| `Screen.Open(width, height, title)` | `Result<void, ScreenError>`: открывает экран (в Windows — окно с внутренней частью `width × height` точек); `may_block` |
| `Screen.Show(texture)` | `Result<void, ScreenError>`: показывает `GpuTexture` (уровень 0) на всём экране, растягивая её; ждёт обновления экрана (вертикальная синхронизация), затем принимает ввод; `may_block` |
| `Screen.IsOpen()` | `boolean`: экран открыт и пользователь не попросил его закрыть (крестик окна, Alt+F4) |
| `Screen.IsInBackground()` | `boolean`: игра в фоне — окно свёрнуто или пользователь работает с другим окном (на любом мониторе); узнаётся раз в кадр |
| `Screen.IsKeyDown(key)` | `boolean`: клавиша или кнопка мыши нажата сейчас |
| `Screen.WasKeyPressed(key)` | `boolean`: нажималась с прошлого кадра — короткое нажатие между кадрами не теряется |
| `Screen.MouseX()`, `Screen.MouseY()` | `float32`: мышь в точках последнего показанного кадра (не окна) |
| `Screen.MouseMovementX()`, `Screen.MouseMovementY()` | `float32`: движение мыши с прошлого кадра в единицах мыши — «сырое», без ускорения системы и без упора в край экрана (для камеры) |
| `Screen.MouseWheel()` | `float32`: щелчки колеса с прошлого кадра (вверх — больше нуля; у точных колёс — доли щелчка) |
| `Screen.TypedText(frame)` | `Result<Text, MemoryError>`: текст, набранный с прошлого кадра, — по раскладке, с Shift, русские буквы, эмодзи; только печатные символы (Backspace, Enter, Tab — это клавиши `Key`); копия — в регионе `frame`, как у `Concatenate` |
| `Screen.MouseCapture(captured)` | захват мыши: курсор скрыт и не уходит из окна; действует, пока игра впереди — в фоне курсор свободен, при возврате захват восстанавливается сам |
| `Screen.Close()` | закрывает экран; `may_block` |

**Фон.** Активно ровно одно окно — то, с которым пользователь работает сейчас (куда идёт
ввод); всё остальное — фон. Игра в фоне **продолжает работать** (поиск матча, сеть, звук), но
её кадры ограничены: ровно 100 в секунду (срок каждого кадра отсчитывается от прошлого срока,
погрешности не копятся); свёрнутое окно кадры не рисует вовсе. Предел — настройка
пользователя, не игры: сейчас `FLICK_SCREEN_BACKGROUND_RATE` (0 — без предела), в Clutch OS —
настройка системы и каждой игры (там же — пауза при сворачивании). Настройку игры «без звука
в фоне» игра делает сама: `mixer.SetMuted(muteInBackground && Screen.IsInBackground())`
(`standard.audio`, `Mixer`).

Вопросы о вводе не ждут и ничего не выделяют — их можно задавать в `realtime`-коде (это
чтение готового состояния, которое `Show` обновляет раз в кадр). Ядра и шейдеры экран не
видят.

`Key` — встроенное перечисление: `Key.A`…`Key.Z`, `Key.Digit0`…`Key.Digit9`, `Key.F1`…`Key.F12`,
`Key.Left`, `Right`, `Up`, `Down`, `Space`, `Enter`, `Escape`, `Tab`, `Backspace`, `Insert`,
`Delete`, `Home`, `End`, `PageUp`, `PageDown`, `ShiftLeft`, `ShiftRight`, `ControlLeft`,
`ControlRight`, `AltLeft`, `AltRight`, знаки (`Minus`, `Equals`, `BracketLeft`, `BracketRight`,
`Backslash`, `Semicolon`, `Apostrophe`, `Grave`, `Comma`, `Period`, `Slash`) и кнопки мыши
`MouseLeft`, `MouseRight`, `MouseMiddle`. Клавиши названы **по месту** на клавиатуре (коды USB
HID): на русской раскладке клавиша «Ф» — это `Key.A`, поэтому WASD работает при любой
раскладке. `ScreenError`: `Unavailable` (показать негде), `AlreadyOpen`, `NotOpen`, `Failed`.

```flick
may_block function int32 Main()
{
    if (Screen.Open(1280, 720, "Игра").IsError())
    {
        return 1
    }
    var frame = match (Gpu.NewTextureSrgb(640, 360, vector4_float32.Filled(0.0)))
    {
        Ok(texture) => texture
        Error(_) => { return 2 }
    }
    while (Screen.IsOpen() && !Screen.WasKeyPressed(Key.Escape))
    {
        let jump = Screen.IsKeyDown(Key.Space)
        // ... шаг игры ...
        if (Gpu.Run(Paint, 640, 360, frame, jump).IsError() || Screen.Show(frame).IsError())
        {
            return 3
        }
    }
    Screen.Close()
    return 0
}
```

**Кадр и окно.** Кадр вписывается в окно целиком с прежними пропорциями, посередине; по краям —
чёрные полосы (кадр 16:9 на мониторе 16:10 — полосы сверху и снизу). `MouseX`/`MouseY` — в точках
кадра с учётом полос. **Alt+Enter** переключает окно ↔ весь экран (окно без рамки на весь
монитор): это выбор пользователя, игра его не видит и не меняется — так и задумано для Clutch
OS (режим выбирает система, `Screen.Open`/`Show` одинаковы).

Цвета: текстура sRGB (`Gpu.NewTextureSrgb`) показывается как есть, обычная — как линейная
яркость (показ кодирует её в sRGB). Пример — `examples/screen` (шар на стрелках, WASD и мыши).

**Как это сделано сейчас.** В Windows — окно user32; клавиши — из сообщений окна. Кадр, если
программа подключена к видеокарте (машинный код), выводит сама видеокарта через Vulkan: точки
текстуры уже лежат в её общей памяти, она копирует их в картинку, растягивает на картинку
цепочки кадров окна (`vkCmdBlitImage`, ближайшая точка, перевод в sRGB) и показывает с
вертикальной синхронизацией (режим FIFO: частота кадров = частота монитора, без разрывов);
процессор точек не касается. Без видеокарты (интерпретатор, нет Vulkan, точки не в общей
памяти) или если вывод не удался (одна строка об этом) — картинку рисует окно: `StretchDIBits`
(gdi32) и ожидание кадра `DwmFlush`. `FLICK_SCREEN_OUTPUT=window` — всегда окно (для
сравнения). Экран принадлежит потоку, который его открыл (главная задача программы). Без
окна (другие системы, проверки) экран работает «вслепую»: `FLICK_SCREEN=headless` включает
это и в Windows, `FLICK_SCREEN_CAPTURE=кадр.bmp` записывает каждый показанный кадр,
`FLICK_SCREEN_FRAMES=N` закрывает экран после N кадров, `FLICK_SCREEN_TYPING=текст` — текст,
«набранный» к первому кадру. `flick test` всегда без окон, у каждой
проверки свой экран. В Clutch OS кадр уходит прямо в видеовыход.

## Геймпады: `Gamepad`

До четырёх игроков (`player` — 0…3). Состояние читается раз в кадр (в `Screen.Show`), поэтому
геймпады работают, пока открыт экран, и весь кадр видит одно и то же состояние.

| Вызов | Что даёт |
|---|---|
| `Gamepad.IsConnected(player)` | `boolean` |
| `Gamepad.IsButtonDown(player, button)` | `boolean`: кнопка нажата сейчас |
| `Gamepad.WasButtonPressed(player, button)` | `boolean`: нажата с прошлого кадра |
| `Gamepad.StickLeft(player)`, `Gamepad.StickRight(player)` | `vector2_float32`: от −1 до 1, `x` — вправо, `y` — вниз (как у экрана и мыши); круглая мёртвая зона — внутри 0, дальше от 0 до 1 по длине |
| `Gamepad.TriggerLeft(player)`, `Gamepad.TriggerRight(player)` | `float32`: 0…1 (с порогом от дребезга) |
| `Gamepad.Vibrate(player, low, high)` | вибрация: низкий (сильный) и высокий (лёгкий) моторы, 0…1; держится, пока её не сменят |

`GamepadButton`: `A`, `B`, `X`, `Y`, `ShoulderLeft`, `ShoulderRight`, `Back`, `Start`, `StickLeft`,
`StickRight` (нажатие стика), `Up`, `Down`, `Left`, `Right` (крестовина). Всё можно звать в
`realtime`-коде. Ввод идёт только активному окну: пока игра в фоне, геймпады молчат и не
вибрируют. Кнопки Sony названы по месту, как у Xbox: крест — `A`, круг — `B`, квадрат — `X`,
треугольник — `Y`, Create/Share — `Back`, Options — `Start`.

Сейчас в Windows: геймпады Xbox и совместимые — через XInput (на своих гнёздах; пустое гнездо
опрашивается раз в секунду — опрос неподключённого дорог); DualSense и DualShock 4 — напрямую
через HID, как это делает Steam (XInput их не видит): занимают свободные гнёзда по порядку
подключения, новые ищутся раз в 2 секунды; USB и Bluetooth, вибрация — DualSense везде,
DualShock 4 — по USB. Отчёты Sony разбираются по раскладке драйвера Linux `hid-playstation`.
В Clutch OS — свои драйверы USB и Bluetooth.

## Вывод звука: `AudioOutput`

Вывод звука — один на программу, встроен в язык (как `Screen`). Звук — стерео, отсчёты
`float32` от −1 до 1 (левый, правый, левый…), обычно из `Mixer`.

| Вызов | Что делает |
|---|---|
| `AudioOutput.Open(sampleRate)` | `Result<void, AudioError>`: открывает вывод (48000 — обычная частота; частоту устройства система подстроит сама); `may_block` |
| `AudioOutput.FramesWanted()` | `index`: сколько моментов звука нужно сейчас, чтобы впереди был запас в 50 мс (0 — запаса хватает) |
| `AudioOutput.Write(samples)` | `index`: отдаёт звук (`Array<float32>`, стерео); ответ — сколько моментов взято (очередь держит до секунды) |
| `AudioOutput.IsOpen()` | `boolean` |
| `AudioOutput.Close()` | закрывает вывод; недоигранное пропадает; `may_block` |

`FramesWanted` и `Write` не ждут и не выделяют память — их можно звать в `realtime`-коде.
`AudioError`: `Unavailable` (выводить некуда), `AlreadyOpen`, `NotOpen`, `Failed`.

Игра смешивает звук **каждый кадр** — ровно столько, сколько просит вывод: так задержка между
событием и звуком не больше запаса (50 мс), а пауз не бывает, пока кадр короче запаса.

```flick
let wanted = AudioOutput.FramesWanted().Minimum(mixed.count / 2)
mixer.SetMuted(muteInBackground && Screen.IsInBackground())
mixer.Mix(mixed[0..wanted * 2])
let _ = AudioOutput.Write(mixed[0..wanted * 2])
```

Пример — `examples/screen`: рывок шара (пробел) со звуком слева или справа, там, где шар.

**Как это сделано сейчас.** В Windows — WASAPI (общий режим): поток вывода раз в 2 мс
переносит звук из очереди игры в буфер звуковой карты (100 мс); частоту переводит система.
Без звуковой карты (другие системы, проверки, `FLICK_AUDIO=silent`) очередь «играет» по
часам, а `FLICK_AUDIO_CAPTURE=звук.wav` записывает всё отданное в файл (стерео, 16 бит).
`flick test` всегда без звуковой карты, у каждой проверки свой вывод. В Clutch OS звук уходит
прямо в звуковую карту, без смешивания системой.

## Сеть: `standard.network`

Сеть для игр: пакеты UDP (то, на чём идут почти все сетевые игры) и поиск адреса по имени.
Отправка и приём **не ждут**: игра каждый кадр принимает всё, что пришло, и отправляет своё —
кадр не замирает из-за сети.

| Вызов | Что делает |
|---|---|
| `UdpSocket.Open(port)` | `Result<UdpSocket, NetworkError>`: сокет на порту; 0 — любой свободный (клиент), известный порт — сервер. Один сокет говорит и по IPv4, и по IPv6 |
| `socket.Send(to, bytes)` | `Result<void, NetworkError>`: пакет на адрес, без ожидания (очередь полна — пакет теряется, как в сети); `realtime` |
| `socket.Receive(buffer)` | `Result<Option<Packet>, NetworkError>`: пакет, если пришёл, — байты в начало `buffer`, `Packet{byteCount, sender}`; `None` — пакетов нет; пакет длиннее буфера — `TooLarge` (потерян); `realtime` |
| `socket.Port()` | порт сокета (тот, что выбрала система) |
| `socket.Close()` | закрыть; сокет — ресурс (`resource struct`), закрывается сам, когда владелец кончается |
| `NetworkAddress.Version4(a, b, c, d, port)`, `Version6(high, low, port)`, `Loopback(port)` | адрес: IPv6 и порт; IPv4 хранится как `::ffff:a.b.c.d` — у программы один вид адреса; сравнение — `==` |
| `NetworkAddress.Parse(text)` | `Option<NetworkAddress>`: `192.168.0.10:5000`, `[2001:db8::1]:5000`, `::1`, `10.0.0.1` (без порта — 0) |
| `NetworkAddress.Resolve(name, port)` | `Result<NetworkAddress, NetworkError>`: адрес по имени (`game.example.com`) — ждёт DNS (`may_block`); из нескольких — первый IPv4, иначе первый IPv6 |
| `address.AppendTo(builder)` | адрес текстом в `TextBuilder`: `10.0.0.1:5000`, `[2001:db8::1]:5000` (IPv6 — по RFC 5952) |
| `address.Port()`, `WithPort(port)`, `IsVersion4()`, `High()`, `Low()` | части адреса |

`NetworkError`: `Unavailable` (сети нет), `PortInUse`, `NotOpen`, `TooLarge`, `Unreachable`
(нет пути: нет сети этого семейства), `NotFound` (имя не нашлось), `Failed`, `Refused` (никто
не слушает порт TCP), `Closed` (соединение TCP закрыто другой стороной или оборвалось).

```flick
var socket = try UdpSocket.Open(0)
let server = try NetworkAddress.Resolve("game.example.com", 27015)
// каждый кадр:
let _ = socket.Send(server, input)
while (true)
{
    match (socket.Receive(buffer))
    {
        Ok(Some(packet)) => ApplyState(buffer[0..packet.byteCount], packet.sender)
        _ => break
    }
}
```

Пакет UDP может потеряться, прийти дважды или не по порядку — это цена скорости; игра сама
решает, что повторять (обычно — состояние мира каждый кадр, а не изменения). Надёжно, без
дробления в сети, доходят пакеты до 1200 байтов. Пример — `examples/network` (эхо-сервер и
клиент с временем ответа).

**TCP — надёжный поток байтов** (вход в игру, чат, загрузка файлов: байты доходят все и по
порядку; движение — по UDP). Тоже ничего не ждёт:

| Вызов | Что делает |
|---|---|
| `TcpListener.Listen(port)` | `Result<TcpListener, NetworkError>`: слушать порт (0 — любой свободный, `Port()`); IPv4 и IPv6 |
| `listener.Accept()` | `Result<Option<TcpConnection>, NetworkError>`: пришедшее соединение, `None` — никто не пришёл; `realtime` |
| `TcpConnection.Connect(to)` | `Result<TcpConnection, NetworkError>`: соединение устанавливается в фоне (до 10 с) |
| `connection.IsReady()` | `Result<boolean, NetworkError>`: `false` — ещё устанавливается; `Refused`, `Unreachable` — не удалось; `realtime` |
| `connection.Send(bytes)` | `Result<index, NetworkError>`: сколько байтов взяла очередь системы (0 — полна или ещё устанавливается; остальное — в следующем кадре); `realtime` |
| `connection.Receive(buffer)` | `Result<Option<index>, NetworkError>`: сколько байтов легло в начало `buffer`; `None` — пока ничего; `Closed` — другая сторона закрыла, всё её отправленное уже принято; `realtime` |
| `connection.Peer()`, `Port()` | адрес другой стороны, свой порт |
| `Close()` | закрыть; оба — ресурсы, закрываются сами, когда владелец кончается |

Сообщения в потоке TCP не разделены — границы задаёт программа (например, длина перед
сообщением). Задержка Нейгла выключена: маленькие сообщения уходят сразу.

**Основа.** Сокет и адрес написаны на Flick поверх встроенных `Network.*`: `UdpOpen(port)`,
`UdpPort`, `UdpSend(socket, high, low, port, bytes)`, `UdpReceive(socket, buffer)`,
`UdpSender(part)`, `UdpClose`, `Resolve(name)`, `ResolvedAddress(number, part)`, для TCP —
`TcpListen`, `TcpAccept`, `TcpConnect(high, low, port)`, `TcpState`, `TcpSend`, `TcpReceive`,
`TcpPort`, `TcpPeer(socket, part)`, `TcpClose`. Они отвечают
числом (не меньше 0 — успех, −1 — данных нет, −2 − n — ошибка n), а адрес отправителя и
найденные адреса хранятся у потока — поэтому приём не выделяет память и разрешён в
`realtime`. Открытие и закрытие сокета — вызовы системы (не `realtime`), `Resolve` —
`may_block`.

**Как это сделано сейчас.** Сокеты стандартной библиотеки Rust: внутри — сокет IPv6 и, где
семейства раздельны (Windows), сокет IPv4 на том же порту; без IPv6 — только IPv4. Сокеты
общие для всех задач программы; номер сокета несёт поколение — закрытый не спутать с
новым. Сообщения Windows «порт закрыт» о прошлых отправках приём пропускает: это не пакеты.
Соединение TCP устанавливается в своём потоке (`connect` с ожиданием до 10 с), дальше
работает без ожидания. В Clutch OS сокет станет очередью пакетов прямо в памяти игры, без
копий через ядро.

## Как библиотека проверяется памятью

Коллекция кладёт элементы в свой массив. Компилятор не знает заранее, откуда эти элементы
у вызывающего, поэтому `Push` получает **обязательство**: «данные `value` кладутся в данные
`this`». Каждый вызов проверяет его на своих аргументах: очередь в регионе уровня не примет
массив из региона кадра. Подробно — `memory-v1.md`, раздел «Обязательства функций».
