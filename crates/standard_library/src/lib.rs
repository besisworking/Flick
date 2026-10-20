//! Стандартная библиотека Flick, написанная на самом Flick (папка `library/standard`).
//!
//! Тексты встроены в компилятор, поэтому `flick` работает из любой папки: модули
//! `standard.*` добавляются к каждой программе. Обобщённые функции переводятся в машинный
//! код, только если программа ими пользуется, поэтому библиотека не делает программу больше.

/// Файл библиотеки: имя для сообщений и текст.
#[derive(Debug, Clone, Copy)]
pub struct LibraryFile {
    pub name: &'static str,
    pub text: &'static str,
}

/// Все файлы библиотеки.
pub const FILES: &[LibraryFile] = &[
    LibraryFile {
        name: "<standard>/concurrency/channel.flick",
        text: include_str!("../../../library/standard/concurrency/channel.flick"),
    },
    LibraryFile {
        name: "<standard>/text/text_builder.flick",
        text: include_str!("../../../library/standard/text/text_builder.flick"),
    },
    LibraryFile {
        name: "<standard>/text/text_search.flick",
        text: include_str!("../../../library/standard/text/text_search.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/ring_queue.flick",
        text: include_str!("../../../library/standard/collections/ring_queue.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/fixed_list.flick",
        text: include_str!("../../../library/standard/collections/fixed_list.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/hash_map.flick",
        text: include_str!("../../../library/standard/collections/hash_map.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/slot_pool.flick",
        text: include_str!("../../../library/standard/collections/slot_pool.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/sorting.flick",
        text: include_str!("../../../library/standard/collections/sorting.flick"),
    },
    LibraryFile {
        name: "<standard>/random/random_numbers.flick",
        text: include_str!("../../../library/standard/random/random_numbers.flick"),
    },
    LibraryFile {
        name: "<standard>/math/numbers.flick",
        text: include_str!("../../../library/standard/math/numbers.flick"),
    },
    LibraryFile {
        name: "<standard>/math/trigonometry.flick",
        text: include_str!("../../../library/standard/math/trigonometry.flick"),
    },
    LibraryFile {
        name: "<standard>/math/matrix.flick",
        text: include_str!("../../../library/standard/math/matrix.flick"),
    },
];

/// Имя модуля файла: слова после `module` в первой непустой строке.
pub fn module_name(file: &LibraryFile) -> Option<&'static str> {
    file.text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("//"))
        .and_then(|line| line.strip_prefix("module "))
        .map(str::trim)
}
