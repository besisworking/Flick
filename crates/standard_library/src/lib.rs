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
        name: "<standard>/text/table.flick",
        text: include_str!("../../../library/standard/text/table.flick"),
    },
    LibraryFile {
        name: "<standard>/text/text_search.flick",
        text: include_str!("../../../library/standard/text/text_search.flick"),
    },
    LibraryFile {
        name: "<standard>/text/text_split.flick",
        text: include_str!("../../../library/standard/text/text_split.flick"),
    },
    LibraryFile {
        name: "<standard>/text/number_text.flick",
        text: include_str!("../../../library/standard/text/number_text.flick"),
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
        name: "<standard>/collections/list.flick",
        text: include_str!("../../../library/standard/collections/list.flick"),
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
        name: "<standard>/collections/sorting_by.flick",
        text: include_str!("../../../library/standard/collections/sorting_by.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/queries.flick",
        text: include_str!("../../../library/standard/collections/queries.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/priority_queue.flick",
        text: include_str!("../../../library/standard/collections/priority_queue.flick"),
    },
    LibraryFile {
        name: "<standard>/collections/bit_set.flick",
        text: include_str!("../../../library/standard/collections/bit_set.flick"),
    },
    LibraryFile {
        name: "<standard>/model/gltf.flick",
        text: include_str!("../../../library/standard/model/gltf.flick"),
    },
    LibraryFile {
        name: "<standard>/model/pose.flick",
        text: include_str!("../../../library/standard/model/pose.flick"),
    },
    LibraryFile {
        name: "<standard>/network/address.flick",
        text: include_str!("../../../library/standard/network/address.flick"),
    },
    LibraryFile {
        name: "<standard>/network/socket.flick",
        text: include_str!("../../../library/standard/network/socket.flick"),
    },
    LibraryFile {
        name: "<standard>/network/tcp.flick",
        text: include_str!("../../../library/standard/network/tcp.flick"),
    },
    LibraryFile {
        name: "<standard>/time/date_time.flick",
        text: include_str!("../../../library/standard/time/date_time.flick"),
    },
    LibraryFile {
        name: "<standard>/bytes/byte_writer.flick",
        text: include_str!("../../../library/standard/bytes/byte_writer.flick"),
    },
    LibraryFile {
        name: "<standard>/bytes/byte_reader.flick",
        text: include_str!("../../../library/standard/bytes/byte_reader.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/wav.flick",
        text: include_str!("../../../library/standard/audio/wav.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/mixer.flick",
        text: include_str!("../../../library/standard/audio/mixer.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/ogg.flick",
        text: include_str!("../../../library/standard/audio/ogg.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/vorbis_setup.flick",
        text: include_str!("../../../library/standard/audio/vorbis_setup.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/vorbis.flick",
        text: include_str!("../../../library/standard/audio/vorbis.flick"),
    },
    LibraryFile {
        name: "<standard>/audio/music.flick",
        text: include_str!("../../../library/standard/audio/music.flick"),
    },
    LibraryFile {
        name: "<standard>/font/truetype.flick",
        text: include_str!("../../../library/standard/font/truetype.flick"),
    },
    LibraryFile {
        name: "<standard>/font/raster.flick",
        text: include_str!("../../../library/standard/font/raster.flick"),
    },
    LibraryFile {
        name: "<standard>/font/positioning.flick",
        text: include_str!("../../../library/standard/font/positioning.flick"),
    },
    LibraryFile {
        name: "<standard>/json/json.flick",
        text: include_str!("../../../library/standard/json/json.flick"),
    },
    LibraryFile {
        name: "<standard>/json/json_writer.flick",
        text: include_str!("../../../library/standard/json/json_writer.flick"),
    },
    LibraryFile {
        name: "<standard>/font/layout.flick",
        text: include_str!("../../../library/standard/font/layout.flick"),
    },
    LibraryFile {
        name: "<standard>/font/atlas.flick",
        text: include_str!("../../../library/standard/font/atlas.flick"),
    },
    LibraryFile {
        name: "<standard>/font/text_drawing.flick",
        text: include_str!("../../../library/standard/font/text_drawing.flick"),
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
        name: "<standard>/math/exponential.flick",
        text: include_str!("../../../library/standard/math/exponential.flick"),
    },
    LibraryFile {
        name: "<standard>/math/curves.flick",
        text: include_str!("../../../library/standard/math/curves.flick"),
    },
    LibraryFile {
        name: "<standard>/math/noise.flick",
        text: include_str!("../../../library/standard/math/noise.flick"),
    },
    LibraryFile {
        name: "<standard>/math/matrix.flick",
        text: include_str!("../../../library/standard/math/matrix.flick"),
    },
    LibraryFile {
        name: "<standard>/math/quaternion.flick",
        text: include_str!("../../../library/standard/math/quaternion.flick"),
    },
    LibraryFile {
        name: "<standard>/geometry/shapes.flick",
        text: include_str!("../../../library/standard/geometry/shapes.flick"),
    },
    LibraryFile {
        name: "<standard>/geometry/collision.flick",
        text: include_str!("../../../library/standard/geometry/collision.flick"),
    },
    LibraryFile {
        name: "<standard>/compression/inflate.flick",
        text: include_str!("../../../library/standard/compression/inflate.flick"),
    },
    LibraryFile {
        name: "<standard>/compression/deflate.flick",
        text: include_str!("../../../library/standard/compression/deflate.flick"),
    },
    LibraryFile {
        name: "<standard>/image/png.flick",
        text: include_str!("../../../library/standard/image/png.flick"),
    },
    LibraryFile {
        name: "<standard>/image/png_encode.flick",
        text: include_str!("../../../library/standard/image/png_encode.flick"),
    },
    LibraryFile {
        name: "<standard>/image/qoi.flick",
        text: include_str!("../../../library/standard/image/qoi.flick"),
    },
    LibraryFile {
        name: "<standard>/image/texture.flick",
        text: include_str!("../../../library/standard/image/texture.flick"),
    },
    LibraryFile {
        name: "<standard>/processor/features.flick",
        text: include_str!("../../../library/standard/processor/features.flick"),
    },
    LibraryFile {
        name: "<standard>/geometry/frustum.flick",
        text: include_str!("../../../library/standard/geometry/frustum.flick"),
    },
    LibraryFile {
        name: "<standard>/geometry/spatial_grid.flick",
        text: include_str!("../../../library/standard/geometry/spatial_grid.flick"),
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

#[cfg(test)]
mod tests {
    use super::FILES;

    /// Каждый файл библиотеки (кроме проверок `*_tests.flick`) встроен в компилятор:
    /// иначе программы его не видят, хотя `flick test library` его проверяет.
    #[test]
    fn every_library_file_is_built_in() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../library/standard");
        let mut folders = vec![std::path::PathBuf::from(root)];
        let mut missing = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).expect("папка читается") {
                let path = entry.expect("запись папки").path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                if !name.ends_with(".flick") || name.ends_with("_tests.flick") {
                    continue;
                }
                let relative = path
                    .strip_prefix(root)
                    .expect("файл в папке библиотеки")
                    .display()
                    .to_string()
                    .replace('\\', "/");
                let built_in = format!("<standard>/{relative}");
                if !FILES.iter().any(|file| file.name == built_in) {
                    missing.push(built_in);
                }
            }
        }
        assert!(missing.is_empty(), "not built in: {missing:?}");
    }
}
