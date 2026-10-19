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
pub(crate) const LIBRARY_TYPES: [&str; 6] = [
    "Array",
    "Result",
    "Text",
    "Region",
    "DmaRegion",
    "DeviceRegisters",
];

/// Встроенное перечисление `Option<T>` и его варианты.
pub(crate) const OPTION_TYPE: &str = "Option";
pub(crate) const OPTION_VARIANTS: [&str; 2] = ["Some", "None"];

/// Разрешения для `hardware_permissions` (документ `hardware-access-v1.md`).
pub(crate) const HARDWARE_PERMISSIONS: [&str; 6] = [
    "map_device_registers",
    "dma_memory",
    "port_io",
    "inline_assembly",
    "cpu_special_registers",
    "raw_memory_access",
];
