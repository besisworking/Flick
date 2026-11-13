//! Текстуры видеокарты (`gpu-v1.md`, «Текстуры») на процессоре.
//!
//! `GpuTexture` — структура `{ регион, ширина, высота, точки }`: точки — массив `uint32` по
//! строкам сверху вниз, в каждом числе цвет RGBA по байту (красный — младший байт, как в
//! формате Vulkan `R8G8B8A8_UNORM`), поэтому байты передаются видеокарте как есть.
//!
//! Методы — вызовы служебных функций IR (`texture_functions`): их тела — эталон на
//! процессоре (интерпретатор и машинный код), а генератор SPIR-V вместо вызова пишет
//! команды картинок видеокарты.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, EnumId, FunctionBuilder,
    FunctionId, HostAccess, IntegerType, IrType, MathFunction, Operation, StructId, StructLayout,
    Terminator, TrapCode, ValueId, srgb, texture_functions,
};
use syntax_tree::{Argument, Expression, ExpressionKind};
use type_checking::Type;

use crate::lowerer::{FunctionState, Lowerer, LoweringResult, unsupported};

const UINT32: IrType = IrType::Integer(IntegerType {
    bits: 32,
    is_signed: false,
});
const INDEX: IrType = IrType::Integer(IntegerType::INDEX);
const COLOR: IrType = IrType::Vector(4);

impl Lowerer<'_> {
    /// Раскладка `GpuTexture`. Имя структуры говорит генератору SPIR-V, что это текстура.
    pub(crate) fn gpu_texture_layout(&mut self) -> StructId {
        if let Some(id) = self.gpu_texture_layout {
            return id;
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: "GpuTexture".to_string(),
            fields: vec![
                ("region".to_string(), IrType::Region),
                ("width".to_string(), UINT32),
                ("height".to_string(), UINT32),
                ("texels".to_string(), IrType::Array(Box::new(UINT32))),
                // Уровней детализации: точки всех уровней — подряд в `texels`.
                ("levels".to_string(), UINT32),
                // Цвета sRGB (`Gpu.NewTextureSrgb`): ступени — в гамме sRGB, чтение и
                // сглаживание дают линейную яркость, запись кодирует обратно.
                ("srgb".to_string(), IrType::Boolean),
            ],
        });
        self.gpu_texture_layout = Some(id);
        id
    }

    /// Раскладка `GpuTextureFloat`: точки — по четыре `float32` (`vector4_float32`).
    pub(crate) fn gpu_float_texture_layout(&mut self) -> StructId {
        if let Some(id) = self.gpu_float_texture_layout {
            return id;
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: "GpuTextureFloat".to_string(),
            fields: vec![
                ("region".to_string(), IrType::Region),
                ("width".to_string(), UINT32),
                ("height".to_string(), UINT32),
                ("texels".to_string(), IrType::Array(Box::new(COLOR))),
                ("levels".to_string(), UINT32),
            ],
        });
        self.gpu_float_texture_layout = Some(id);
        id
    }

    /// Раскладка текстуры одного из видов.
    pub(crate) fn any_texture_layout(&mut self, float: bool) -> StructId {
        if float {
            self.gpu_float_texture_layout()
        } else {
            self.gpu_texture_layout()
        }
    }

    /// `Gpu.NewTexture(width, height, color)` и методы `GpuTexture`.
    pub(crate) fn lower_gpu_texture_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "a `GpuTexture` method without a value");
        };
        let float = matches!(
            self.expression_type(state, object),
            Type::Named { symbol, .. } if Some(symbol) == self.gpu_float_texture_symbol
        );
        if name == "BuildMipmaps" {
            return self.lower_build_mipmaps(state, object, float, expression, result_type);
        }
        if let Some(color) =
            self.lower_automatic_level(state, object, name, float, arguments, result_type.clone())?
        {
            return Ok(color);
        }
        let texture = if matches!(name, "Write" | "WritePixels") {
            // Запись — в ту же текстуру: её ручка (точки лежат в памяти, сама структура не
            // меняется).
            let place = self.lower_place(state, object)?;
            let layout = self.any_texture_layout(float);
            self.append(
                state,
                Operation::Load { pointer: place },
                IrType::Struct(layout),
            )
        } else {
            self.lower_expression(state, object)?
        };
        if name == "Release" {
            self.release_gpu_array(state, texture);
            return Ok(self.constant(state, Constant::Unit, IrType::Unit));
        }
        let mut call_arguments = vec![texture];
        for argument in arguments {
            call_arguments.push(self.lower_expression(state, &argument.value)?);
        }
        let helper = match (name, float) {
            ("WritePixels", false) => WRITE_PIXELS,
            ("ReadLevel" | "WriteLevel", _) => {
                return unsupported(expression.span, format!("`GpuTexture.{name}`"));
            }
            _ => match texture_functions::named(name, float) {
                Some(helper) => helper,
                None => return unsupported(expression.span, format!("`GpuTexture.{name}`")),
            },
        };
        let function = self.texture_function(helper);
        Ok(self.append(
            state,
            Operation::Call {
                function,
                arguments: call_arguments,
            },
            result_type,
        ))
    }

    /// `Gpu.NewTexture(width, height, color)` (и `Gpu.NewTextureFloat`): регион ровно на все
    /// точки, залитые цветом.
    pub(crate) fn lower_gpu_new_texture(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
        float: bool,
        srgb: bool,
    ) -> LoweringResult<ValueId> {
        let [width, height, color] = arguments else {
            return unsupported(
                expression.span,
                "`Gpu.NewTexture` without its sizes and color",
            );
        };
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`Gpu.NewTexture` without a `Result`");
        };
        let width = self.lower_expression(state, &width.value)?;
        let height = self.lower_expression(state, &height.value)?;
        let color = self.lower_expression(state, &color.value)?;
        let wide = |lowerer: &mut Self, state: &mut FunctionState, value| {
            lowerer.append(
                state,
                Operation::Convert {
                    value,
                    mode: ConversionMode::Exact,
                },
                INDEX,
            )
        };
        let wide_width = wide(self, state, width);
        let wide_height = wide(self, state, height);
        let count = self.append(
            state,
            checked(BinaryOperator::Multiply, wide_width, wide_height),
            INDEX,
        );
        let point_size = self.constant(state, Constant::Integer(if float { 16 } else { 4 }), INDEX);
        let capacity = self.append(
            state,
            checked(BinaryOperator::Multiply, count, point_size),
            INDEX,
        );
        // В общей памяти, если программа подключена к видеокарте: точки копирует сама
        // видеокарта, а не процессор.
        let region = self.append(
            state,
            Operation::RegionCreate {
                capacity,
                for_gpu: true,
            },
            IrType::Region,
        );
        let (initial, element, element_type) = if float {
            (
                color,
                COLOR,
                Type::Primitive(type_checking::Primitive::Vector4Float32),
            )
        } else {
            let color = if srgb {
                let encode = self.texture_function(texture_functions::SRGB_ENCODE);
                self.append(
                    state,
                    Operation::Call {
                        function: encode,
                        arguments: vec![color],
                    },
                    COLOR,
                )
            } else {
                color
            };
            let pack = self.texture_function(texture_functions::PACK);
            let packed = self.append(
                state,
                Operation::Call {
                    function: pack,
                    arguments: vec![color],
                },
                UINT32,
            );
            (
                packed,
                UINT32,
                Type::Primitive(type_checking::Primitive::UInt32),
            )
        };
        let (Some(result_symbol), Some(memory_error), Some(array_symbol)) = (
            self.result_symbol,
            self.memory_error_symbol,
            self.array_symbol,
        ) else {
            return unsupported(
                expression.span,
                "`Gpu.NewTexture` without `Result` or `Array`",
            );
        };
        let allocation_type = Type::Named {
            symbol: result_symbol,
            arguments: vec![
                Type::Named {
                    symbol: array_symbol,
                    arguments: vec![element_type],
                },
                Type::Named {
                    symbol: memory_error,
                    arguments: Vec::new(),
                },
            ],
        };
        let allocation_layout = self.enum_layout(&allocation_type, expression.span)?;
        let allocated = self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result: allocation_layout,
            },
            IrType::Enum(allocation_layout),
        );
        // Регион ровно нужной ёмкости: выделение в нём всегда удаётся.
        let ok_index = self.result_variant(allocation_layout, "Ok");
        let texels = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: ok_index,
                field: 0,
            },
            IrType::Array(Box::new(element)),
        );
        let layout = self.any_texture_layout(float);
        let one_level = self.constant(state, Constant::Integer(1), UINT32);
        let mut fields = vec![region, width, height, texels, one_level];
        if !float {
            fields.push(self.constant(state, Constant::Boolean(srgb), IrType::Boolean));
        }
        let texture = self.append(
            state,
            Operation::MakeStruct { layout, fields },
            IrType::Struct(layout),
        );
        let ok_variant = self.result_variant(result_layout, "Ok");
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout: result_layout,
                variant: ok_variant,
                payload: vec![texture],
            },
            IrType::Enum(result_layout),
        ))
    }

    /// `texture.Sample…(pixel.поле)` в пиксельном шейдере, где `pixel` — его вход: уровень
    /// детализации — по тому, как поле меняется к соседним точкам (скрытые параметры
    /// шейдера), как у видеокарты. `None` — это другое чтение.
    fn lower_automatic_level(
        &mut self,
        state: &mut FunctionState,
        object: &Expression,
        name: &str,
        float: bool,
        arguments: &[Argument],
        result_type: IrType,
    ) -> LoweringResult<Option<ValueId>> {
        let Some(gradients) = state.gradients else {
            return Ok(None);
        };
        let Some(sample) = texture_functions::named(name, float) else {
            return Ok(None);
        };
        if texture_functions::sampling(sample).is_none() || texture_functions::has_level(sample) {
            return Ok(None);
        }
        let [argument] = arguments else {
            return Ok(None);
        };
        let ExpressionKind::Member {
            object: source,
            member,
        } = &argument.value.kind
        else {
            return Ok(None);
        };
        let ExpressionKind::Name(source_name) = &source.kind else {
            return Ok(None);
        };
        if self.symbol_at(state.file, source_name.span) != Some(gradients.input) {
            return Ok(None);
        }
        let IrType::Struct(input_layout) = state.builder.value_type(gradients.across).clone()
        else {
            return Ok(None);
        };
        let Some(field) = self.module.structs[input_layout.0]
            .fields
            .iter()
            .position(|(field_name, _)| *field_name == member.text)
        else {
            return Ok(None);
        };
        let texture = self.lower_expression(state, object)?;
        let point = self.lower_expression(state, &argument.value)?;
        let mut changes = Vec::new();
        for whole in [gradients.across, gradients.down] {
            changes.push(self.append(
                state,
                Operation::ExtractField {
                    value: whole,
                    field,
                },
                IrType::Vector(2),
            ));
        }
        let mut sizes = Vec::new();
        for operation in ["Width", "Height"] {
            let helper = texture_functions::named(operation, float).unwrap_or_default();
            let helper = self.texture_function(helper);
            sizes.push(self.append(
                state,
                Operation::Call {
                    function: helper,
                    arguments: vec![texture],
                },
                UINT32,
            ));
        }
        let lod_function = self.texture_function(texture_functions::MIP_LOD);
        let lod = self.append(
            state,
            Operation::Call {
                function: lod_function,
                arguments: vec![sizes[0], sizes[1], changes[0], changes[1]],
            },
            IrType::Float32,
        );
        let leveled = texture_functions::named(&format!("{name}Level"), float).unwrap_or_default();
        let leveled = self.texture_function(leveled);
        Ok(Some(self.append(
            state,
            Operation::Call {
                function: leveled,
                arguments: vec![texture, point, lod],
            },
            result_type,
        )))
    }

    /// `texture.BuildMipmaps()`: уровни детализации из уровня 0 (место под них — новый регион
    /// текстуры, если его ещё нет). Ответ — `Result<void, GpuError>` (всегда `Ok`: регион
    /// ровно нужной ёмкости).
    fn lower_build_mipmaps(
        &mut self,
        state: &mut FunctionState,
        object: &Expression,
        float: bool,
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let place = self.lower_place(state, object)?;
        let (Some(result_symbol), Some(memory_error), Some(array_symbol)) = (
            self.result_symbol,
            self.memory_error_symbol,
            self.array_symbol,
        ) else {
            return unsupported(
                expression.span,
                "`BuildMipmaps` without `Result` or `Array`",
            );
        };
        let element_type = Type::Primitive(if float {
            type_checking::Primitive::Vector4Float32
        } else {
            type_checking::Primitive::UInt32
        });
        let allocation_type = Type::Named {
            symbol: result_symbol,
            arguments: vec![
                Type::Named {
                    symbol: array_symbol,
                    arguments: vec![element_type],
                },
                Type::Named {
                    symbol: memory_error,
                    arguments: Vec::new(),
                },
            ],
        };
        let allocation_layout = self.enum_layout(&allocation_type, expression.span)?;
        let name = if float {
            texture_functions::FLOAT_BUILD_MIPMAPS
        } else {
            texture_functions::BUILD_MIPMAPS
        };
        let function = match self.texture_functions.get(name) {
            Some(&id) => id,
            None => {
                let ok_index = self.result_variant(allocation_layout, "Ok");
                let offset = self.texture_function(texture_functions::MIP_OFFSET);
                let (read, write) = if float {
                    (
                        texture_functions::FLOAT_READ_LEVEL,
                        texture_functions::FLOAT_WRITE_LEVEL,
                    )
                } else {
                    (
                        texture_functions::READ_LEVEL,
                        texture_functions::WRITE_LEVEL,
                    )
                };
                let read = self.texture_function(read);
                let write = self.texture_function(write);
                let layout = self.any_texture_layout(float);
                let function = build_mipmaps(
                    IrType::Struct(layout),
                    float,
                    (allocation_layout, ok_index),
                    (offset, read, write),
                    name,
                );
                let id = FunctionId(self.module.functions.len());
                self.module.functions.push(function);
                self.texture_functions.insert(name, id);
                id
            }
        };
        self.append(
            state,
            Operation::Call {
                function,
                arguments: vec![place],
            },
            IrType::Unit,
        );
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`BuildMipmaps` without a `Result`");
        };
        let ok_variant = self.result_variant(result_layout, "Ok");
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout: result_layout,
                variant: ok_variant,
                payload: Vec::new(),
            },
            IrType::Enum(result_layout),
        ))
    }

    /// Служебная функция текстур (строится один раз на программу).
    pub(crate) fn texture_function(&mut self, name: &'static str) -> FunctionId {
        if let Some(&id) = self.texture_functions.get(name) {
            return id;
        }
        let float = texture_functions::operation(name).is_some_and(|(_, float)| float);
        let layout = self.any_texture_layout(float);
        let texture = IrType::Struct(layout);
        let function = match name {
            texture_functions::PACK => build_pack(),
            texture_functions::SRGB_PACK => build_srgb_pack(),
            texture_functions::SRGB_DECODE => build_srgb(true),
            texture_functions::SRGB_ENCODE => build_srgb(false),
            texture_functions::READ => build_read(texture),
            texture_functions::FLOAT_READ => build_float_read(texture),
            texture_functions::WRITE => {
                let pack = self.texture_function(texture_functions::PACK);
                let srgb_pack = self.texture_function(texture_functions::SRGB_PACK);
                build_write(texture, Some((pack, srgb_pack)), name)
            }
            texture_functions::FLOAT_WRITE => build_write(texture, None, name),
            texture_functions::MIP_OFFSET => build_mip_offset(),
            texture_functions::MIP_LOD => build_mip_lod(),
            texture_functions::READ_LEVEL | texture_functions::FLOAT_READ_LEVEL => {
                let offset = self.texture_function(texture_functions::MIP_OFFSET);
                build_read_level(texture, offset, !float, name)
            }
            texture_functions::WRITE_LEVEL | texture_functions::FLOAT_WRITE_LEVEL => {
                let offset = self.texture_function(texture_functions::MIP_OFFSET);
                let pack = (!float).then(|| {
                    (
                        self.texture_function(texture_functions::PACK),
                        self.texture_function(texture_functions::SRGB_PACK),
                    )
                });
                build_write_level(texture, offset, pack, name)
            }
            _ if texture_functions::has_level(name) => {
                let (nearest, clamped) = texture_functions::sampling(name).unwrap_or_default();
                let at = sample_at_name(float, nearest, clamped);
                let at = self.texture_function(at);
                build_level_sample(texture, at, name, nearest)
            }
            _ if sample_at_mode(name).is_some() => {
                let (nearest, clamped) = sample_at_mode(name).unwrap_or_default();
                let read = self.texture_function(if float {
                    texture_functions::FLOAT_READ_LEVEL
                } else {
                    texture_functions::READ_LEVEL
                });
                build_sample(texture, read, name, nearest, clamped, true)
            }
            _ if texture_functions::sampling(name).is_some() => {
                let (nearest, clamped) = texture_functions::sampling(name).unwrap_or_default();
                let read = self.texture_function(if float {
                    texture_functions::FLOAT_READ
                } else {
                    texture_functions::READ
                });
                build_sample(texture, read, name, nearest, clamped, false)
            }
            texture_functions::WIDTH | texture_functions::FLOAT_WIDTH => {
                build_size(texture, 1, name)
            }
            texture_functions::LEVELS | texture_functions::FLOAT_LEVELS => {
                build_size(texture, LEVELS_FIELD, name)
            }
            WRITE_PIXELS => build_write_pixels(texture),
            _ => build_size(texture, 2, name),
        };
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(function);
        self.texture_functions.insert(name, id);
        id
    }
}

fn checked(operator: BinaryOperator, left: ValueId, right: ValueId) -> Operation {
    Operation::Binary {
        operator,
        mode: ArithmeticMode::Checked,
        left,
        right,
    }
}

/// `GpuTextureFloat.Read(texture, x, y) → цвет`: точка как есть.
fn build_float_read(texture_type: IrType) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        texture_functions::FLOAT_READ,
        vec![texture_type, UINT32, UINT32],
        COLOR,
    );
    let (texture, x, y) = (emit.parameter(0), emit.parameter(1), emit.parameter(2));
    emit.host_access(texture, COLOR, HostAccess::Read);
    let address = emit.texel_address(texture, x, y, COLOR);
    let color = emit.op(Operation::Load { pointer: address }, COLOR);
    emit.builder.terminate(Terminator::Return(Some(color)));
    emit.finish()
}

/// `GpuTexture.WritePixels(texture, pixels) → boolean`: вся картинка байтами RGBA (по
/// строкам сверху вниз) — только на процессоре.
const WRITE_PIXELS: &str = "GpuTexture.WritePixels";
/// Поля текстуры: число уровней (у обоих видов) и отметка sRGB (у `GpuTexture`).
const LEVELS_FIELD: usize = 4;
const SRGB_FIELD: usize = 5;

/// Имя чтения одного уровня способом `(nearest, clamped)`.
fn sample_at_name(float: bool, nearest: bool, clamped: bool) -> &'static str {
    let names = if float {
        texture_functions::FLOAT_SAMPLE_AT
    } else {
        texture_functions::SAMPLE_AT
    };
    names[usize::from(nearest) + 2 * usize::from(clamped)]
}

/// Способ чтения одного уровня по имени (`None` — это не оно).
fn sample_at_mode(name: &str) -> Option<(bool, bool)> {
    texture_functions::SAMPLE_AT
        .iter()
        .chain(texture_functions::FLOAT_SAMPLE_AT.iter())
        .position(|candidate| *candidate == name)
        .map(|position| {
            let mode = position % 4;
            (mode % 2 == 1, mode >= 2)
        })
}

/// Служебные функции буфера глубины (только на процессоре: в коде видеокарты буфера нет —
/// с ним работает само рисование).
pub(crate) mod depth_functions {
    pub const READ: &str = "GpuDepthBuffer.Read";
    pub const CLEAR: &str = "GpuDepthBuffer.Clear";
    /// `Test(buffer, x, y, depth) → boolean`: ближе ли точка записанной; если да — её
    /// глубина записывается.
    pub const TEST: &str = "GpuDepthBuffer.Test";
}

impl Lowerer<'_> {
    /// Раскладка `GpuDepthBuffer`: `{ регион, ширина, высота, глубины float32 }`.
    pub(crate) fn gpu_depth_layout(&mut self) -> StructId {
        if let Some(id) = self.gpu_depth_layout {
            return id;
        }
        let id = StructId(self.module.structs.len());
        self.module.structs.push(StructLayout {
            name: "GpuDepthBuffer".to_string(),
            fields: vec![
                ("region".to_string(), IrType::Region),
                ("width".to_string(), UINT32),
                ("height".to_string(), UINT32),
                (
                    "depths".to_string(),
                    IrType::Array(Box::new(IrType::Float32)),
                ),
            ],
        });
        self.gpu_depth_layout = Some(id);
        id
    }

    pub(crate) fn depth_function(&mut self, name: &'static str) -> FunctionId {
        if let Some(&id) = self.texture_functions.get(name) {
            return id;
        }
        let buffer = IrType::Struct(self.gpu_depth_layout());
        let function = match name {
            depth_functions::READ => build_depth_read(buffer),
            depth_functions::CLEAR => build_depth_clear(buffer),
            _ => build_depth_test(buffer),
        };
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(function);
        self.texture_functions.insert(name, id);
        id
    }

    /// `Gpu.NewDepthBuffer(width, height)` и методы `GpuDepthBuffer`.
    pub(crate) fn lower_gpu_depth_method(
        &mut self,
        state: &mut FunctionState,
        name: &str,
        callee: &Expression,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let ExpressionKind::Member { object, .. } = &callee.kind else {
            return unsupported(callee.span, "a `GpuDepthBuffer` method without a value");
        };
        let layout = self.gpu_depth_layout();
        let buffer = if name == "Clear" {
            let place = self.lower_place(state, object)?;
            self.append(
                state,
                Operation::Load { pointer: place },
                IrType::Struct(layout),
            )
        } else {
            self.lower_expression(state, object)?
        };
        match name {
            "Release" => {
                self.release_gpu_array(state, buffer);
                Ok(self.constant(state, Constant::Unit, IrType::Unit))
            }
            "Width" | "Height" => Ok(self.append(
                state,
                Operation::ExtractField {
                    value: buffer,
                    field: if name == "Width" { 1 } else { 2 },
                },
                UINT32,
            )),
            "Read" | "Clear" => {
                let mut call_arguments = vec![buffer];
                for argument in arguments {
                    call_arguments.push(self.lower_expression(state, &argument.value)?);
                }
                let function = self.depth_function(if name == "Read" {
                    depth_functions::READ
                } else {
                    depth_functions::CLEAR
                });
                Ok(self.append(
                    state,
                    Operation::Call {
                        function,
                        arguments: call_arguments,
                    },
                    result_type,
                ))
            }
            _ => unsupported(expression.span, format!("`GpuDepthBuffer.{name}`")),
        }
    }

    /// `Gpu.NewDepthBuffer(width, height)`: регион на все точки, глубина 1.
    pub(crate) fn lower_gpu_new_depth_buffer(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
    ) -> LoweringResult<ValueId> {
        let [width, height] = arguments else {
            return unsupported(expression.span, "`Gpu.NewDepthBuffer` without its sizes");
        };
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`Gpu.NewDepthBuffer` without a `Result`");
        };
        let width = self.lower_expression(state, &width.value)?;
        let height = self.lower_expression(state, &height.value)?;
        let far = self.constant(state, Constant::Float(1.0), IrType::Float32);
        let (region, depths) = self.texel_array(
            state,
            width,
            height,
            far,
            Type::Primitive(type_checking::Primitive::Float32),
            expression,
        )?;
        let layout = self.gpu_depth_layout();
        let buffer = self.append(
            state,
            Operation::MakeStruct {
                layout,
                fields: vec![region, width, height, depths],
            },
            IrType::Struct(layout),
        );
        let ok_variant = self.result_variant(result_layout, "Ok");
        Ok(self.append(
            state,
            Operation::MakeVariant {
                layout: result_layout,
                variant: ok_variant,
                payload: vec![buffer],
            },
            IrType::Enum(result_layout),
        ))
    }

    /// Регион ровно на `width × height` значений и массив в нём, залитый `initial`.
    fn texel_array(
        &mut self,
        state: &mut FunctionState,
        width: ValueId,
        height: ValueId,
        initial: ValueId,
        element: Type,
        expression: &Expression,
    ) -> LoweringResult<(ValueId, ValueId)> {
        let wide_width = self.append(
            state,
            Operation::Convert {
                value: width,
                mode: ConversionMode::Exact,
            },
            INDEX,
        );
        let wide_height = self.append(
            state,
            Operation::Convert {
                value: height,
                mode: ConversionMode::Exact,
            },
            INDEX,
        );
        let count = self.append(
            state,
            checked(BinaryOperator::Multiply, wide_width, wide_height),
            INDEX,
        );
        let four = self.constant(state, Constant::Integer(4), INDEX);
        let capacity = self.append(state, checked(BinaryOperator::Multiply, count, four), INDEX);
        // В общей памяти, если программа подключена к видеокарте: точки копирует сама
        // видеокарта, а не процессор.
        let region = self.append(
            state,
            Operation::RegionCreate {
                capacity,
                for_gpu: true,
            },
            IrType::Region,
        );
        let (Some(result_symbol), Some(memory_error), Some(array_symbol)) = (
            self.result_symbol,
            self.memory_error_symbol,
            self.array_symbol,
        ) else {
            return unsupported(expression.span, "GPU memory without `Result` or `Array`");
        };
        let element_type = self.lower_type(&element, expression.span)?;
        let allocation_type = Type::Named {
            symbol: result_symbol,
            arguments: vec![
                Type::Named {
                    symbol: array_symbol,
                    arguments: vec![element],
                },
                Type::Named {
                    symbol: memory_error,
                    arguments: Vec::new(),
                },
            ],
        };
        let allocation_layout = self.enum_layout(&allocation_type, expression.span)?;
        let allocated = self.append(
            state,
            Operation::RegionAllocateArray {
                region,
                count,
                initial,
                result: allocation_layout,
            },
            IrType::Enum(allocation_layout),
        );
        let ok_index = self.result_variant(allocation_layout, "Ok");
        let values = self.append(
            state,
            Operation::ExtractVariantField {
                value: allocated,
                variant: ok_index,
                field: 0,
            },
            IrType::Array(Box::new(element_type)),
        );
        Ok((region, values))
    }
}

/// `GpuDepthBuffer.Read(buffer, x, y) → float32`.
fn build_depth_read(buffer_type: IrType) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        depth_functions::READ,
        vec![buffer_type, UINT32, UINT32],
        IrType::Float32,
    );
    let (buffer, x, y) = (emit.parameter(0), emit.parameter(1), emit.parameter(2));
    emit.host_access(buffer, IrType::Float32, HostAccess::Read);
    let address = emit.texel_address(buffer, x, y, IrType::Float32);
    let depth = emit.op(Operation::Load { pointer: address }, IrType::Float32);
    emit.builder.terminate(Terminator::Return(Some(depth)));
    emit.finish()
}

/// `GpuDepthBuffer.Test(buffer, x, y, depth) → boolean`: проверка глубины Vulkan «меньше»:
/// точка рисуется, если она строго ближе записанной; тогда записывается её глубина.
fn build_depth_test(buffer_type: IrType) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        depth_functions::TEST,
        vec![buffer_type, UINT32, UINT32, IrType::Float32],
        IrType::Boolean,
    );
    let (buffer, x, y, depth) = (
        emit.parameter(0),
        emit.parameter(1),
        emit.parameter(2),
        emit.parameter(3),
    );
    emit.host_access(buffer, IrType::Float32, HostAccess::Write);
    let address = emit.texel_address(buffer, x, y, IrType::Float32);
    let stored = emit.op(Operation::Load { pointer: address }, IrType::Float32);
    let nearer = emit.compare(Comparison::Less, depth, stored);
    let write = emit.builder.create_block();
    let done = emit.builder.create_block();
    emit.builder.branch(nearer, write, done, done);
    emit.builder.switch_to(write);
    emit.op(
        Operation::Store {
            pointer: address,
            value: depth,
        },
        IrType::Unit,
    );
    emit.builder.jump(done, Vec::new());
    emit.builder.switch_to(done);
    emit.builder.terminate(Terminator::Return(Some(nearer)));
    emit.finish()
}

/// `GpuDepthBuffer.Clear(buffer)`: глубина 1 во всех точках.
fn build_depth_clear(buffer_type: IrType) -> intermediate_representation::Function {
    let mut emit = Emit::new(depth_functions::CLEAR, vec![buffer_type], IrType::Unit);
    let buffer = emit.parameter(0);
    // Буфер живёт в памяти видеокарты — заливает она сама, перед следующим рисованием.
    let cleared = emit.host_access(buffer, IrType::Float32, HostAccess::ClearDepth);
    let fill = emit.builder.create_block();
    let done = emit.builder.create_block();
    emit.builder.branch(cleared, done, fill, fill);
    emit.builder.switch_to(done);
    emit.builder.terminate(Terminator::Return(None));
    emit.builder.switch_to(fill);
    let depths = emit.op(
        Operation::ExtractField {
            value: buffer,
            field: 3,
        },
        IrType::Array(Box::new(IrType::Float32)),
    );
    let count = emit.op(Operation::ArrayCount { array: depths }, INDEX);
    let far = emit.float(1.0);
    let zero = emit.op(Operation::Constant(Constant::Integer(0)), INDEX);
    let one = emit.op(Operation::Constant(Constant::Integer(1)), INDEX);
    let header = emit.builder.create_block();
    let index = emit.builder.add_block_parameter(header, INDEX);
    let check = emit.builder.create_block();
    let inside = emit.builder.create_block();
    let step = emit.builder.create_block();
    let next = emit.builder.add_block_parameter(step, INDEX);
    let exit = emit.builder.create_block();
    emit.builder.jump(header, vec![zero]);
    emit.builder.switch_to(header);
    emit.builder.enter_loop(check, exit, step);
    emit.builder.switch_to(check);
    let more = emit.compare(Comparison::Less, index, count);
    emit.builder.branch(more, inside, exit, inside);
    emit.builder.switch_to(inside);
    let address = emit.op(
        Operation::ArrayElementAddress {
            array: depths,
            index,
        },
        IrType::pointer_to(IrType::Float32),
    );
    emit.op(
        Operation::Store {
            pointer: address,
            value: far,
        },
        IrType::Unit,
    );
    let following = emit.binary(BinaryOperator::Add, index, one, INDEX);
    emit.builder.jump(step, vec![following]);
    emit.builder.switch_to(step);
    emit.builder.jump(header, vec![next]);
    emit.builder.switch_to(exit);
    emit.builder.terminate(Terminator::Return(None));
    emit.finish()
}

/// Построение служебной функции: короткие имена для частых команд.
struct Emit {
    builder: FunctionBuilder,
}

impl Emit {
    fn new(name: &str, parameters: Vec<IrType>, return_type: IrType) -> Self {
        Emit {
            builder: FunctionBuilder::new(name.to_string(), parameters, return_type),
        }
    }

    fn parameter(&self, index: usize) -> ValueId {
        self.builder.parameters()[index]
    }

    fn op(&mut self, operation: Operation, value_type: IrType) -> ValueId {
        self.builder.append(operation, value_type)
    }

    fn integer(&mut self, value: u32) -> ValueId {
        self.op(
            Operation::Constant(Constant::Integer(i128::from(value))),
            UINT32,
        )
    }

    fn float(&mut self, value: f32) -> ValueId {
        self.op(
            Operation::Constant(Constant::Float(f64::from(value))),
            IrType::Float32,
        )
    }

    fn binary(
        &mut self,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
        value_type: IrType,
    ) -> ValueId {
        self.op(checked(operator, left, right), value_type)
    }

    fn compare(&mut self, comparison: Comparison, left: ValueId, right: ValueId) -> ValueId {
        self.op(
            Operation::Compare {
                comparison,
                left,
                right,
            },
            IrType::Boolean,
        )
    }

    fn math(&mut self, function: MathFunction, arguments: Vec<ValueId>) -> ValueId {
        self.op(
            Operation::Math {
                function,
                arguments,
            },
            IrType::Float32,
        )
    }

    fn convert(&mut self, value: ValueId, mode: ConversionMode, value_type: IrType) -> ValueId {
        self.op(Operation::Convert { value, mode }, value_type)
    }

    /// `condition ? if_true : if_false` (оба значения уже посчитаны).
    fn select(
        &mut self,
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
        value_type: IrType,
    ) -> ValueId {
        let yes = self.builder.create_block();
        let no = self.builder.create_block();
        let merge = self.builder.create_block();
        let result = self.builder.add_block_parameter(merge, value_type);
        self.builder.branch(condition, yes, no, merge);
        self.builder.switch_to(yes);
        self.builder.jump(merge, vec![if_true]);
        self.builder.switch_to(no);
        self.builder.jump(merge, vec![if_false]);
        self.builder.switch_to(merge);
        result
    }

    fn index(&mut self, value: u64) -> ValueId {
        self.op(
            Operation::Constant(Constant::Integer(i128::from(value))),
            INDEX,
        )
    }

    /// Размер уровня: `max(1, size >> level)`.
    fn level_size(&mut self, size: ValueId, level: ValueId) -> ValueId {
        let shifted = self.binary(BinaryOperator::ShiftRight, size, level, UINT32);
        let zero = self.integer(0);
        let one = self.integer(1);
        let empty = self.compare(Comparison::Equal, shifted, zero);
        self.select(empty, one, shifted, UINT32)
    }

    /// Цикл `for counter in start..end` одного целого типа: тело строит `body` (его блок
    /// кончается переходом к следующему шагу сам).
    fn count(
        &mut self,
        start: ValueId,
        end: ValueId,
        counter_type: IrType,
        body: impl FnOnce(&mut Emit, ValueId),
    ) {
        let header = self.builder.create_block();
        let counter = self
            .builder
            .add_block_parameter(header, counter_type.clone());
        let check = self.builder.create_block();
        let inside = self.builder.create_block();
        let step = self.builder.create_block();
        let next = self.builder.add_block_parameter(step, counter_type.clone());
        let exit = self.builder.create_block();
        self.builder.jump(header, vec![start]);
        self.builder.switch_to(header);
        self.builder.enter_loop(check, exit, step);
        self.builder.switch_to(check);
        let more = self.compare(Comparison::Less, counter, end);
        self.builder.branch(more, inside, exit, inside);
        self.builder.switch_to(inside);
        body(self, counter);
        let one = self.op(
            Operation::Constant(Constant::Integer(1)),
            counter_type.clone(),
        );
        let following = self.binary(BinaryOperator::Add, counter, one, counter_type);
        self.builder.jump(step, vec![following]);
        self.builder.switch_to(step);
        self.builder.jump(header, vec![next]);
        self.builder.switch_to(exit);
    }

    /// Четыре байта цвета: у текстуры sRGB — `GpuSrgb.Pack` (пороги), иначе — `Pack`.
    fn packed_color(
        &mut self,
        texture: ValueId,
        color: ValueId,
        pack: FunctionId,
        srgb_pack: FunctionId,
    ) -> ValueId {
        let flagged = self.op(
            Operation::ExtractField {
                value: texture,
                field: SRGB_FIELD,
            },
            IrType::Boolean,
        );
        let yes = self.builder.create_block();
        let no = self.builder.create_block();
        let merge = self.builder.create_block();
        let result = self.builder.add_block_parameter(merge, UINT32);
        self.builder.branch(flagged, yes, no, merge);
        for (block, function) in [(yes, srgb_pack), (no, pack)] {
            self.builder.switch_to(block);
            let packed = self.op(
                Operation::Call {
                    function,
                    arguments: vec![color],
                },
                UINT32,
            );
            self.builder.jump(merge, vec![packed]);
        }
        self.builder.switch_to(merge);
        result
    }

    /// Цвет точки из четырёх байтов: ступень `n` — `n / 255`; у текстуры sRGB красный,
    /// зелёный и синий — из таблицы `srgb::decode_table` (те же числа, что `decode(n / 255)`:
    /// у ступени всего 256 значений).
    fn texel_color(&mut self, texture: ValueId, texel: ValueId) -> ValueId {
        let mut bytes = Vec::new();
        for lane in 0..4u32 {
            let shift = self.integer(8 * lane);
            let shifted = self.binary(BinaryOperator::ShiftRight, texel, shift, UINT32);
            let mask = self.integer(255);
            bytes.push(self.binary(BinaryOperator::BitwiseAnd, shifted, mask, UINT32));
        }
        let flagged = self.op(
            Operation::ExtractField {
                value: texture,
                field: SRGB_FIELD,
            },
            IrType::Boolean,
        );
        let yes = self.builder.create_block();
        let no = self.builder.create_block();
        let merge = self.builder.create_block();
        let result = self.builder.add_block_parameter(merge, COLOR);
        self.builder.branch(flagged, yes, no, merge);
        self.builder.switch_to(yes);
        let table = self.float_table(srgb::decode_table());
        let mut lanes = Vec::new();
        for byte in &bytes[..3] {
            let index = self.convert(*byte, ConversionMode::Exact, INDEX);
            let address = self.op(
                Operation::ArrayElementAddressInside {
                    array: table,
                    index,
                },
                IrType::pointer_to(IrType::Float32),
            );
            lanes.push(self.op(Operation::Load { pointer: address }, IrType::Float32));
        }
        lanes.push(self.byte_fraction(bytes[3]));
        let decoded = self.op(Operation::MakeVector { lanes }, COLOR);
        self.builder.jump(merge, vec![decoded]);
        self.builder.switch_to(no);
        let lanes = bytes.iter().map(|byte| self.byte_fraction(*byte)).collect();
        let plain = self.op(Operation::MakeVector { lanes }, COLOR);
        self.builder.jump(merge, vec![plain]);
        self.builder.switch_to(merge);
        result
    }

    /// Ступень `n` → `n / 255`.
    fn byte_fraction(&mut self, byte: ValueId) -> ValueId {
        let value = self.convert(byte, ConversionMode::Nearest, IrType::Float32);
        let scale = self.float(255.0);
        self.binary(BinaryOperator::Divide, value, scale, IrType::Float32)
    }

    /// Постоянная таблица чисел `float32`.
    fn float_table(&mut self, numbers: &[f32]) -> ValueId {
        let elements = numbers.iter().map(|number| self.float(*number)).collect();
        self.op(
            Operation::ConstantArray { elements },
            IrType::Array(Box::new(IrType::Float32)),
        )
    }

    /// Остановка программы, если `condition` ложно.
    fn trap_unless(&mut self, condition: ValueId, code: TrapCode) {
        let trap = self.builder.create_block();
        let inside = self.builder.create_block();
        self.builder.branch(condition, inside, trap, inside);
        self.builder.switch_to(trap);
        self.builder.terminate(Terminator::Trap(code));
        self.builder.switch_to(inside);
    }

    /// Адрес точки `(x, y)` текстуры (точка за краем — остановка).
    fn texel_address(
        &mut self,
        texture: ValueId,
        x: ValueId,
        y: ValueId,
        element: IrType,
    ) -> ValueId {
        let width = self.op(
            Operation::ExtractField {
                value: texture,
                field: 1,
            },
            UINT32,
        );
        let height = self.op(
            Operation::ExtractField {
                value: texture,
                field: 2,
            },
            UINT32,
        );
        let x_inside = self.compare(Comparison::Less, x, width);
        self.trap_unless(x_inside, TrapCode::PointOutsideTexture);
        let y_inside = self.compare(Comparison::Less, y, height);
        self.trap_unless(y_inside, TrapCode::PointOutsideTexture);
        let wide_x = self.convert(x, ConversionMode::Exact, INDEX);
        let wide_y = self.convert(y, ConversionMode::Exact, INDEX);
        let wide_width = self.convert(width, ConversionMode::Exact, INDEX);
        let row = self.binary(BinaryOperator::Multiply, wide_y, wide_width, INDEX);
        let index = self.binary(BinaryOperator::Add, row, wide_x, INDEX);
        let texels = self.op(
            Operation::ExtractField {
                value: texture,
                field: 3,
            },
            IrType::Array(Box::new(element.clone())),
        );
        self.op(
            Operation::ArrayElementAddress {
                array: texels,
                index,
            },
            IrType::pointer_to(element),
        )
    }

    /// Процессор обращается к точкам (`element` — тип точки): если картинка живёт в памяти
    /// видеокарты, её точки сначала возвращаются в память программы. Ответ — `bool`
    /// (`HostAccess::ClearDepth`: заливку сделает видеокарта).
    fn host_access(&mut self, texture: ValueId, element: IrType, mode: HostAccess) -> ValueId {
        let texels = self.op(
            Operation::ExtractField {
                value: texture,
                field: 3,
            },
            IrType::Array(Box::new(element)),
        );
        self.op(Operation::GpuHostAccess { texels, mode }, IrType::Boolean)
    }

    fn finish(self) -> intermediate_representation::Function {
        self.builder.finish()
    }
}

/// `GpuTexture.Pack(color) → uint32`: каждый канал обрезается до 0…1 (NaN — 0), умножается
/// на 255 и округляется до ближайшего (посередине — к чётному); красный — младший байт.
fn build_pack() -> intermediate_representation::Function {
    let mut emit = Emit::new(texture_functions::PACK, vec![COLOR], UINT32);
    let color = emit.parameter(0);
    let mut packed = emit.integer(0);
    for lane in 0..4u32 {
        let value = emit.op(
            Operation::VectorLane {
                vector: color,
                lane: lane as usize,
            },
            IrType::Float32,
        );
        let byte = pack_lane(&mut emit, value);
        let shift = emit.integer(8 * lane);
        let shifted = emit.binary(BinaryOperator::ShiftLeft, byte, shift, UINT32);
        packed = emit.binary(BinaryOperator::BitwiseOr, packed, shifted, UINT32);
    }
    emit.builder.terminate(Terminator::Return(Some(packed)));
    emit.finish()
}

/// Канал → байт: 0…1 (NaN — 0) × 255, к ближайшему (посередине — к чётному).
fn pack_lane(emit: &mut Emit, value: ValueId) -> ValueId {
    let scale = emit.float(255.0);
    let scaled = emit.binary(BinaryOperator::Multiply, value, scale, IrType::Float32);
    let zero = emit.float(0.0);
    // Сравнение с NaN ложно: NaN и отрицательные — 0.
    let positive = emit.compare(Comparison::Greater, scaled, zero);
    let limited = emit.math(MathFunction::Minimum, vec![scaled, scale]);
    let clamped = emit.select(positive, limited, zero, IrType::Float32);
    let rounded = emit.math(MathFunction::Round, vec![clamped]);
    emit.convert(rounded, ConversionMode::Exact, UINT32)
}

/// `GpuTexture.Read(texture, x, y) → цвет`: ступень `n` канала — `n / 255`; у текстуры
/// sRGB красный, зелёный и синий затем раскодируются в линейную яркость.
fn build_read(texture_type: IrType) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        texture_functions::READ,
        vec![texture_type, UINT32, UINT32],
        COLOR,
    );
    let (texture, x, y) = (emit.parameter(0), emit.parameter(1), emit.parameter(2));
    emit.host_access(texture, UINT32, HostAccess::Read);
    let address = emit.texel_address(texture, x, y, UINT32);
    let texel = emit.op(Operation::Load { pointer: address }, UINT32);
    let color = emit.texel_color(texture, texel);
    emit.builder.terminate(Terminator::Return(Some(color)));
    emit.finish()
}

/// `GpuSrgb.Pack(цвет) → uint32`: байт красного, зелёного и синего — число порогов
/// `srgb::encode_thresholds`, не больших яркости (поиск делением пополам: 8 сравнений без
/// переходов), прозрачность — как у `Pack`. Ответ — тот же, что `Pack(Encode(цвет))`, до
/// бита (`srgb::encode_thresholds`), а работы — в десятки раз меньше.
fn build_srgb_pack() -> intermediate_representation::Function {
    let mut emit = Emit::new(texture_functions::SRGB_PACK, vec![COLOR], UINT32);
    let color = emit.parameter(0);
    let table = emit.float_table(srgb::encode_thresholds());
    let mut packed = emit.integer(0);
    for lane in 0..4u32 {
        let value = vector_lane(&mut emit, color, lane as usize);
        let byte = if lane < 3 {
            let mut place = emit.integer(0);
            for step in [128u32, 64, 32, 16, 8, 4, 2, 1] {
                let step = emit.integer(step);
                let candidate = emit.binary(BinaryOperator::Add, place, step, UINT32);
                let index = emit.convert(candidate, ConversionMode::Exact, INDEX);
                let address = emit.op(
                    Operation::ArrayElementAddressInside {
                        array: table,
                        index,
                    },
                    IrType::pointer_to(IrType::Float32),
                );
                let threshold = emit.op(Operation::Load { pointer: address }, IrType::Float32);
                // NaN ни с чем не сравнивается: ступень 0, как у эталона.
                let reached = emit.compare(Comparison::GreaterOrEqual, value, threshold);
                place = emit.select(reached, candidate, place, UINT32);
            }
            place
        } else {
            pack_lane(&mut emit, value)
        };
        let shift = emit.integer(8 * lane);
        let shifted = emit.binary(BinaryOperator::ShiftLeft, byte, shift, UINT32);
        packed = emit.binary(BinaryOperator::BitwiseOr, packed, shifted, UINT32);
    }
    emit.builder.terminate(Terminator::Return(Some(packed)));
    emit.finish()
}

/// `GpuSrgb.Decode(цвет) → цвет` и `GpuSrgb.Encode` — по шагам `srgb::decode` и
/// `srgb::encode` для красного, зелёного и синего; прозрачность — как есть.
///
/// Три цвета считаются одной цепочкой действий над вектором: каждое действие вектора —
/// то же действие IEEE 754 над каждым числом, поэтому ответ тот же до бита, что у
/// `srgb::decode`/`encode` по отдельности, а делений и корней втрое меньше. Четвёртое
/// число вектора на время счёта — 1 (ни деления на ноль, ни NaN), в ответе — прозрачность.
fn build_srgb(decode: bool) -> intermediate_representation::Function {
    let name = if decode {
        texture_functions::SRGB_DECODE
    } else {
        texture_functions::SRGB_ENCODE
    };
    let mut emit = Emit::new(name, vec![COLOR], COLOR);
    let color = emit.parameter(0);
    let mut inputs = Vec::new();
    for lane in 0..3 {
        let value = vector_lane(&mut emit, color, lane);
        // Кодирование сначала ограничивает яркость 0…1 (NaN — 0).
        inputs.push(if decode {
            value
        } else {
            srgb_clamp(&mut emit, value)
        });
    }
    let one = emit.float(1.0);
    let values = emit.op(
        Operation::MakeVector {
            lanes: vec![inputs[0], inputs[1], inputs[2], one],
        },
        COLOR,
    );
    let (curve, linear) = if decode {
        srgb_decode(&mut emit, values)
    } else {
        srgb_encode(&mut emit, values)
    };
    let edge = emit.float(if decode {
        srgb::DECODE_EDGE
    } else {
        srgb::ENCODE_EDGE
    });
    let mut lanes = Vec::new();
    for (lane, input) in inputs.into_iter().enumerate() {
        let curve_lane = vector_lane(&mut emit, curve, lane);
        let linear_lane = vector_lane(&mut emit, linear, lane);
        let dark = emit.compare(Comparison::LessOrEqual, input, edge);
        lanes.push(emit.select(dark, linear_lane, curve_lane, IrType::Float32));
    }
    lanes.push(vector_lane(&mut emit, color, 3));
    let result = emit.op(Operation::MakeVector { lanes }, COLOR);
    emit.builder.terminate(Terminator::Return(Some(result)));
    emit.finish()
}

fn vector_lane(emit: &mut Emit, vector: ValueId, lane: usize) -> ValueId {
    emit.op(Operation::VectorLane { vector, lane }, IrType::Float32)
}

/// Вектор из четырёх одинаковых чисел.
fn filled(emit: &mut Emit, value: f32) -> ValueId {
    let lane = emit.float(value);
    emit.op(
        Operation::MakeVector {
            lanes: vec![lane; 4],
        },
        COLOR,
    )
}

/// Яркость, ограниченная 0…1 (NaN — 0), как в начале `srgb::encode`.
fn srgb_clamp(emit: &mut Emit, x: ValueId) -> ValueId {
    let float = IrType::Float32;
    let one = emit.float(1.0);
    let zero = emit.float(0.0);
    let below = emit.compare(Comparison::Less, x, one);
    let below_one = emit.select(below, x, one, float.clone());
    let positive = emit.compare(Comparison::Greater, x, zero);
    emit.select(positive, below_one, zero, float)
}

/// Корень из каждого числа вектора.
fn vector_square_root(emit: &mut Emit, value: ValueId) -> ValueId {
    emit.op(
        Operation::Math {
            function: MathFunction::SquareRoot,
            arguments: vec![value],
        },
        COLOR,
    )
}

/// Шаги `srgb::decode` над вектором ступеней: кривая и прямой участок.
fn srgb_decode(emit: &mut Emit, c: ValueId) -> (ValueId, ValueId) {
    let offset = filled(emit, srgb::OFFSET);
    let scale = filled(emit, srgb::SCALE);
    let shifted = emit.binary(BinaryOperator::Add, c, offset, COLOR);
    let a = emit.binary(BinaryOperator::Divide, shifted, scale, COLOR);
    let s = emit.binary(BinaryOperator::Multiply, a, a, COLOR);
    let mut y = filled(emit, 1.0);
    let four = filled(emit, 4.0);
    let five = filled(emit, 5.0);
    for _ in 0..srgb::ROOT_STEPS {
        let square = emit.binary(BinaryOperator::Multiply, y, y, COLOR);
        let fourth = emit.binary(BinaryOperator::Multiply, square, square, COLOR);
        let scaled = emit.binary(BinaryOperator::Multiply, four, y, COLOR);
        let ratio = emit.binary(BinaryOperator::Divide, s, fourth, COLOR);
        let sum = emit.binary(BinaryOperator::Add, scaled, ratio, COLOR);
        y = emit.binary(BinaryOperator::Divide, sum, five, COLOR);
    }
    let curve = emit.binary(BinaryOperator::Multiply, s, y, COLOR);
    let slope = filled(emit, srgb::LINEAR_SLOPE);
    let linear = emit.binary(BinaryOperator::Divide, c, slope, COLOR);
    (curve, linear)
}

/// Шаги `srgb::encode` над вектором ограниченных яркостей: кривая и прямой участок.
fn srgb_encode(emit: &mut Emit, v: ValueId) -> (ValueId, ValueId) {
    let mut y = filled(emit, 1.0);
    let two = filled(emit, 2.0);
    let three = filled(emit, 3.0);
    for _ in 0..srgb::ROOT_STEPS {
        let square = emit.binary(BinaryOperator::Multiply, y, y, COLOR);
        let scaled = emit.binary(BinaryOperator::Multiply, two, y, COLOR);
        let ratio = emit.binary(BinaryOperator::Divide, v, square, COLOR);
        let sum = emit.binary(BinaryOperator::Add, scaled, ratio, COLOR);
        y = emit.binary(BinaryOperator::Divide, sum, three, COLOR);
    }
    let square = emit.binary(BinaryOperator::Multiply, y, y, COLOR);
    let product = emit.binary(BinaryOperator::Multiply, v, square, COLOR);
    let root = vector_square_root(emit, product);
    let root = vector_square_root(emit, root);
    let scale = filled(emit, srgb::SCALE);
    let scaled = emit.binary(BinaryOperator::Multiply, scale, root, COLOR);
    let offset = filled(emit, srgb::OFFSET);
    let curve = emit.binary(BinaryOperator::Subtract, scaled, offset, COLOR);
    let slope = filled(emit, srgb::LINEAR_SLOPE);
    let linear = emit.binary(BinaryOperator::Multiply, slope, v, COLOR);
    (curve, linear)
}

/// `GpuTexture.WritePixels(texture, pixels) → boolean`: байтов ровно `4 × точек` — каждые
/// четыре становятся точкой (красный — младший байт); иначе ничего не пишется, ответ `false`.
fn build_write_pixels(texture_type: IrType) -> intermediate_representation::Function {
    let bytes_type = IrType::Array(Box::new(IrType::Integer(IntegerType {
        bits: 8,
        is_signed: false,
    })));
    let byte = IrType::Integer(IntegerType {
        bits: 8,
        is_signed: false,
    });
    let mut emit = Emit::new(
        WRITE_PIXELS,
        vec![texture_type, bytes_type],
        IrType::Boolean,
    );
    let (texture, pixels) = (emit.parameter(0), emit.parameter(1));
    emit.host_access(texture, UINT32, HostAccess::Write);
    let texels = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 3,
        },
        IrType::Array(Box::new(UINT32)),
    );
    // Точки уровня 0 (остальные уровни — после них).
    let width = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 1,
        },
        UINT32,
    );
    let height = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 2,
        },
        UINT32,
    );
    let wide_width = emit.convert(width, ConversionMode::Exact, INDEX);
    let wide_height = emit.convert(height, ConversionMode::Exact, INDEX);
    let count = emit.binary(BinaryOperator::Multiply, wide_width, wide_height, INDEX);
    let byte_count = emit.op(Operation::ArrayCount { array: pixels }, INDEX);
    let four = emit.op(Operation::Constant(Constant::Integer(4)), INDEX);
    let needed = emit.binary(BinaryOperator::Multiply, count, four, INDEX);
    let fits = emit.compare(Comparison::Equal, needed, byte_count);
    let copy = emit.builder.create_block();
    let refuse = emit.builder.create_block();
    emit.builder.branch(fits, copy, refuse, refuse);
    emit.builder.switch_to(refuse);
    let no = emit.op(
        Operation::Constant(Constant::Boolean(false)),
        IrType::Boolean,
    );
    emit.builder.terminate(Terminator::Return(Some(no)));
    emit.builder.switch_to(copy);
    let zero = emit.op(Operation::Constant(Constant::Integer(0)), INDEX);
    let one = emit.op(Operation::Constant(Constant::Integer(1)), INDEX);
    let header = emit.builder.create_block();
    let index = emit.builder.add_block_parameter(header, INDEX);
    let check = emit.builder.create_block();
    let inside = emit.builder.create_block();
    let step = emit.builder.create_block();
    let next = emit.builder.add_block_parameter(step, INDEX);
    let exit = emit.builder.create_block();
    emit.builder.jump(header, vec![zero]);
    emit.builder.switch_to(header);
    emit.builder.enter_loop(check, exit, step);
    emit.builder.switch_to(check);
    let more = emit.compare(Comparison::Less, index, count);
    emit.builder.branch(more, inside, exit, inside);
    emit.builder.switch_to(inside);
    let base = emit.binary(BinaryOperator::Multiply, index, four, INDEX);
    let mut packed = emit.integer(0);
    for lane in 0..4u32 {
        let offset = emit.op(
            Operation::Constant(Constant::Integer(i128::from(lane))),
            INDEX,
        );
        let position = emit.binary(BinaryOperator::Add, base, offset, INDEX);
        let address = emit.op(
            Operation::ArrayElementAddress {
                array: pixels,
                index: position,
            },
            IrType::pointer_to(byte.clone()),
        );
        let value = emit.op(Operation::Load { pointer: address }, byte.clone());
        let wide = emit.convert(value, ConversionMode::Exact, UINT32);
        let shift = emit.integer(8 * lane);
        let shifted = emit.binary(BinaryOperator::ShiftLeft, wide, shift, UINT32);
        packed = emit.binary(BinaryOperator::BitwiseOr, packed, shifted, UINT32);
    }
    let target = emit.op(
        Operation::ArrayElementAddress {
            array: texels,
            index,
        },
        IrType::pointer_to(UINT32),
    );
    emit.op(
        Operation::Store {
            pointer: target,
            value: packed,
        },
        IrType::Unit,
    );
    let following = emit.binary(BinaryOperator::Add, index, one, INDEX);
    emit.builder.jump(step, vec![following]);
    emit.builder.switch_to(step);
    emit.builder.jump(header, vec![next]);
    emit.builder.switch_to(exit);
    let yes = emit.op(
        Operation::Constant(Constant::Boolean(true)),
        IrType::Boolean,
    );
    emit.builder.terminate(Terminator::Return(Some(yes)));
    emit.finish()
}

/// `GpuTexture.Write(texture, x, y, color)`: цвет — четырьмя байтами (`pack`) или, у
/// `GpuTextureFloat`, как есть.
fn build_write(
    texture_type: IrType,
    pack: Option<(FunctionId, FunctionId)>,
    name: &str,
) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        name,
        vec![texture_type, UINT32, UINT32, COLOR],
        IrType::Unit,
    );
    let (texture, x, y, color) = (
        emit.parameter(0),
        emit.parameter(1),
        emit.parameter(2),
        emit.parameter(3),
    );
    let element = if pack.is_some() { UINT32 } else { COLOR };
    emit.host_access(texture, element.clone(), HostAccess::Write);
    let address = emit.texel_address(texture, x, y, element.clone());
    let packed = match pack {
        Some((pack, srgb_pack)) => emit.packed_color(texture, color, pack, srgb_pack),
        None => color,
    };
    emit.op(
        Operation::Store {
            pointer: address,
            value: packed,
        },
        IrType::Unit,
    );
    emit.builder.terminate(Terminator::Return(None));
    emit.finish()
}

/// `GpuTexture.Width(texture)` / `Height(texture)`.
fn build_size(
    texture_type: IrType,
    field: usize,
    name: &str,
) -> intermediate_representation::Function {
    let mut emit = Emit::new(name, vec![texture_type], UINT32);
    let texture = emit.parameter(0);
    let size = emit.op(
        Operation::ExtractField {
            value: texture,
            field,
        },
        UINT32,
    );
    emit.builder.terminate(Terminator::Return(Some(size)));
    emit.finish()
}

/// `GpuTexture.Sample…(texture, point) → цвет` по правилам Vulkan. Сглаженное: центр точки
/// `x` — `(x + 0.5) / ширина`, смешиваются четыре соседние точки. Ближайшая точка
/// (`nearest`): номер — `⌊u · ширина⌋`. За краем — повтор или, у `clamped`, крайняя точка.
///
/// `leveled`: чтение уровня — третий параметр (`uint32`), размеры — уровня, точки —
/// через `read(texture, level, x, y)`.
fn build_sample(
    texture_type: IrType,
    read: FunctionId,
    name: &str,
    nearest: bool,
    clamped: bool,
    leveled: bool,
) -> intermediate_representation::Function {
    let mut parameters = vec![texture_type, IrType::Vector(2)];
    if leveled {
        parameters.push(UINT32);
    }
    let mut emit = Emit::new(name, parameters, COLOR);
    let (texture, point) = (emit.parameter(0), emit.parameter(1));
    let level = leveled.then(|| emit.parameter(2));
    let read_point = |emit: &mut Emit, x: ValueId, y: ValueId| {
        let arguments = match level {
            Some(level) => vec![texture, level, x, y],
            None => vec![texture, x, y],
        };
        emit.op(
            Operation::Call {
                function: read,
                arguments,
            },
            COLOR,
        )
    };
    // По каждой оси: две соседние точки и вес второй (у ближайшей — одна точка).
    let mut axes = Vec::new();
    for (lane, field) in [(0usize, 1usize), (1, 2)] {
        let coordinate = emit.op(
            Operation::VectorLane {
                vector: point,
                lane,
            },
            IrType::Float32,
        );
        let size = emit.op(
            Operation::ExtractField {
                value: texture,
                field,
            },
            UINT32,
        );
        let size = match level {
            Some(level) => emit.level_size(size, level),
            None => size,
        };
        let size_float = emit.convert(size, ConversionMode::Nearest, IrType::Float32);
        let scaled = emit.binary(
            BinaryOperator::Multiply,
            coordinate,
            size_float,
            IrType::Float32,
        );
        let shifted = if nearest {
            scaled
        } else {
            let half = emit.float(0.5);
            emit.binary(BinaryOperator::Subtract, scaled, half, IrType::Float32)
        };
        // Конечно ли число: `t − t` — 0 у конечных, NaN у NaN и бесконечностей.
        let difference = emit.binary(BinaryOperator::Subtract, shifted, shifted, IrType::Float32);
        let zero = emit.float(0.0);
        let finite = emit.compare(Comparison::Equal, difference, zero);
        let position = emit.select(finite, shifted, zero, IrType::Float32);
        let floor = emit.math(MathFunction::Floor, vec![position]);
        let weight = emit.binary(BinaryOperator::Subtract, position, floor, IrType::Float32);
        let one_float = emit.float(1.0);
        let first = if clamped {
            edge_index(&mut emit, floor, size_float)
        } else {
            wrapped_index(&mut emit, floor, size_float)
        };
        let second = if clamped {
            let after = emit.binary(BinaryOperator::Add, floor, one_float, IrType::Float32);
            edge_index(&mut emit, after, size_float)
        } else {
            let one = emit.integer(1);
            let next = emit.binary(BinaryOperator::Add, first, one, UINT32);
            let at_edge = emit.compare(Comparison::Equal, next, size);
            let zero_index = emit.integer(0);
            emit.select(at_edge, zero_index, next, UINT32)
        };
        axes.push((first, second, weight));
    }
    if nearest {
        let color = read_point(&mut emit, axes[0].0, axes[1].0);
        emit.builder.terminate(Terminator::Return(Some(color)));
        return emit.finish();
    }
    let [(x0, x1, alpha), (y0, y1, beta)] = [axes[0], axes[1]];
    let one = emit.float(1.0);
    let one_minus_alpha = emit.binary(BinaryOperator::Subtract, one, alpha, IrType::Float32);
    let one_minus_beta = emit.binary(BinaryOperator::Subtract, one, beta, IrType::Float32);
    let corners = [
        (x0, y0, one_minus_alpha, one_minus_beta),
        (x1, y0, alpha, one_minus_beta),
        (x0, y1, one_minus_alpha, beta),
        (x1, y1, alpha, beta),
    ];
    let mut total: Option<ValueId> = None;
    for (x, y, horizontal, vertical) in corners {
        let color = read_point(&mut emit, x, y);
        let weight = emit.binary(
            BinaryOperator::Multiply,
            horizontal,
            vertical,
            IrType::Float32,
        );
        let weights = emit.op(
            Operation::MakeVector {
                lanes: vec![weight; 4],
            },
            COLOR,
        );
        let part = emit.binary(BinaryOperator::Multiply, color, weights, COLOR);
        total = Some(match total {
            None => part,
            Some(sum) => emit.binary(BinaryOperator::Add, sum, part, COLOR),
        });
    }
    let total = total.unwrap_or(one);
    emit.builder.terminate(Terminator::Return(Some(total)));
    emit.finish()
}

/// Повтор: `n − размер·⌊n / размер⌋`; за пределами 0…размер (неточность огромных чисел) — 0.
fn wrapped_index(emit: &mut Emit, floor: ValueId, size_float: ValueId) -> ValueId {
    let zero = emit.float(0.0);
    let ratio = emit.binary(BinaryOperator::Divide, floor, size_float, IrType::Float32);
    let turns = emit.math(MathFunction::Floor, vec![ratio]);
    let whole = emit.binary(BinaryOperator::Multiply, size_float, turns, IrType::Float32);
    let wrapped = emit.binary(BinaryOperator::Subtract, floor, whole, IrType::Float32);
    let not_negative = emit.compare(Comparison::GreaterOrEqual, wrapped, zero);
    let below = emit.compare(Comparison::Less, wrapped, size_float);
    let limited = emit.select(below, wrapped, zero, IrType::Float32);
    let index = emit.select(not_negative, limited, zero, IrType::Float32);
    emit.convert(index, ConversionMode::Exact, UINT32)
}

/// Край: номер ограничен от 0 до `размер − 1`.
fn edge_index(emit: &mut Emit, floor: ValueId, size_float: ValueId) -> ValueId {
    let zero = emit.float(0.0);
    let one = emit.float(1.0);
    let last = emit.binary(BinaryOperator::Subtract, size_float, one, IrType::Float32);
    let below = emit.compare(Comparison::Less, floor, zero);
    let above = emit.compare(Comparison::Greater, floor, last);
    let raised = emit.select(below, zero, floor, IrType::Float32);
    let index = emit.select(above, last, raised, IrType::Float32);
    emit.convert(index, ConversionMode::Exact, UINT32)
}

/// `GpuMip.Offset(width, height, level) → index`: сколько точек у уровней до `level`.
fn build_mip_offset() -> intermediate_representation::Function {
    let mut emit = Emit::new(
        texture_functions::MIP_OFFSET,
        vec![UINT32, UINT32, UINT32],
        INDEX,
    );
    let (width, height, level) = (emit.parameter(0), emit.parameter(1), emit.parameter(2));
    let total = emit.op(
        Operation::StackSlot { slot_type: INDEX },
        IrType::pointer_to(INDEX),
    );
    let zero = emit.index(0);
    emit.op(
        Operation::Store {
            pointer: total,
            value: zero,
        },
        IrType::Unit,
    );
    let first = emit.integer(0);
    emit.count(first, level, UINT32, |emit, step| {
        let level_width = emit.level_size(width, step);
        let level_height = emit.level_size(height, step);
        let wide_width = emit.convert(level_width, ConversionMode::Exact, INDEX);
        let wide_height = emit.convert(level_height, ConversionMode::Exact, INDEX);
        let points = emit.binary(BinaryOperator::Multiply, wide_width, wide_height, INDEX);
        let before = emit.op(Operation::Load { pointer: total }, INDEX);
        let after = emit.binary(BinaryOperator::Add, before, points, INDEX);
        emit.op(
            Operation::Store {
                pointer: total,
                value: after,
            },
            IrType::Unit,
        );
    });
    let result = emit.op(Operation::Load { pointer: total }, INDEX);
    emit.builder.terminate(Terminator::Return(Some(result)));
    emit.finish()
}

/// Адрес точки `(x, y)` уровня `level` (номера — внутри уровня, их считает эталон).
fn level_texel_address(
    emit: &mut Emit,
    texture: ValueId,
    offset_function: FunctionId,
    level: ValueId,
    (x, y): (ValueId, ValueId),
    element: IrType,
) -> ValueId {
    let width = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 1,
        },
        UINT32,
    );
    let height = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 2,
        },
        UINT32,
    );
    let offset = emit.op(
        Operation::Call {
            function: offset_function,
            arguments: vec![width, height, level],
        },
        INDEX,
    );
    let level_width = emit.level_size(width, level);
    let wide_width = emit.convert(level_width, ConversionMode::Exact, INDEX);
    let wide_x = emit.convert(x, ConversionMode::Exact, INDEX);
    let wide_y = emit.convert(y, ConversionMode::Exact, INDEX);
    let row = emit.binary(BinaryOperator::Multiply, wide_y, wide_width, INDEX);
    let inside = emit.binary(BinaryOperator::Add, row, wide_x, INDEX);
    let index = emit.binary(BinaryOperator::Add, offset, inside, INDEX);
    let texels = emit.op(
        Operation::ExtractField {
            value: texture,
            field: 3,
        },
        IrType::Array(Box::new(element.clone())),
    );
    emit.op(
        Operation::ArrayElementAddress {
            array: texels,
            index,
        },
        IrType::pointer_to(element),
    )
}

/// `GpuTexture.ReadLevel(texture, level, x, y) → цвет` (у `GpuTexture` — с раскодированием
/// sRGB, `decode`).
fn build_read_level(
    texture_type: IrType,
    offset: FunctionId,
    is_bytes: bool,
    name: &str,
) -> intermediate_representation::Function {
    let mut emit = Emit::new(name, vec![texture_type, UINT32, UINT32, UINT32], COLOR);
    let (texture, level, x, y) = (
        emit.parameter(0),
        emit.parameter(1),
        emit.parameter(2),
        emit.parameter(3),
    );
    let element = if is_bytes { UINT32 } else { COLOR };
    emit.host_access(texture, element.clone(), HostAccess::Read);
    let address = level_texel_address(&mut emit, texture, offset, level, (x, y), element.clone());
    let texel = emit.op(Operation::Load { pointer: address }, element);
    let color = if is_bytes {
        emit.texel_color(texture, texel)
    } else {
        texel
    };
    emit.builder.terminate(Terminator::Return(Some(color)));
    emit.finish()
}

/// `GpuTexture.WriteLevel(texture, level, x, y, color)` (у `GpuTexture` — кодирование sRGB и
/// четыре байта: `pack`).
fn build_write_level(
    texture_type: IrType,
    offset: FunctionId,
    pack: Option<(FunctionId, FunctionId)>,
    name: &str,
) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        name,
        vec![texture_type, UINT32, UINT32, UINT32, COLOR],
        IrType::Unit,
    );
    let (texture, level, x, y, color) = (
        emit.parameter(0),
        emit.parameter(1),
        emit.parameter(2),
        emit.parameter(3),
        emit.parameter(4),
    );
    let element = if pack.is_some() { UINT32 } else { COLOR };
    emit.host_access(texture, element.clone(), HostAccess::Write);
    let address = level_texel_address(&mut emit, texture, offset, level, (x, y), element);
    let value = match pack {
        Some((pack, srgb_pack)) => emit.packed_color(texture, color, pack, srgb_pack),
        None => color,
    };
    emit.op(
        Operation::Store {
            pointer: address,
            value,
        },
        IrType::Unit,
    );
    emit.builder.terminate(Terminator::Return(None));
    emit.finish()
}

/// `GpuTexture.Sample…Level(texture, point, level) → цвет` по правилам Vulkan: уровень
/// ограничен 0…(уровней − 1) (NaN — 0). Ближайшая точка (`nearest`) берёт ближайший уровень
/// (`⌈λ + 0,5⌉ − 1`); сглаженное — смесь двух соседних уровней `(1 − δ)·τ₁ + δ·τ₂`.
fn build_level_sample(
    texture_type: IrType,
    sample_at: FunctionId,
    name: &str,
    nearest: bool,
) -> intermediate_representation::Function {
    let mut emit = Emit::new(
        name,
        vec![texture_type, IrType::Vector(2), IrType::Float32],
        COLOR,
    );
    let (texture, point, level) = (emit.parameter(0), emit.parameter(1), emit.parameter(2));
    let float = IrType::Float32;
    let levels = emit.op(
        Operation::ExtractField {
            value: texture,
            field: LEVELS_FIELD,
        },
        UINT32,
    );
    let one_level = emit.integer(1);
    let last = emit.binary(BinaryOperator::Subtract, levels, one_level, UINT32);
    let last_float = emit.convert(last, ConversionMode::Nearest, float.clone());
    let zero = emit.float(0.0);
    let positive = emit.compare(Comparison::Greater, level, zero);
    let raised = emit.select(positive, level, zero, float.clone());
    let above = emit.compare(Comparison::Greater, raised, last_float);
    let lod = emit.select(above, last_float, raised, float.clone());
    let sample = |emit: &mut Emit, at: ValueId| {
        emit.op(
            Operation::Call {
                function: sample_at,
                arguments: vec![texture, point, at],
            },
            COLOR,
        )
    };
    if nearest {
        let half = emit.float(0.5);
        let shifted = emit.binary(BinaryOperator::Add, lod, half, float.clone());
        let ceiling = emit.math(MathFunction::Ceiling, vec![shifted]);
        let one = emit.float(1.0);
        let chosen = emit.binary(BinaryOperator::Subtract, ceiling, one, float.clone());
        let chosen = emit.convert(chosen, ConversionMode::Exact, UINT32);
        let color = sample(&mut emit, chosen);
        emit.builder.terminate(Terminator::Return(Some(color)));
        return emit.finish();
    }
    let floor = emit.math(MathFunction::Floor, vec![lod]);
    let fraction = emit.binary(BinaryOperator::Subtract, lod, floor, float.clone());
    let first = emit.convert(floor, ConversionMode::Exact, UINT32);
    let lower = sample(&mut emit, first);
    // Ровно на уровне (и на последнем) второй уровень не нужен.
    let exact = emit.compare(Comparison::Equal, fraction, zero);
    let keep = emit.builder.create_block();
    let blend = emit.builder.create_block();
    let done = emit.builder.create_block();
    let result = emit.builder.add_block_parameter(done, COLOR);
    emit.builder.branch(exact, keep, blend, done);
    emit.builder.switch_to(keep);
    emit.builder.jump(done, vec![lower]);
    emit.builder.switch_to(blend);
    let one_index = emit.integer(1);
    let second = emit.binary(BinaryOperator::Add, first, one_index, UINT32);
    let upper = sample(&mut emit, second);
    let one = emit.float(1.0);
    let rest = emit.binary(BinaryOperator::Subtract, one, fraction, float.clone());
    let rest_lanes = emit.op(
        Operation::MakeVector {
            lanes: vec![rest; 4],
        },
        COLOR,
    );
    let fraction_lanes = emit.op(
        Operation::MakeVector {
            lanes: vec![fraction; 4],
        },
        COLOR,
    );
    let lower_part = emit.binary(BinaryOperator::Multiply, lower, rest_lanes, COLOR);
    let upper_part = emit.binary(BinaryOperator::Multiply, upper, fraction_lanes, COLOR);
    let mixed = emit.binary(BinaryOperator::Add, lower_part, upper_part, COLOR);
    emit.builder.jump(done, vec![mixed]);
    emit.builder.switch_to(done);
    emit.builder.terminate(Terminator::Return(Some(result)));
    emit.finish()
}

/// `GpuTexture.BuildMipmaps(&texture)`: если места под уровни нет — новый регион на все
/// уровни (уровень 0 копируется, старый регион освобождается); затем каждый уровень —
/// взвешенное среднее точек прошлого (`axis_taps`: при чётном размере — среднее четырёх, при
/// нечётном — до девяти с весами по площади). У текстуры sRGB среднее — в линейной яркости (`ReadLevel` /
/// `WriteLevel` раскодируют и кодируют).
fn build_mipmaps(
    texture_type: IrType,
    float: bool,
    (allocation_layout, ok_index): (EnumId, usize),
    (offset_function, read, write): (FunctionId, FunctionId, FunctionId),
    name: &str,
) -> intermediate_representation::Function {
    let element = if float { COLOR } else { UINT32 };
    let mut emit = Emit::new(
        name,
        vec![IrType::pointer_to(texture_type.clone())],
        IrType::Unit,
    );
    let place = emit.parameter(0);
    let texture = emit.op(Operation::Load { pointer: place }, texture_type.clone());
    let field = |emit: &mut Emit, texture: ValueId, field: usize, value_type: IrType| {
        emit.op(
            Operation::ExtractField {
                value: texture,
                field,
            },
            value_type,
        )
    };
    let width = field(&mut emit, texture, 1, UINT32);
    let height = field(&mut emit, texture, 2, UINT32);
    let had_levels = field(&mut emit, texture, LEVELS_FIELD, UINT32);
    // Уровней: 1 + ⌊log₂ max(ширина, высота)⌋ = 32 − (нулей перед старшей единицей).
    let wider = emit.compare(Comparison::Greater, width, height);
    let larger = emit.select(wider, width, height, UINT32);
    let zeros = emit.op(
        Operation::Math {
            function: MathFunction::LeadingZeros,
            arguments: vec![larger],
        },
        UINT32,
    );
    let bits = emit.integer(32);
    let levels = emit.binary(BinaryOperator::Subtract, bits, zeros, UINT32);
    let missing = emit.compare(Comparison::NotEqual, had_levels, levels);
    let grow = emit.builder.create_block();
    let ready = emit.builder.create_block();
    emit.builder.branch(missing, grow, ready, ready);
    emit.builder.switch_to(grow);
    {
        let total = emit.op(
            Operation::Call {
                function: offset_function,
                arguments: vec![width, height, levels],
            },
            INDEX,
        );
        let point_size = emit.index(if float { 16 } else { 4 });
        let capacity = emit.binary(BinaryOperator::Multiply, total, point_size, INDEX);
        let region = emit.op(
            Operation::RegionCreate {
                capacity,
                for_gpu: true,
            },
            IrType::Region,
        );
        let initial = if float {
            let zero = emit.float(0.0);
            emit.op(
                Operation::MakeVector {
                    lanes: vec![zero; 4],
                },
                COLOR,
            )
        } else {
            emit.integer(0)
        };
        let allocated = emit.op(
            Operation::RegionAllocateArray {
                region,
                count: total,
                initial,
                result: allocation_layout,
            },
            IrType::Enum(allocation_layout),
        );
        let texels = emit.op(
            Operation::ExtractVariantField {
                value: allocated,
                variant: ok_index,
                field: 0,
            },
            IrType::Array(Box::new(element.clone())),
        );
        let old_texels = field(
            &mut emit,
            texture,
            3,
            IrType::Array(Box::new(element.clone())),
        );
        let wide_width = emit.convert(width, ConversionMode::Exact, INDEX);
        let wide_height = emit.convert(height, ConversionMode::Exact, INDEX);
        let first_level = emit.binary(BinaryOperator::Multiply, wide_width, wide_height, INDEX);
        let start = emit.index(0);
        emit.count(start, first_level, INDEX, |emit, index| {
            let from = emit.op(
                Operation::ArrayElementAddress {
                    array: old_texels,
                    index,
                },
                IrType::pointer_to(element.clone()),
            );
            let value = emit.op(Operation::Load { pointer: from }, element.clone());
            let to = emit.op(
                Operation::ArrayElementAddress {
                    array: texels,
                    index,
                },
                IrType::pointer_to(element.clone()),
            );
            emit.op(Operation::Store { pointer: to, value }, IrType::Unit);
        });
        let old_region = field(&mut emit, texture, 0, IrType::Region);
        emit.op(
            Operation::RegionRelease { region: old_region },
            IrType::Unit,
        );
        for (number, value, value_type) in [
            (0, region, IrType::Region),
            (3, texels, IrType::Array(Box::new(element.clone()))),
            (LEVELS_FIELD, levels, UINT32),
        ] {
            let pointer = emit.op(
                Operation::FieldAddress {
                    pointer: place,
                    field: number,
                },
                IrType::pointer_to(value_type),
            );
            emit.op(Operation::Store { pointer, value }, IrType::Unit);
        }
        emit.builder.jump(ready, Vec::new());
    }
    emit.builder.switch_to(ready);
    let texture = emit.op(Operation::Load { pointer: place }, texture_type);
    let first = emit.integer(1);
    emit.count(first, levels, UINT32, |emit, level| {
        let one = emit.integer(1);
        let previous = emit.binary(BinaryOperator::Subtract, level, one, UINT32);
        let level_width = emit.level_size(width, level);
        let level_height = emit.level_size(height, level);
        let previous_width = emit.level_size(width, previous);
        let previous_height = emit.level_size(height, previous);
        let last_x = emit.binary(BinaryOperator::Subtract, previous_width, one, UINT32);
        let last_y = emit.binary(BinaryOperator::Subtract, previous_height, one, UINT32);
        let zero = emit.integer(0);
        emit.count(zero, level_height, UINT32, |emit, y| {
            let zero = emit.integer(0);
            emit.count(zero, level_width, UINT32, |emit, x| {
                let rows = axis_taps(emit, y, previous_height, last_y);
                let columns = axis_taps(emit, x, previous_width, last_x);
                let mut average = None;
                for (row, row_weight) in rows {
                    let mut line = None;
                    for &(column, column_weight) in &columns {
                        let color = emit.op(
                            Operation::Call {
                                function: read,
                                arguments: vec![texture, previous, column, row],
                            },
                            COLOR,
                        );
                        let part = weighted(emit, color, column_weight);
                        line = Some(match line {
                            None => part,
                            Some(sum) => emit.binary(BinaryOperator::Add, sum, part, COLOR),
                        });
                    }
                    let line = line.expect("three columns");
                    let part = weighted(emit, line, row_weight);
                    average = Some(match average {
                        None => part,
                        Some(sum) => emit.binary(BinaryOperator::Add, sum, part, COLOR),
                    });
                }
                let average = average.expect("three rows");
                emit.op(
                    Operation::Call {
                        function: write,
                        arguments: vec![texture, level, x, y, average],
                    },
                    IrType::Unit,
                );
            });
        });
    });
    emit.builder.terminate(Terminator::Return(None));
    emit.finish()
}

/// Три точки прошлого уровня по одной оси для точки `place` нового и их веса. Чётный размер:
/// `2·place` и `2·place + 1` пополам (третья — с весом 0). Нечётный `2n + 1`: точки
/// `2·place`…`2·place + 2` с весами `(n − place, n, place + 1) / (2n + 1)` — каждая точка
/// прошлого уровня входит целиком, крайние не теряются, яркость сохраняется. Номера — не
/// дальше `last`.
fn axis_taps(
    emit: &mut Emit,
    place: ValueId,
    previous_size: ValueId,
    last: ValueId,
) -> Vec<(ValueId, ValueId)> {
    let float = IrType::Float32;
    let one = emit.integer(1);
    let two = emit.integer(2);
    let half_size = emit.binary(BinaryOperator::Divide, previous_size, two, UINT32);
    let doubled = emit.binary(BinaryOperator::Multiply, half_size, two, UINT32);
    let odd = emit.compare(Comparison::NotEqual, doubled, previous_size);
    let span = emit.binary(BinaryOperator::Add, doubled, one, UINT32);
    let span = emit.convert(span, ConversionMode::Nearest, float.clone());
    let after = emit.binary(BinaryOperator::Add, place, one, UINT32);
    let before = emit.binary(BinaryOperator::Subtract, half_size, place, UINT32);
    let half = emit.float(0.5);
    let nothing = emit.float(0.0);
    let mut taps = Vec::new();
    for (shift, odd_share, even_weight) in
        [(0, before, half), (1, half_size, half), (2, after, nothing)]
    {
        let base = emit.binary(BinaryOperator::Multiply, place, two, UINT32);
        let offset = emit.integer(shift);
        let wanted = emit.binary(BinaryOperator::Add, base, offset, UINT32);
        let beyond = emit.compare(Comparison::Greater, wanted, last);
        let at = emit.select(beyond, last, wanted, UINT32);
        let share = emit.convert(odd_share, ConversionMode::Nearest, float.clone());
        let odd_weight = emit.binary(BinaryOperator::Divide, share, span, float.clone());
        let weight = emit.select(odd, odd_weight, even_weight, float.clone());
        taps.push((at, weight));
    }
    taps
}

/// Цвет, умноженный на вес (во всех четырёх числах).
fn weighted(emit: &mut Emit, color: ValueId, weight: ValueId) -> ValueId {
    let lanes = emit.op(
        Operation::MakeVector {
            lanes: vec![weight; 4],
        },
        COLOR,
    );
    emit.binary(BinaryOperator::Multiply, color, lanes, COLOR)
}

/// `GpuMip.Lod(width, height, across, down) → λ`: растяжения `ρ = |d(точка)·размер|` по `x`
/// и `y`, `λ = log₂ max(ρx, ρy)`. Логарифм — из степени двойки числа и ряда
/// `log₂ m = 2/ln 2 · (t + t³/3 + t⁵/5 + t⁷/7 + t⁹/9)`, `t = (m − 1)/(m + 1)`, `m` в
/// `[√½, √2)`: ошибка меньше 10⁻⁶. Нулевое или NaN растяжение — λ = −1000 (уровень 0).
fn build_mip_lod() -> intermediate_representation::Function {
    let float = IrType::Float32;
    let mut emit = Emit::new(
        texture_functions::MIP_LOD,
        vec![UINT32, UINT32, IrType::Vector(2), IrType::Vector(2)],
        float.clone(),
    );
    let (width, height) = (emit.parameter(0), emit.parameter(1));
    let width = emit.convert(width, ConversionMode::Nearest, float.clone());
    let height = emit.convert(height, ConversionMode::Nearest, float.clone());
    let mut stretches = Vec::new();
    for change in [emit.parameter(2), emit.parameter(3)] {
        let mut squares = Vec::new();
        for (lane, size) in [(0, width), (1, height)] {
            let part = emit.op(
                Operation::VectorLane {
                    vector: change,
                    lane,
                },
                float.clone(),
            );
            let scaled = emit.binary(BinaryOperator::Multiply, part, size, float.clone());
            squares.push(emit.binary(BinaryOperator::Multiply, scaled, scaled, float.clone()));
        }
        let sum = emit.binary(BinaryOperator::Add, squares[0], squares[1], float.clone());
        stretches.push(emit.math(MathFunction::SquareRoot, vec![sum]));
    }
    let wider = emit.compare(Comparison::Greater, stretches[0], stretches[1]);
    let stretch = emit.select(wider, stretches[0], stretches[1], float.clone());
    // Степень двойки и мантисса `m` в [1, 2); при m ≥ √2 — m/2 и степень + 1.
    let bits = emit.convert(stretch, ConversionMode::Bits, UINT32);
    let shift = emit.integer(23);
    let shifted = emit.binary(BinaryOperator::ShiftRight, bits, shift, UINT32);
    let mask = emit.integer(255);
    let biased = emit.binary(BinaryOperator::BitwiseAnd, shifted, mask, UINT32);
    let exponent = emit.convert(biased, ConversionMode::Nearest, float.clone());
    let bias = emit.float(127.0);
    let exponent = emit.binary(BinaryOperator::Subtract, exponent, bias, float.clone());
    let fraction_mask = emit.integer(0x007F_FFFF);
    let fraction = emit.binary(BinaryOperator::BitwiseAnd, bits, fraction_mask, UINT32);
    let one_bits = emit.integer(0x3F80_0000);
    let mantissa_bits = emit.binary(BinaryOperator::BitwiseOr, fraction, one_bits, UINT32);
    let mantissa = emit.convert(mantissa_bits, ConversionMode::Bits, float.clone());
    let root_two = emit.float(std::f32::consts::SQRT_2);
    let large = emit.compare(Comparison::GreaterOrEqual, mantissa, root_two);
    let half = emit.float(0.5);
    let halved = emit.binary(BinaryOperator::Multiply, mantissa, half, float.clone());
    let mantissa = emit.select(large, halved, mantissa, float.clone());
    let one = emit.float(1.0);
    let raised = emit.binary(BinaryOperator::Add, exponent, one, float.clone());
    let exponent = emit.select(large, raised, exponent, float.clone());
    let below = emit.binary(BinaryOperator::Subtract, mantissa, one, float.clone());
    let above = emit.binary(BinaryOperator::Add, mantissa, one, float.clone());
    let t = emit.binary(BinaryOperator::Divide, below, above, float.clone());
    let t2 = emit.binary(BinaryOperator::Multiply, t, t, float.clone());
    // 1/3 + t²(1/5 + t²(1/7 + t²/9)) — по схеме Горнера.
    let mut series = emit.float(1.0 / 9.0);
    for coefficient in [1.0f32 / 7.0, 1.0 / 5.0, 1.0 / 3.0, 1.0] {
        let product = emit.binary(BinaryOperator::Multiply, series, t2, float.clone());
        let term = emit.float(coefficient);
        series = emit.binary(BinaryOperator::Add, product, term, float.clone());
    }
    let scaled = emit.binary(BinaryOperator::Multiply, t, series, float.clone());
    let factor = emit.float(2.0 / std::f32::consts::LN_2);
    let logarithm = emit.binary(BinaryOperator::Multiply, scaled, factor, float.clone());
    let lod = emit.binary(BinaryOperator::Add, exponent, logarithm, float.clone());
    let tiny = emit.float(1.0e-30);
    let measurable = emit.compare(Comparison::Greater, stretch, tiny);
    let floor = emit.float(-1000.0);
    let lod = emit.select(measurable, lod, floor, float);
    emit.builder.terminate(Terminator::Return(Some(lod)));
    emit.finish()
}
