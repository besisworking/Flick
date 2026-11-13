//! Раскладка данных в памяти (решение 24).
//!
//! - **Поля структуры лежат в порядке объявления**, каждое — на границе своего выравнивания.
//!   Компилятор поля не переставляет: раскладка предсказуема для драйверов, регистров
//!   устройств и обмена с железом. Хотите плотнее — объявите поля от больших к маленьким.
//! - **Перечисление** — номер варианта, затем данные варианта. Номер занимает наименьшее
//!   подходящее целое без знака (`u8` до 256 вариантов, иначе `u16`, `u32`). Данные всех
//!   вариантов начинаются с одного смещения и занимают одно место (как `union` в C).
//! - **Массив** (ручка) — адрес первого элемента и число элементов: 16 байт.
//!   **Текст** — так же: адрес и длина в байтах.
//! - Размер любого типа кратен его выравниванию, чтобы элементы массива шли подряд.
//! - **`vector3_float32`** (решение автора 13.11) — как в видеокарте (std430): выравнивание
//!   16, а поле структуры или данных варианта занимает 12 байт — следующее поле с
//!   выравниванием до 4 ложится в хвост (`{vector3 position; uint32 count}` — 16 байт, а не
//!   32). Сам тип (элемент массива, место в памяти функции) — 16 байт. Чтение и запись
//!   `vector3` в памяти — 12 байт: хвост может принадлежать соседнему полю.

use crate::{EnumId, IrType, Module, StructId};

/// Размер и выравнивание типа в байтах.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeLayout {
    pub size: u64,
    pub alignment: u64,
}

/// Смещения полей структуры.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructPlacement {
    pub layout: TypeLayout,
    pub field_offsets: Vec<u64>,
}

/// Номер варианта и смещения данных каждого варианта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumPlacement {
    pub layout: TypeLayout,
    /// Размер номера варианта: 1, 2 или 4 байта (номер всегда лежит в начале).
    pub tag_size: u64,
    /// `variant_field_offsets[вариант][поле]` — смещение от начала значения.
    pub variant_field_offsets: Vec<Vec<u64>>,
}

/// Раскладка всех структур и перечислений модуля.
#[derive(Debug, Clone)]
pub struct DataLayout {
    pub structs: Vec<StructPlacement>,
    pub enums: Vec<EnumPlacement>,
}

/// Размер адреса: только 64-битные процессоры (x86-64, ARM64) — 32-битных Clutch OS не поддерживает.
pub const POINTER_SIZE: u64 = 8;

fn align_up(offset: u64, alignment: u64) -> u64 {
    offset.div_ceil(alignment) * alignment
}

/// Сколько байт поле занимает в структуре: `vector3` — 12 (хвост — следующему полю, как
/// в std430), остальное — свой размер.
fn field_layout(value_type: &IrType, layout: TypeLayout) -> TypeLayout {
    match value_type {
        IrType::Vector(3) => TypeLayout {
            size: VECTOR3_BYTES,
            alignment: layout.alignment,
        },
        _ => layout,
    }
}

/// Сколько байт в памяти занимают числа `vector3` (без хвоста).
pub const VECTOR3_BYTES: u64 = 12;

/// Раскладывает поля подряд от `start`; возвращает смещения, конец и наибольшее выравнивание.
fn place_fields(start: u64, fields: &[TypeLayout]) -> (Vec<u64>, u64, u64) {
    let mut offset = start;
    let mut alignment = 1;
    let mut offsets = Vec::with_capacity(fields.len());
    for field in fields {
        offset = align_up(offset, field.alignment);
        offsets.push(offset);
        offset += field.size;
        alignment = alignment.max(field.alignment);
    }
    (offsets, offset, alignment)
}

impl DataLayout {
    /// Считает раскладку. Структуры и перечисления не содержат сами себя (это проверено
    /// раньше), поэтому порядок подсчёта — по зависимостям.
    pub fn new(module: &Module) -> DataLayout {
        let mut calculator = Calculator {
            module,
            structs: vec![None; module.structs.len()],
            enums: vec![None; module.enums.len()],
            structs_in_progress: vec![false; module.structs.len()],
            enums_in_progress: vec![false; module.enums.len()],
        };
        for index in 0..module.structs.len() {
            calculator.struct_placement(StructId(index));
        }
        for index in 0..module.enums.len() {
            calculator.enum_placement(EnumId(index));
        }
        DataLayout {
            structs: calculator
                .structs
                .into_iter()
                .map(|placement| placement.expect("посчитано"))
                .collect(),
            enums: calculator
                .enums
                .into_iter()
                .map(|placement| placement.expect("посчитано"))
                .collect(),
        }
    }

    pub fn layout_of(&self, value_type: &IrType) -> TypeLayout {
        scalar_layout(value_type).unwrap_or_else(|| match value_type {
            IrType::Struct(layout) => self.structs[layout.0].layout,
            IrType::Enum(layout) => self.enums[layout.0].layout,
            _ => unreachable!("все остальные типы — простые"),
        })
    }
}

/// Раскладка типов, которые не зависят от модуля.
fn scalar_layout(value_type: &IrType) -> Option<TypeLayout> {
    let (size, alignment) = match value_type {
        IrType::Unit => (0, 1),
        IrType::Boolean => (1, 1),
        IrType::Integer(integer) => {
            let bytes = u64::from(integer.bits / 8);
            (bytes, bytes)
        }
        IrType::Float32 => (4, 4),
        IrType::Float64 => (8, 8),
        IrType::Pointer(_) | IrType::Region | IrType::Function(_) => (POINTER_SIZE, POINTER_SIZE),
        IrType::Array(_) | IrType::Text => (2 * POINTER_SIZE, POINTER_SIZE),
        IrType::Vector(2) => (8, 8),
        IrType::Vector(_) => (16, 16),
        IrType::Struct(_) | IrType::Enum(_) => return None,
    };
    Some(TypeLayout { size, alignment })
}

struct Calculator<'a> {
    module: &'a Module,
    structs: Vec<Option<StructPlacement>>,
    enums: Vec<Option<EnumPlacement>>,
    /// Типы, размер которых считается прямо сейчас: встретить такой тип снова — значит,
    /// он содержит сам себя. Проверка типов отвергает такие программы, здесь — защита от ошибки
    /// компилятора вместо переполнения стека.
    structs_in_progress: Vec<bool>,
    enums_in_progress: Vec<bool>,
}

impl Calculator<'_> {
    fn layout_of(&mut self, value_type: &IrType) -> TypeLayout {
        if let Some(layout) = scalar_layout(value_type) {
            return layout;
        }
        match value_type {
            IrType::Struct(layout) => self.struct_placement(*layout).layout,
            IrType::Enum(layout) => self.enum_placement(*layout).layout,
            _ => unreachable!("простые типы обработаны выше"),
        }
    }

    fn struct_placement(&mut self, id: StructId) -> StructPlacement {
        if let Some(placement) = &self.structs[id.0] {
            return placement.clone();
        }
        assert!(
            !self.structs_in_progress[id.0],
            "структура `{}` содержит сама себя: проверка типов должна была это отвергнуть",
            self.module.structs[id.0].name
        );
        self.structs_in_progress[id.0] = true;
        let module = self.module;
        let fields: Vec<TypeLayout> = module.structs[id.0]
            .fields
            .iter()
            .map(|(_, field_type)| field_layout(field_type, self.layout_of(field_type)))
            .collect();
        let (field_offsets, end, alignment) = place_fields(0, &fields);
        let placement = StructPlacement {
            layout: TypeLayout {
                size: align_up(end, alignment),
                alignment,
            },
            field_offsets,
        };
        self.structs_in_progress[id.0] = false;
        self.structs[id.0] = Some(placement.clone());
        placement
    }

    fn enum_placement(&mut self, id: EnumId) -> EnumPlacement {
        if let Some(placement) = &self.enums[id.0] {
            return placement.clone();
        }
        assert!(
            !self.enums_in_progress[id.0],
            "перечисление `{}` содержит само себя: проверка типов должна была это отвергнуть",
            self.module.enums[id.0].name
        );
        self.enums_in_progress[id.0] = true;
        let module = self.module;
        let variants = &module.enums[id.0].variants;
        let tag_size: u64 = match variants.len() {
            0..=256 => 1,
            257..=65_536 => 2,
            _ => 4,
        };
        let payloads: Vec<Vec<TypeLayout>> = variants
            .iter()
            .map(|variant| {
                variant
                    .payload
                    .iter()
                    .map(|field| field_layout(field, self.layout_of(field)))
                    .collect()
            })
            .collect();
        // Данные всех вариантов начинаются с одного смещения: с наибольшего выравнивания полей.
        let payload_alignment = payloads
            .iter()
            .flatten()
            .map(|field| field.alignment)
            .max()
            .unwrap_or(1);
        let payload_start = align_up(tag_size, payload_alignment);
        let mut end = tag_size;
        let mut variant_field_offsets = Vec::with_capacity(payloads.len());
        for payload in &payloads {
            let (offsets, variant_end, _) = place_fields(payload_start, payload);
            end = end.max(variant_end);
            variant_field_offsets.push(offsets);
        }
        let alignment = payload_alignment.max(tag_size);
        let placement = EnumPlacement {
            layout: TypeLayout {
                size: align_up(end, alignment),
                alignment,
            },
            tag_size,
            variant_field_offsets,
        };
        self.enums_in_progress[id.0] = false;
        self.enums[id.0] = Some(placement.clone());
        placement
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnumLayout, StructLayout, VariantLayout};

    #[test]
    fn fields_keep_their_order_and_alignment() {
        let module = Module {
            functions: Vec::new(),
            structs: vec![
                StructLayout {
                    name: "Mixed".to_string(),
                    fields: vec![
                        ("flag".to_string(), IrType::Boolean),
                        ("count".to_string(), IrType::integer(32, false)),
                        ("small".to_string(), IrType::integer(16, true)),
                    ],
                },
                StructLayout {
                    name: "Vector3".to_string(),
                    fields: vec![
                        ("x".to_string(), IrType::Float32),
                        ("y".to_string(), IrType::Float32),
                        ("z".to_string(), IrType::Float32),
                    ],
                },
            ],
            enums: vec![EnumLayout {
                name: "Event".to_string(),
                variants: vec![
                    VariantLayout {
                        name: "Moved".to_string(),
                        payload: vec![IrType::integer(32, true), IrType::integer(32, true)],
                    },
                    VariantLayout {
                        name: "Lost".to_string(),
                        payload: Vec::new(),
                    },
                    VariantLayout {
                        name: "At".to_string(),
                        payload: vec![IrType::Struct(StructId(1))],
                    },
                ],
            }],
            source_files: Vec::new(),
        };
        let layout = DataLayout::new(&module);
        // flag@0, count@4 (выравнивание 4), small@8; размер 12 (кратен 4).
        assert_eq!(layout.structs[0].field_offsets, vec![0, 4, 8]);
        assert_eq!(
            layout.structs[0].layout,
            TypeLayout {
                size: 12,
                alignment: 4
            }
        );
        assert_eq!(
            layout.structs[1].layout,
            TypeLayout {
                size: 12,
                alignment: 4
            }
        );
        // Номер варианта — 1 байт, данные с 4-го байта; наибольший вариант — 12 байт.
        let event = &layout.enums[0];
        assert_eq!(event.tag_size, 1);
        assert_eq!(
            event.variant_field_offsets,
            vec![vec![4, 8], vec![], vec![4]]
        );
        assert_eq!(
            event.layout,
            TypeLayout {
                size: 16,
                alignment: 4
            }
        );
        assert_eq!(
            layout.layout_of(&IrType::Array(Box::new(IrType::Boolean))),
            TypeLayout {
                size: 16,
                alignment: 8
            }
        );
    }

    /// `vector3` в структуре — 12 байт с выравниванием 16, как в std430 у видеокарты.
    #[test]
    fn vector3_fields_leave_their_tail_to_the_next_field() {
        let module = Module {
            functions: Vec::new(),
            structs: vec![StructLayout {
                name: "Projectile".to_string(),
                fields: vec![
                    ("position".to_string(), IrType::Vector(3)),
                    ("velocity".to_string(), IrType::Vector(3)),
                    ("bounces".to_string(), IrType::integer(32, false)),
                    ("weight".to_string(), IrType::Float64),
                    ("tint".to_string(), IrType::Vector(3)),
                ],
            }],
            enums: vec![EnumLayout {
                name: "Hit".to_string(),
                variants: vec![VariantLayout {
                    name: "At".to_string(),
                    payload: vec![IrType::Vector(3), IrType::integer(8, false)],
                }],
            }],
            source_files: Vec::new(),
        };
        let layout = DataLayout::new(&module);
        // position@0 (12 байт), velocity@16, bounces@28 — в хвосте velocity, weight@32,
        // tint@48; размер 64 (кратен 16).
        assert_eq!(layout.structs[0].field_offsets, vec![0, 16, 28, 32, 48]);
        assert_eq!(
            layout.structs[0].layout,
            TypeLayout {
                size: 64,
                alignment: 16
            }
        );
        // Номер — байт 0, вектор — с 16, байт варианта — 28; размер 32.
        assert_eq!(layout.enums[0].variant_field_offsets, vec![vec![16, 28]]);
        assert_eq!(layout.enums[0].layout.size, 32);
        // Сам тип (элемент массива) — 16 байт.
        assert_eq!(
            layout.layout_of(&IrType::Vector(3)),
            TypeLayout {
                size: 16,
                alignment: 16
            }
        );
    }
}
