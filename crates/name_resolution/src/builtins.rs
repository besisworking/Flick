//! Встроенные имена, видимые в каждом модуле без `import`.
//!
//! Примитивные типы (`int32`, `boolean`) принадлежат языку и пишутся строчными буквами.
//! Библиотечные типы (`Array`, `Option`, `Result`) пока тоже встроены: стандартной библиотеки
//! на Flick ещё нет. Когда она появится, они переедут туда, а здесь останутся только примитивы.
//! Объявления модуля и импорты важнее встроенных имён, поэтому свой `Array` можно подключить
//! через `import`, и он заменит встроенный.

/// Примитивные типы языка.
pub(crate) const PRIMITIVE_TYPES: [&str; 16] = [
    "void",
    "boolean",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "float32",
    "float64",
    "index",
    "vector2_float32",
    "vector3_float32",
    "vector4_float32",
];

/// Библиотечные типы, временно встроенные в компилятор.
pub(crate) const LIBRARY_TYPES: [&str; 31] = [
    "Console",
    "Trace",
    "Network",
    "Screen",
    "Gamepad",
    "AudioOutput",
    "Gpu",
    "GpuArray",
    "GpuTexture",
    "GpuTextureFloat",
    "GpuDepthBuffer",
    "GpuArrayAtomic",
    "GroupValues",
    "GpuThread",
    "File",
    "Clock",
    "InterruptFrame",
    "Port",
    "Benchmark",
    "Hash",
    "Atomic",
    "Test",
    "Processor",
    "Array",
    "Columns",
    "Result",
    "Text",
    "TextCharacters",
    "Region",
    "RegionDma",
    "DeviceRegisters",
];

/// Методы `Option<T>`: `found.IsSome()`, `found.IsNone()`, `found.Or(fallback)` — значение или
/// запасное (оно вычисляется всегда, как любой аргумент).
pub(crate) const OPTION_METHODS: [&str; 3] = ["IsSome", "IsNone", "Or"];
/// Массив ресурсов (`Array<Option<R>>`): `slots.Take(i)` забирает элемент, оставляя `None`.
/// Массив байтов: числа из 2, 4, 8 байтов подряд (`bytes.ReadLittleEndian32(at)`).
pub(crate) const ARRAY_METHODS: [&str; 13] = [
    "Take",
    "ReadLittleEndian16",
    "ReadLittleEndian32",
    "ReadLittleEndian64",
    "ReadBigEndian16",
    "ReadBigEndian32",
    "ReadBigEndian64",
    "WriteLittleEndian16",
    "WriteLittleEndian32",
    "WriteLittleEndian64",
    "WriteBigEndian16",
    "WriteBigEndian32",
    "WriteBigEndian64",
];

/// Методы `Result<T, E>`: `IsOk()`, `IsError()`, `Or(fallback)`.
pub(crate) const RESULT_METHODS: [&str; 3] = ["IsOk", "IsError", "Or"];

/// Встроенное перечисление `Option<T>` и его варианты.
pub(crate) const OPTION_TYPE: &str = "Option";
pub(crate) const OPTION_VARIANTS: [&str; 2] = ["Some", "None"];

/// Встроенное перечисление ошибок памяти: регион заполнен (правило B модели памяти).
pub(crate) const MEMORY_ERROR_TYPE: &str = "MemoryError";
pub(crate) const MEMORY_ERROR_VARIANTS: [&str; 1] = ["RegionFull"];

/// Методы региона: `frame.NewArray(count, initial)` — массив в регионе.
pub(crate) const REGION_METHODS: [&str; 13] = [
    "NewArray",
    "NewColumns",
    "ReadFile",
    "ReadFileText",
    "ReadFolder",
    "NewPartition",
    "NewDynamic",
    "Concatenate",
    "TextOf",
    "TextFromBytes",
    "CopyOf",
    "NewAtomic",
    "GrowArray",
];

/// Методы текста: `name.Bytes()` — байты UTF-8 только для чтения, `name.Characters()` —
/// символы (коды Unicode) для цикла `for`.
pub(crate) const TEXT_METHODS: [&str; 3] = ["Bytes", "Characters", "Part"];

/// Встроенное перечисление ошибок `frame.TextFromBytes(bytes)`: места нет или байты — не UTF-8.
pub(crate) const TEXT_ERROR_TYPE: &str = "TextError";
pub(crate) const TEXT_ERROR_VARIANTS: [&str; 2] = ["RegionFull", "InvalidUtf8"];

/// Ошибки файлов: нет файла, нет доступа, нет места в регионе, текст — не UTF-8, другое.
pub(crate) const FILE_ERROR_TYPE: &str = "FileError";
pub(crate) const FILE_ERROR_VARIANTS: [&str; 5] = [
    "NotFound",
    "AccessDenied",
    "RegionFull",
    "InvalidUtf8",
    "Failed",
];

/// Файлы целиком: `File.Write(path, bytes)`, `File.WriteText(path, text)`,
/// `File.Exists(path)`, `File.Delete(path)`, папки — `File.IsFolder`, `CreateFolder`,
/// `DeleteFolder`, `File.Rename(from, to)`; чтение — методы региона `frame.ReadFile(path)`,
/// `frame.ReadFileText(path)` и `frame.ReadFolder(path)` (новые данные — в регионе).
pub(crate) const FILE_METHODS: [&str; 8] = [
    "Write",
    "WriteText",
    "Exists",
    "Delete",
    "IsFolder",
    "CreateFolder",
    "DeleteFolder",
    "Rename",
];

/// Видеокарта (`gpu-v1.md`): `Gpu.NewArray(count, initial)` — массив в её памяти,
/// `Gpu.Run(ядро, потоков, аргументы...)` — запуск ядра.
pub(crate) const GPU_METHODS: [&str; 15] = [
    "NewArray",
    "NewArrayAtomic",
    "NewTexture",
    "NewTextureSrgb",
    "NewTextureFloat",
    "NewDepthBuffer",
    "Run",
    "Draw",
    "DrawWithDepth",
    "DrawInstances",
    "DrawInstancesWithDepth",
    "DrawIndexed",
    "DrawIndexedWithDepth",
    "DrawInstancesIndexed",
    "DrawInstancesIndexedWithDepth",
];
/// Массив видеокарты на процессоре: `Read(i)`, `Write(i, value)`, `Count()`, `Release()`.
pub(crate) const GPU_ARRAY_METHODS: [&str; 4] = ["Read", "Write", "Count", "Release"];
/// Текстура видеокарты (цвета RGBA по 8 бит): точки по номерам, чтение по координатам 0…1
/// (сглаженное или ближайшая точка, с повтором или с краем), размеры; на процессоре —
/// запись всей картинки байтами RGBA (`WritePixels`).
pub(crate) const GPU_TEXTURE_METHODS: [&str; 16] = [
    "Read",
    "Write",
    "Sample",
    "SampleNearest",
    "SampleClamped",
    "SampleNearestClamped",
    "SampleLevel",
    "SampleNearestLevel",
    "SampleClampedLevel",
    "SampleNearestClampedLevel",
    "Levels",
    "BuildMipmaps",
    "Width",
    "Height",
    "WritePixels",
    "Release",
];
/// Дробная текстура видеокарты (точка — четыре `float32`, без обрезки до 0…1: HDR): те же
/// методы, кроме записи байтами.
pub(crate) const GPU_FLOAT_TEXTURE_METHODS: [&str; 15] = [
    "Read",
    "Write",
    "Sample",
    "SampleNearest",
    "SampleClamped",
    "SampleNearestClamped",
    "SampleLevel",
    "SampleNearestLevel",
    "SampleClampedLevel",
    "SampleNearestClampedLevel",
    "Levels",
    "BuildMipmaps",
    "Width",
    "Height",
    "Release",
];
/// Буфер глубины рисования: по числу `float32` на точку (1 — дальняя плоскость).
pub(crate) const GPU_DEPTH_BUFFER_METHODS: [&str; 5] =
    ["Read", "Clear", "Width", "Height", "Release"];
/// Массив счётчиков видеокарты: каждая операция с элементом неделима — и в ядре, и на
/// процессоре. Прежнее значение возвращают все, кроме `Load` и `Store`.
pub(crate) const GPU_ATOMIC_ARRAY_METHODS: [&str; 10] = [
    "Load",
    "Store",
    "Exchange",
    "ExchangeIfEqual",
    "AddWrapping",
    "SubtractWrapping",
    "Minimum",
    "Maximum",
    "Count",
    "Release",
];
/// Поток ядра делит значение со своей группой: `thread.ShareWithGroup(value)`.
pub(crate) const GPU_THREAD_METHODS: [&str; 1] = ["ShareWithGroup"];
/// Значения всех потоков группы: `values[i]`, `values.Count()`.
pub(crate) const GROUP_VALUES_METHODS: [&str; 1] = ["Count"];
/// Ошибки видеокарты: нет памяти, устройство пропало.
pub(crate) const GPU_ERROR_TYPE: &str = "GpuError";
pub(crate) const GPU_ERROR_VARIANTS: [&str; 2] = ["OutOfMemory", "DeviceLost"];

/// Экран и ввод (`Screen`): один на программу. `Open(width, height, title)`, `Show(texture)`,
/// `IsOpen()`, `IsInBackground()`, `IsKeyDown(key)`, `WasKeyPressed(key)`, `MouseX()`, `MouseY()`, `Close()`.
pub(crate) const SCREEN_METHODS: [&str; 14] = [
    "TypedText",
    "MouseWheel",
    "MouseMovementX",
    "MouseMovementY",
    "MouseCapture",
    "Open",
    "Show",
    "IsOpen",
    "IsInBackground",
    "IsKeyDown",
    "WasKeyPressed",
    "MouseX",
    "MouseY",
    "Close",
];

/// Вывод звука (`AudioOutput`): один на программу. `Open(sampleRate)`, `FramesWanted()` —
/// сколько моментов нужно сейчас, `Write(samples)` — стерео-отсчёты, `IsOpen()`, `Close()`.
pub(crate) const AUDIO_OUTPUT_METHODS: [&str; 5] =
    ["Open", "FramesWanted", "Write", "IsOpen", "Close"];

/// Сеть — основа `standard.network` (сокет `UdpSocket`, адрес `NetworkAddress`): только
/// числа и байты. Ответ — число: не меньше 0 — успех; −1 — данных нет (только
/// `UdpReceive`); −2 − n — ошибка с номером n (`NetworkError`). Адрес отправителя
/// последнего принятого пакета (`UdpSender`) и найденные по имени адреса
/// (`ResolvedAddress`) хранятся у потока: память для них не нужна.
pub(crate) const NETWORK_METHODS: [&str; 17] = [
    "UdpOpen",
    "UdpPort",
    "UdpSend",
    "UdpReceive",
    "UdpSender",
    "UdpClose",
    "Resolve",
    "ResolvedAddress",
    "TcpListen",
    "TcpAccept",
    "TcpConnect",
    "TcpState",
    "TcpSend",
    "TcpReceive",
    "TcpPort",
    "TcpPeer",
    "TcpClose",
];

/// Ошибки вывода звука: выводить некуда, уже открыт, не открыт, система отказала.
pub(crate) const AUDIO_ERROR_TYPE: &str = "AudioError";
pub(crate) const AUDIO_ERROR_VARIANTS: [&str; 4] =
    ["Unavailable", "AlreadyOpen", "NotOpen", "Failed"];

/// Геймпады (`Gamepad`): игрок 0…3. Кнопки, стики (`vector2_float32`, x — вправо, y — вниз),
/// курки (0…1), вибрация.
pub(crate) const GAMEPAD_METHODS: [&str; 8] = [
    "IsConnected",
    "IsButtonDown",
    "WasButtonPressed",
    "StickLeft",
    "StickRight",
    "TriggerLeft",
    "TriggerRight",
    "Vibrate",
];

/// Кнопки геймпада. Порядок — как в `screen::GAMEPAD_BUTTONS`.
pub(crate) const GAMEPAD_BUTTON_TYPE: &str = "GamepadButton";
pub(crate) const GAMEPAD_BUTTON_VARIANTS: [&str; 14] = [
    "A",
    "B",
    "X",
    "Y",
    "ShoulderLeft",
    "ShoulderRight",
    "Back",
    "Start",
    "StickLeft",
    "StickRight",
    "Up",
    "Down",
    "Left",
    "Right",
];

/// Ошибки экрана: показать негде, уже открыт, не открыт, система отказала.
pub(crate) const SCREEN_ERROR_TYPE: &str = "ScreenError";
pub(crate) const SCREEN_ERROR_VARIANTS: [&str; 4] =
    ["Unavailable", "AlreadyOpen", "NotOpen", "Failed"];

/// Клавиши и кнопки мыши (`Key.Space`, `Key.MouseLeft`). Порядок — как в таблице `screen::KEYS`
/// (там же коды USB HID).
pub(crate) const KEY_TYPE: &str = "Key";
pub(crate) const KEY_VARIANTS: [&str; 84] = [
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "Digit1",
    "Digit2",
    "Digit3",
    "Digit4",
    "Digit5",
    "Digit6",
    "Digit7",
    "Digit8",
    "Digit9",
    "Digit0",
    "Enter",
    "Escape",
    "Backspace",
    "Tab",
    "Space",
    "Minus",
    "Equals",
    "BracketLeft",
    "BracketRight",
    "Backslash",
    "Semicolon",
    "Apostrophe",
    "Grave",
    "Comma",
    "Period",
    "Slash",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "Insert",
    "Home",
    "PageUp",
    "Delete",
    "End",
    "PageDown",
    "Right",
    "Left",
    "Down",
    "Up",
    "ControlLeft",
    "ShiftLeft",
    "AltLeft",
    "ControlRight",
    "ShiftRight",
    "AltRight",
    "MouseLeft",
    "MouseRight",
    "MouseMiddle",
    "Unknown",
];

/// Время: `Clock.Nanoseconds()` — монотонное время, `Clock.Sleep(microseconds)` — ждать.
pub(crate) const CLOCK_METHODS: [&str; 4] = [
    "Nanoseconds",
    "UnixNanoseconds",
    "LocalOffsetSeconds",
    "Sleep",
];

/// Атомарные операции над `Atomic<T>` (ячейка в регионе, общая для задач). Без суффикса —
/// полный порядок памяти; суффиксы `Acquire`, `Release`, `Relaxed` — ручной порядок,
/// только с разрешением `concurrency_primitives` в манифесте модуля.
pub(crate) const ATOMIC_METHODS: [&str; 12] = [
    "Load",
    "Store",
    "Exchange",
    "ExchangeIfEqual",
    "AddWrapping",
    "SubtractWrapping",
    "LoadAcquire",
    "StoreRelease",
    "LoadRelaxed",
    "StoreRelaxed",
    "AddWrappingRelaxed",
    "SubtractWrappingRelaxed",
];

/// Встроенные функции процессора: `Processor.ReadTimestampCounter()` — счётчик тактов,
/// `Processor.Pause()` — подсказка процессору внутри цикла ожидания, `Processor.Features()` —
/// биты возможностей процессора (разбирает `standard.processor`), `Processor.MemoryBarrier()` —
/// барьер памяти, `Processor.InterruptEntryAddress(handler)` — адрес входа обработчика
/// прерывания для таблицы прерываний.
pub(crate) const PROCESSOR_METHODS: [&str; 6] = [
    "ReadTimestampCounter",
    "Pause",
    "WaitUntil",
    "Features",
    "MemoryBarrier",
    "InterruptEntryAddress",
];

/// Вывод на экран: `Console.Print(value)`, `Console.PrintLine(value)`, `Console.PrintLine()`,
/// `Console.PrintUtf8(bytes)` — байты UTF-8 текстом (без копии в регион).
pub(crate) const CONSOLE_METHODS: [&str; 3] = ["Print", "PrintLine", "PrintUtf8"];

/// Ожидания проверок (`test`): `Test.Expect(condition)`, `Test.ExpectEqual(actual, expected)`.
/// Если ожидание не сбылось — сообщение с местом в тексте и остановка.
pub(crate) const TEST_METHODS: [&str; 2] = ["Expect", "ExpectEqual"];

/// Отладочные отметки (`flick trace`): `Trace.Hit()` — «исполнение дошло сюда»,
/// `Trace.Value(label, value)` — значение с подписью. Интерпретатор записывает отметки
/// (их читает `flick trace`), машинный код и видеокарта их игнорируют: на вывод программы
/// они не влияют, поэтому все исполнители дают один и тот же ответ.
pub(crate) const TRACE_METHODS: [&str; 2] = ["Hit", "Value"];

/// Встроенное перечисление ошибок ожидания: `Processor.WaitUntil` не дождался условия.
pub(crate) const WAIT_ERROR_TYPE: &str = "WaitError";
pub(crate) const WAIT_ERROR_VARIANTS: [&str; 1] = ["TimedOut"];

/// Встроенный метод блока регистров: `NvmeControllerRegisters.At(address)`.
pub(crate) const REGISTERS_AT_METHOD: &str = "At";

/// Разрешения для `hardware_permissions` (документ `hardware-access-v1.md`).
pub(crate) const HARDWARE_PERMISSIONS: [&str; 7] = [
    "concurrency_primitives",
    "map_device_registers",
    "dma_memory",
    "port_io",
    "inline_assembly",
    "cpu_special_registers",
    "raw_memory_access",
];

/// Числовые примитивы: у каждого есть преобразования `From` (без потерь) и `FromChecked` (с проверкой).
pub(crate) const NUMERIC_TYPES: [&str; 11] = [
    "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "index", "float32",
    "float64",
];
pub(crate) const CONVERSION_METHODS: [&str; 5] = [
    "From",
    "FromChecked",
    "Parse",
    "FromWrapping",
    "FromNearest",
];

/// Целые примитивы: у каждого есть явные варианты арифметики при переполнении.
pub(crate) const INTEGER_TYPES: [&str; 9] = [
    "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "index",
];
pub(crate) const INTEGER_METHODS: [&str; 14] = [
    "OnesCount",
    "LeadingZerosCount",
    "TrailingZerosCount",
    "Minimum",
    "Maximum",
    "Absolute",
    "AddWrapping",
    "SubtractWrapping",
    "MultiplyWrapping",
    "AddSaturating",
    "SubtractSaturating",
    "AddChecked",
    "SubtractChecked",
    "MultiplyChecked",
];

/// Дробные примитивы и их математические функции (`value.SquareRoot()`, `a.Minimum(b)`).
pub(crate) const FLOAT_TYPES: [&str; 2] = ["float32", "float64"];
pub(crate) const FLOAT_METHODS: [&str; 10] = [
    "Bits",
    "FromBits",
    "SquareRoot",
    "Absolute",
    "Floor",
    "Ceiling",
    "Round",
    "Truncate",
    "Minimum",
    "Maximum",
];

/// Векторы SIMD и их функции: `a.Dot(b)`, `direction.Scaled(speed)`,
/// `vector3_float32.Filled(0.0)`.
pub(crate) const VECTOR_TYPES: [&str; 3] =
    ["vector2_float32", "vector3_float32", "vector4_float32"];
pub(crate) const VECTOR_METHODS: [&str; 8] = [
    "Filled",
    "Dot",
    "Length",
    "Scaled",
    "Minimum",
    "Maximum",
    "Absolute",
    "SquareRoot",
];

/// Встроенные контракты для параметров типа (`<Comparable T>`). Каждый следующий включает
/// предыдущий: `Number` умеет всё, что `Comparable`, а `Comparable` — всё, что `Equatable`.
/// `Hashable` — отдельная ветвь: включает `Equatable` (для таблиц нужны и `==`, и `Hash.Of`).
pub(crate) const CONTRACTS: [&str; 4] = ["Equatable", "Comparable", "Number", "Hashable"];

/// `Hash.Of(value)`: 64-битный отпечаток значения для хеш-таблиц.
pub(crate) const HASH_METHODS: [&str; 1] = ["Of"];

/// Замеры: `Benchmark.Keep(value)` — значение считается нужным, и оптимизатор не убирает
/// работу, которая его дала.
pub(crate) const BENCHMARK_METHODS: [&str; 1] = ["Keep"];

/// Память, видимая устройствам (правило F): `RegionDma.Allocate(byteCount)`,
/// `buffer.Read<uint32>(offset)`, `buffer.Write(offset, value)` — чтение и запись по
/// значению, `buffer.DeviceAddress()` — адрес для устройства, `buffer.Release()`.
/// Порты ввода-вывода x86 (разрешение `port_io`): `Port.Read<uint8>(0x3F8)`,
/// `Port.Write<uint8>(0x3F8, byte)`.
pub(crate) const PORT_METHODS: [&str; 2] = ["Read", "Write"];

pub(crate) const DMA_METHODS: [&str; 6] = [
    "Allocate",
    "ByteCount",
    "DeviceAddress",
    "Read",
    "Write",
    "Release",
];
