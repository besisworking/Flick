//! Рисование `Gpu.Draw` (`gpu-v1.md`, «Рисование») на процессоре: эталонный растеризатор
//! по правилам Vulkan.
//!
//! На каждую пару шейдеров — две функции IR:
//! - `draw.<вершинный>.<пиксельный>(вершины, цель, значения…)`: по треугольнику (три
//!   вершины подряд) вершинный шейдер, затем отсечение по плоскости камеры (`z ≥ 0` в
//!   пространстве отсечения): от треугольника остаётся ничего, треугольник или
//!   четырёхугольник (два треугольника); значения новых вершин смешиваются вдоль рёбер;
//! - `…triangle(цель, значения пиксельного…, первая вершина, три вершины)`: переход к экрану
//!   и обход точек рамки: центр внутри — значения смешиваются с поправкой на перспективу,
//!   пиксельный шейдер даёт цвет, цвет пишется в текстуру.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, ConversionMode, FunctionBuilder,
    FunctionId, IntegerType, IrType, MathFunction, Operation, Terminator, ValueId,
    texture_functions,
};
use name_resolution::{Location, SymbolId};
use syntax_tree::{Argument, Blending, Expression, Faces};
use type_checking::{Primitive, Type};

use crate::lowerer::{
    FunctionState, Lowerer, LoweringResult, Substitution, passed_type, unsupported,
};

const UINT32: IrType = IrType::Integer(IntegerType {
    bits: 32,
    is_signed: false,
});
const INDEX: IrType = IrType::Integer(IntegerType::INDEX);
const FLOAT: IrType = IrType::Float32;

/// Вершины рисунка: массив, вершинный шейдер и его значения.
#[derive(Clone)]
struct VertexContext {
    vertex_function: FunctionId,
    items: ValueId,
    /// Данные текущей копии (`Gpu.DrawInstances`): второй аргумент вершинного шейдера.
    instance: Option<ValueId>,
    /// Номера вершин (`Gpu.DrawIndexed…`): элементы массива номеров.
    indices: Option<ValueId>,
    vertex_values: Vec<ValueId>,
    input_type: IrType,
    varying: intermediate_representation::StructId,
    /// Функция одного треугольника и что ей передаётся кроме вершин.
    triangle_function: FunctionId,
    texture: ValueId,
    /// Буфер глубины (`Gpu.DrawWithDepth`).
    depth: Option<ValueId>,
    fragment_values: Vec<ValueId>,
}

/// Что нужно для точек одного треугольника: пиксельный шейдер, его значения, цель.
struct DrawContext {
    fragment_function: FunctionId,
    texture: ValueId,
    depth: Option<ValueId>,
    fragment_values: Vec<ValueId>,
    width: ValueId,
    height: ValueId,
    varying: intermediate_representation::StructId,
    /// Выход первой вершины треугольника: целые поля берутся у неё.
    provoking: ValueId,
    /// Настройки пиксельного шейдера: смешивание и стороны.
    blending: Blending,
    faces: Faces,
    /// Цель — `GpuTextureFloat`: цвет пишется без обрезки до 0…1.
    float_target: bool,
}

/// Вершина треугольника на экране: точка, глубина, `1 / w` и выход вершинного шейдера.
#[derive(Clone, Copy)]
struct ScreenVertex {
    x: ValueId,
    y: ValueId,
    depth: ValueId,
    inverse_w: ValueId,
    output: ValueId,
}

impl Lowerer<'_> {
    /// `Gpu.Draw(Place, Shade, вершины, цель, значения…)`.
    pub(crate) fn lower_gpu_draw(
        &mut self,
        state: &mut FunctionState,
        arguments: &[Argument],
        expression: &Expression,
        result_type: IrType,
        kind: type_checking::DrawKind,
    ) -> LoweringResult<ValueId> {
        let (with_depth, indexed) = (kind.with_depth, kind.indexed);
        let location = Location {
            file: state.file,
            span: expression.span,
        };
        let Some(&(vertex, fragment)) = self.typed.gpu_draws.get(&location) else {
            return unsupported(expression.span, "`Gpu.Draw` with unknown shaders");
        };
        let (Some(vertex_signature), Some(fragment_signature)) = (
            self.typed.functions.get(&vertex).cloned(),
            self.typed.functions.get(&fragment).cloned(),
        ) else {
            return unsupported(expression.span, "`Gpu.Draw` with unknown shaders");
        };
        let instanced = self.is_instanced(vertex);
        let target_argument = arguments.get(3 + usize::from(instanced) + usize::from(indexed));
        let float_target = target_argument.is_some_and(|target| {
            matches!(
                self.expression_type(state, &target.value),
                Type::Named { symbol, .. } if Some(symbol) == self.gpu_float_texture_symbol
            )
        });
        let draw = self.draw_function(
            vertex,
            fragment,
            (with_depth, float_target, indexed),
            expression.span,
        )?;
        let rest = arguments.get(2..).unwrap_or_default();
        let (vertices, instances, rest) = match rest {
            [vertices, instances, rest @ ..] if instanced => (vertices, Some(instances), rest),
            [vertices, rest @ ..] => (vertices, None, rest),
            [] => return unsupported(expression.span, "`Gpu.Draw` without vertices"),
        };
        let (indices, rest) = match rest {
            [indices, rest @ ..] if indexed => (Some(indices), rest),
            _ => (None, rest),
        };
        let [target, values @ ..] = rest else {
            return unsupported(expression.span, "`Gpu.Draw` without a target");
        };
        let (depth, values) = match values {
            [depth, values @ ..] if with_depth => (Some(depth), values),
            _ => (None, values),
        };
        let mut call_arguments = vec![self.lower_expression(state, &vertices.value)?];
        if let Some(instances) = instances {
            call_arguments.push(self.lower_expression(state, &instances.value)?);
        }
        if let Some(indices) = indices {
            call_arguments.push(self.lower_expression(state, &indices.value)?);
        }
        let place = self.lower_place(state, &target.value)?;
        let layout = self.any_texture_layout(float_target);
        call_arguments.push(self.append(
            state,
            Operation::Load { pointer: place },
            IrType::Struct(layout),
        ));
        if let Some(depth) = depth {
            let place = self.lower_place(state, &depth.value)?;
            let layout = self.gpu_depth_layout();
            call_arguments.push(self.append(
                state,
                Operation::Load { pointer: place },
                IrType::Struct(layout),
            ));
        }
        let parameters = vertex_signature
            .parameters
            .iter()
            .skip(1 + usize::from(instanced))
            .chain(fragment_signature.parameters.iter().skip(1));
        for (argument, parameter) in values.iter().zip(parameters) {
            call_arguments.push(self.lower_argument(state, &argument.value, parameter.passing)?);
        }
        // Сначала — видеокарта, если программа к ней подключена; иначе (и в интерпретаторе)
        // рисует эталонный растеризатор на процессоре.
        let vertex_function = self.request_function(vertex, &Substitution::new());
        let fragment_function = self.request_function(fragment, &Substitution::new());
        let done = self.append(
            state,
            Operation::GpuDraw {
                vertex: vertex_function,
                fragment: fragment_function,
                has_depth: with_depth,
                float_target,
                indexed,
                arguments: call_arguments.clone(),
            },
            IrType::Boolean,
        );
        let on_processor = state.builder.create_block();
        let after = state.builder.create_block();
        state.builder.branch(done, after, on_processor, after);
        state.builder.switch_to(on_processor);
        self.append(
            state,
            Operation::Call {
                function: draw,
                arguments: call_arguments,
            },
            IrType::Unit,
        );
        state.builder.jump(after, Vec::new());
        state.builder.switch_to(after);
        let IrType::Enum(result_layout) = result_type else {
            return unsupported(expression.span, "`Gpu.Draw` without a `Result`");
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

    /// Вершинный шейдер с данными копий (`vertex(instance: …)`).
    pub(crate) fn is_instanced(&self, vertex: SymbolId) -> bool {
        self.functions
            .get(&vertex)
            .and_then(|(_, declaration)| declaration.shader.as_ref())
            .is_some_and(|shader| shader.instance.is_some())
    }

    /// Функция рисования пары шейдеров (одна на пару). У вершинного шейдера с данными копий
    /// второй параметр функции — массив копий: треугольники рисуются для каждой копии.
    fn draw_function(
        &mut self,
        vertex: SymbolId,
        fragment: SymbolId,
        (with_depth, float_target, indexed): (bool, bool, bool),
        span: source_files::Span,
    ) -> LoweringResult<FunctionId> {
        if let Some(&id) =
            self.draw_functions
                .get(&(vertex, fragment, with_depth, float_target, indexed))
        {
            return Ok(id);
        }
        let (Some(vertex_signature), Some(fragment_signature)) = (
            self.typed.functions.get(&vertex).cloned(),
            self.typed.functions.get(&fragment).cloned(),
        ) else {
            return unsupported(span, "`Gpu.Draw` with unknown shaders");
        };
        let Some(&(file, _)) = self.functions.get(&vertex) else {
            return unsupported(span, "`Gpu.Draw` with an unknown vertex shader");
        };
        let (Some(gpu_array), Some(input)) =
            (self.gpu_array_symbol, vertex_signature.parameters.first())
        else {
            return unsupported(span, "`Gpu.Draw` without `GpuArray`");
        };
        let vertex_function = self.request_function(vertex, &Substitution::new());
        let fragment_function = self.request_function(fragment, &Substitution::new());
        let input_type = self.lower_type(&input.field_type, span)?;
        let IrType::Struct(varying) = self.lower_type(&vertex_signature.return_type, span)? else {
            return unsupported(span, "a vertex shader that does not return a struct");
        };
        let vertices_type = self.lower_type(
            &Type::Named {
                symbol: gpu_array,
                arguments: vec![input.field_type.clone()],
            },
            span,
        )?;
        let instanced = self.is_instanced(vertex);
        let mut parameter_types = vec![vertices_type];
        if instanced {
            let Some(unit) = vertex_signature.parameters.get(1) else {
                return unsupported(span, "a vertex shader without the data of a copy");
            };
            parameter_types.push(self.lower_type(
                &Type::Named {
                    symbol: gpu_array,
                    arguments: vec![unit.field_type.clone()],
                },
                span,
            )?);
        }
        let indices_index = parameter_types.len();
        if indexed {
            parameter_types.push(self.lower_type(
                &Type::Named {
                    symbol: gpu_array,
                    arguments: vec![Type::Primitive(Primitive::UInt32)],
                },
                span,
            )?);
        }
        let texture_index = parameter_types.len();
        parameter_types.push(IrType::Struct(self.any_texture_layout(float_target)));
        if with_depth {
            parameter_types.push(IrType::Struct(self.gpu_depth_layout()));
        }
        // Значения шейдеров — после цели (и буфера глубины).
        let first_value = parameter_types.len();
        let vertex_count = vertex_signature.parameters.len() - 1 - usize::from(instanced);
        for parameter in vertex_signature
            .parameters
            .iter()
            .skip(1 + usize::from(instanced))
            .chain(fragment_signature.parameters.iter().skip(1))
        {
            let lowered = self.lower_type(&parameter.field_type, span)?;
            parameter_types.push(passed_type(parameter.passing, lowered));
        }
        let name = format!(
            "draw{}{}{}.{}.{}",
            if with_depth { ".depth" } else { "" },
            if float_target { ".float" } else { "" },
            if indexed { ".indexed" } else { "" },
            self.program.symbol(vertex).name,
            self.program.symbol(fragment).name
        );
        let id = FunctionId(self.module.functions.len());
        self.module
            .functions
            .push(intermediate_representation::Function {
                name: name.clone(),
                parameters: Vec::new(),
                return_type: IrType::Unit,
                blocks: Vec::new(),
                value_types: Vec::new(),
                constructs: Vec::new(),
            });
        self.draw_functions
            .insert((vertex, fragment, with_depth, float_target, indexed), id);

        let fragment_types = parameter_types[first_value + vertex_count..].to_vec();
        let settings = self
            .functions
            .get(&fragment)
            .and_then(|(_, declaration)| declaration.shader.clone())
            .map_or((Blending::default(), Faces::default()), |shader| {
                (shader.blending, shader.faces)
            });
        let triangle_function = self.triangle_function(
            &name,
            file,
            fragment_function,
            &fragment_types,
            (varying, (with_depth, float_target), settings),
            span,
        )?;
        let builder = FunctionBuilder::new(name, parameter_types, IrType::Unit);
        let parameters = builder.parameters().to_vec();
        let mut state = FunctionState::new(builder, file, Type::Primitive(Primitive::Void));
        let items = self.gpu_items(&mut state, parameters[0]);
        let indices = indexed.then(|| self.gpu_items(&mut state, parameters[indices_index]));
        let context = VertexContext {
            vertex_function,
            items,
            instance: None,
            indices,
            vertex_values: parameters[first_value..first_value + vertex_count].to_vec(),
            input_type,
            varying,
            triangle_function,
            texture: parameters[texture_index],
            depth: with_depth.then(|| parameters[texture_index + 1]),
            fragment_values: parameters[first_value + vertex_count..].to_vec(),
        };
        // Треугольников — по три вершины (по три номера; лишние в конце не рисуются).
        let count = self.append(
            &mut state,
            Operation::ArrayCount {
                array: indices.unwrap_or(items),
            },
            INDEX,
        );
        let three = self.constant(&mut state, Constant::Integer(3), INDEX);
        let whole = self.append(
            &mut state,
            checked(BinaryOperator::Divide, count, three),
            INDEX,
        );
        let triangles = self.append(
            &mut state,
            Operation::Convert {
                value: whole,
                mode: ConversionMode::Wrapping,
            },
            UINT32,
        );
        if instanced {
            // Копии по порядку: каждая рисует все треугольники со своими данными.
            let units = self.gpu_items(&mut state, parameters[1]);
            let IrType::Array(unit_type) = state.builder.value_type(units).clone() else {
                return unsupported(span, "copies that are not an array");
            };
            let unit_type = *unit_type;
            let count = self.append(&mut state, Operation::ArrayCount { array: units }, INDEX);
            let copies = self.append(
                &mut state,
                Operation::Convert {
                    value: count,
                    mode: ConversionMode::Wrapping,
                },
                UINT32,
            );
            self.counted_loop(&mut state, copies, span, &mut |lowerer, state, copy| {
                let index = lowerer.append(
                    state,
                    Operation::Convert {
                        value: copy,
                        mode: ConversionMode::Exact,
                    },
                    INDEX,
                );
                let pointer = lowerer.append(
                    state,
                    Operation::ArrayElementAddress {
                        array: units,
                        index,
                    },
                    IrType::pointer_to(unit_type.clone()),
                );
                let unit = lowerer.append(state, Operation::Load { pointer }, unit_type.clone());
                let mut with_unit = context.clone();
                with_unit.instance = Some(unit);
                lowerer.counted_loop(state, triangles, span, &mut |lowerer, state, triangle| {
                    lowerer.draw_triangle(state, &with_unit, triangle)
                })
            })?;
        } else {
            self.counted_loop(
                &mut state,
                triangles,
                span,
                &mut |lowerer, state, triangle| lowerer.draw_triangle(state, &context, triangle),
            )?;
        }
        state.builder.terminate(Terminator::Return(None));
        self.module.functions[id.0] = state.builder.finish();
        Ok(id)
    }

    fn texture_size(
        &mut self,
        state: &mut FunctionState,
        texture: ValueId,
        helper: &'static str,
    ) -> ValueId {
        let function = self.texture_function(helper);
        self.append(
            state,
            Operation::Call {
                function,
                arguments: vec![texture],
            },
            UINT32,
        )
    }

    /// Треугольник номер `triangle`: вершинный шейдер для трёх вершин, отсечение.
    fn draw_triangle(
        &mut self,
        state: &mut FunctionState,
        context: &VertexContext,
        triangle: ValueId,
    ) -> LoweringResult<()> {
        let wide = self.append(
            state,
            Operation::Convert {
                value: triangle,
                mode: ConversionMode::Exact,
            },
            INDEX,
        );
        let three = self.constant(state, Constant::Integer(3), INDEX);
        let first = self.append(state, checked(BinaryOperator::Multiply, wide, three), INDEX);
        let position_field = self.module.structs[context.varying.0]
            .fields
            .iter()
            .position(|(name, _)| name == "position")
            .unwrap_or(0);
        let mut outputs = Vec::new();
        let mut positions = Vec::new();
        for corner in 0..3 {
            let offset = self.constant(state, Constant::Integer(corner), INDEX);
            let mut index = self.append(state, checked(BinaryOperator::Add, first, offset), INDEX);
            // По номерам: номер вершины — из массива номеров (за концом вершин — остановка).
            if let Some(indices) = context.indices {
                let pointer = self.append(
                    state,
                    Operation::ArrayElementAddress {
                        array: indices,
                        index,
                    },
                    IrType::pointer_to(UINT32),
                );
                let number = self.append(state, Operation::Load { pointer }, UINT32);
                index = self.append(
                    state,
                    Operation::Convert {
                        value: number,
                        mode: ConversionMode::Exact,
                    },
                    INDEX,
                );
            }
            let pointer = self.append(
                state,
                Operation::ArrayElementAddress {
                    array: context.items,
                    index,
                },
                IrType::pointer_to(context.input_type.clone()),
            );
            let input = self.append(
                state,
                Operation::Load { pointer },
                context.input_type.clone(),
            );
            let mut arguments = vec![input];
            arguments.extend(context.instance);
            arguments.extend(&context.vertex_values);
            let output = self.append(
                state,
                Operation::Call {
                    function: context.vertex_function,
                    arguments,
                },
                IrType::Struct(context.varying),
            );
            let position = self.append(
                state,
                Operation::ExtractField {
                    value: output,
                    field: position_field,
                },
                IrType::Vector(4),
            );
            outputs.push(output);
            positions.push(position);
        }
        // Отсечение по плоскости камеры: внутри — `z ≥ 0` (NaN — снаружи). Номер случая:
        // по биту на вершину.
        let zero = self.float(state, 0.0);
        let mut case = self.constant(state, Constant::Integer(0), UINT32);
        let mut distances = Vec::new();
        for (corner, position) in positions.iter().enumerate() {
            let distance = self.lane(state, *position, 2);
            distances.push(distance);
            let inside = self.compare(state, Comparison::GreaterOrEqual, distance, zero);
            let bit = self.constant(state, Constant::Integer(1 << corner), UINT32);
            let none = self.constant(state, Constant::Integer(0), UINT32);
            let part = self.select(state, inside, bit, none, UINT32);
            case = self.arithmetic(state, BinaryOperator::BitwiseOr, case, part, UINT32);
        }
        let provoking = outputs[0];
        for number in 1..8u32 {
            let value = self.constant(state, Constant::Integer(i128::from(number)), UINT32);
            let matches = self.compare(state, Comparison::Equal, case, value);
            self.only_if(state, matches, &mut |lowerer, state| {
                let inside: Vec<usize> = (0..3)
                    .filter(|corner| number & (1 << corner) != 0)
                    .collect();
                match inside.len() {
                    3 => lowerer.call_triangle(
                        state,
                        context,
                        provoking,
                        [outputs[0], outputs[1], outputs[2]],
                    ),
                    // Одна вершина снаружи: четырёхугольник — два треугольника (обход тот же).
                    2 => {
                        let outside = (0..3).find(|corner| !inside.contains(corner)).unwrap_or(0);
                        let (a, b, c) = ((outside + 1) % 3, (outside + 2) % 3, outside);
                        let on_bc = lowerer.clip_point(
                            state,
                            context,
                            (outputs[b], distances[b]),
                            (outputs[c], distances[c]),
                        );
                        let on_ca = lowerer.clip_point(
                            state,
                            context,
                            (outputs[a], distances[a]),
                            (outputs[c], distances[c]),
                        );
                        lowerer.call_triangle(
                            state,
                            context,
                            provoking,
                            [outputs[a], outputs[b], on_bc],
                        );
                        lowerer.call_triangle(
                            state,
                            context,
                            provoking,
                            [outputs[a], on_bc, on_ca],
                        );
                    }
                    // Одна вершина внутри: треугольник поменьше.
                    _ => {
                        let a = inside[0];
                        let (b, c) = ((a + 1) % 3, (a + 2) % 3);
                        let on_ab = lowerer.clip_point(
                            state,
                            context,
                            (outputs[a], distances[a]),
                            (outputs[b], distances[b]),
                        );
                        let on_ac = lowerer.clip_point(
                            state,
                            context,
                            (outputs[a], distances[a]),
                            (outputs[c], distances[c]),
                        );
                        lowerer.call_triangle(
                            state,
                            context,
                            provoking,
                            [outputs[a], on_ab, on_ac],
                        );
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Точка ребра от вершины внутри к вершине снаружи, где `z = 0`: все значения вершины
    /// смешиваются в той же доле (целые — от вершины внутри).
    fn clip_point(
        &mut self,
        state: &mut FunctionState,
        context: &VertexContext,
        (inside, inside_distance): (ValueId, ValueId),
        (outside, outside_distance): (ValueId, ValueId),
    ) -> ValueId {
        let gap = self.arithmetic(
            state,
            BinaryOperator::Subtract,
            inside_distance,
            outside_distance,
            FLOAT,
        );
        let share = self.arithmetic(state, BinaryOperator::Divide, inside_distance, gap, FLOAT);
        let fields = self.module.structs[context.varying.0].fields.clone();
        let mut values = Vec::new();
        for (index, (_, field_type)) in fields.iter().enumerate() {
            let from = self.append(
                state,
                Operation::ExtractField {
                    value: inside,
                    field: index,
                },
                field_type.clone(),
            );
            let value = match field_type {
                IrType::Float32 | IrType::Vector(_) => {
                    let to = self.append(
                        state,
                        Operation::ExtractField {
                            value: outside,
                            field: index,
                        },
                        field_type.clone(),
                    );
                    let difference = self.arithmetic(
                        state,
                        BinaryOperator::Subtract,
                        to,
                        from,
                        field_type.clone(),
                    );
                    let share = self.splat(state, share, field_type);
                    let step = self.arithmetic(
                        state,
                        BinaryOperator::Multiply,
                        difference,
                        share,
                        field_type.clone(),
                    );
                    self.arithmetic(state, BinaryOperator::Add, from, step, field_type.clone())
                }
                _ => from,
            };
            values.push(value);
        }
        self.append(
            state,
            Operation::MakeStruct {
                layout: context.varying,
                fields: values,
            },
            IrType::Struct(context.varying),
        )
    }

    fn call_triangle(
        &mut self,
        state: &mut FunctionState,
        context: &VertexContext,
        provoking: ValueId,
        corners: [ValueId; 3],
    ) {
        let mut arguments = vec![context.texture];
        arguments.extend(context.depth);
        arguments.extend(&context.fragment_values);
        arguments.push(provoking);
        arguments.extend(corners);
        self.append(
            state,
            Operation::Call {
                function: context.triangle_function,
                arguments,
            },
            IrType::Unit,
        );
    }

    /// Функция одного треугольника (после отсечения): экран и точки.
    fn triangle_function(
        &mut self,
        draw_name: &str,
        file: source_files::FileId,
        fragment_function: FunctionId,
        fragment_types: &[IrType],
        (varying, (with_depth, float_target), (blending, faces)): (
            intermediate_representation::StructId,
            (bool, bool),
            (Blending, Faces),
        ),
        span: source_files::Span,
    ) -> LoweringResult<FunctionId> {
        let name = format!("{draw_name}.triangle");
        let texture_type = IrType::Struct(self.any_texture_layout(float_target));
        let mut parameter_types = vec![texture_type];
        if with_depth {
            parameter_types.push(IrType::Struct(self.gpu_depth_layout()));
        }
        let first_value = parameter_types.len();
        parameter_types.extend(fragment_types.iter().cloned());
        for _ in 0..4 {
            parameter_types.push(IrType::Struct(varying));
        }
        let builder = FunctionBuilder::new(name, parameter_types, IrType::Unit);
        let parameters = builder.parameters().to_vec();
        let mut state = FunctionState::new(builder, file, Type::Primitive(Primitive::Void));
        let texture = parameters[0];
        let fragment_count = fragment_types.len();
        let (width_function, height_function) = if float_target {
            (
                texture_functions::FLOAT_WIDTH,
                texture_functions::FLOAT_HEIGHT,
            )
        } else {
            (texture_functions::WIDTH, texture_functions::HEIGHT)
        };
        let width = self.texture_size(&mut state, texture, width_function);
        let height = self.texture_size(&mut state, texture, height_function);
        let context = DrawContext {
            fragment_function,
            texture,
            depth: with_depth.then(|| parameters[1]),
            fragment_values: parameters[first_value..first_value + fragment_count].to_vec(),
            width,
            height,
            varying,
            provoking: parameters[first_value + fragment_count],
            blending,
            faces,
            float_target,
        };
        let outputs = &parameters[first_value + fragment_count + 1..];
        let position_field = self.module.structs[varying.0]
            .fields
            .iter()
            .position(|(name, _)| name == "position")
            .unwrap_or(0);
        let mut positions = Vec::new();
        for output in outputs {
            positions.push(self.append(
                &mut state,
                Operation::ExtractField {
                    value: *output,
                    field: position_field,
                },
                IrType::Vector(4),
            ));
        }
        // После отсечения `w > 0` у обычной проекции всегда; иначе треугольник не рисуется.
        let ws: Vec<ValueId> = positions
            .iter()
            .map(|position| self.lane(&mut state, *position, 3))
            .collect();
        let smaller = self.math(&mut state, MathFunction::Minimum, vec![ws[0], ws[1]]);
        let smallest = self.math(&mut state, MathFunction::Minimum, vec![smaller, ws[2]]);
        let zero = self.float(&mut state, 0.0);
        let in_front = self.compare(&mut state, Comparison::Greater, smallest, zero);
        self.only_if(&mut state, in_front, &mut |lowerer, state| {
            let mut corners = Vec::new();
            for corner in 0..3 {
                corners.push(lowerer.screen_vertex(
                    state,
                    &context,
                    positions[corner],
                    ws[corner],
                    outputs[corner],
                ));
            }
            lowerer.rasterize(state, &context, [corners[0], corners[1], corners[2]], span)
        })?;
        state.builder.terminate(Terminator::Return(None));
        let id = FunctionId(self.module.functions.len());
        self.module.functions.push(state.builder.finish());
        Ok(id)
    }

    /// Пространство отсечения → экран: `x`, `y` в точках картинки (`−1` по `y` — верх),
    /// глубина `z / w`.
    fn screen_vertex(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        position: ValueId,
        w: ValueId,
        output: ValueId,
    ) -> ScreenVertex {
        let one = self.float(state, 1.0);
        let half = self.float(state, 0.5);
        let inverse_w = self.arithmetic(state, BinaryOperator::Divide, one, w, FLOAT);
        let mut screen = Vec::new();
        for (lane, size) in [(0, context.width), (1, context.height)] {
            let value = self.lane(state, position, lane);
            let normalized =
                self.arithmetic(state, BinaryOperator::Multiply, value, inverse_w, FLOAT);
            let shifted = self.arithmetic(state, BinaryOperator::Add, normalized, one, FLOAT);
            let size = self.as_float(state, size);
            let scale = self.arithmetic(state, BinaryOperator::Multiply, size, half, FLOAT);
            screen.push(self.arithmetic(state, BinaryOperator::Multiply, shifted, scale, FLOAT));
        }
        let z = self.lane(state, position, 2);
        let depth = self.arithmetic(state, BinaryOperator::Multiply, z, inverse_w, FLOAT);
        ScreenVertex {
            x: screen[0],
            y: screen[1],
            depth,
            inverse_w,
            output,
        }
    }

    /// Точки рамки треугольника, чьи центры внутри него.
    fn rasterize(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        corners: [ScreenVertex; 3],
        span: source_files::Span,
    ) -> LoweringResult<()> {
        let [a, b, c] = corners;
        let area = self.edge(state, a, b, c.x, c.y);
        // Площадь конечна и не ноль (вырожденный треугольник не рисуется).
        let size = self.math(state, MathFunction::Absolute, vec![area]);
        let zero = self.float(state, 0.0);
        let largest = self.float(state, f32::MAX);
        let not_flat = self.compare(state, Comparison::Greater, size, zero);
        self.only_if(state, not_flat, &mut |lowerer, state| {
            let finite = lowerer.compare(state, Comparison::LessOrEqual, size, largest);
            // Только лицевые: против часовой стрелки на экране (`y` вниз) — площадь меньше нуля.
            let side = match context.faces {
                Faces::Front => lowerer.compare(state, Comparison::Less, area, zero),
                Faces::Both => lowerer.constant(state, Constant::Boolean(true), IrType::Boolean),
            };
            let drawn = lowerer.select_boolean(state, finite, side);
            lowerer.only_if(state, drawn, &mut |lowerer, state| {
                // Обход вершин любой: знак площади приводит рёбра к одному направлению.
                let sign = lowerer.arithmetic(state, BinaryOperator::Divide, area, size, FLOAT);
                let owners = [
                    lowerer.owns_boundary(state, b, c, sign),
                    lowerer.owns_boundary(state, c, a, sign),
                    lowerer.owns_boundary(state, a, b, sign),
                ];
                let (start_x, count_x) = lowerer.span_of(state, [a.x, b.x, c.x], context.width);
                let (start_y, count_y) = lowerer.span_of(state, [a.y, b.y, c.y], context.height);
                lowerer.counted_loop(state, count_y, span, &mut |lowerer, state, row| {
                    let y = lowerer.arithmetic(state, BinaryOperator::Add, start_y, row, UINT32);
                    lowerer.counted_loop(state, count_x, span, &mut |lowerer, state, column| {
                        let x =
                            lowerer.arithmetic(state, BinaryOperator::Add, start_x, column, UINT32);
                        lowerer.draw_point(state, context, corners, (sign, size), owners, (x, y))
                    })
                })
            })
        })
    }

    /// Начало и длина отрезка точек `[⌊min⌋, ⌈max⌉)`, обрезанного картинкой `0…size`.
    fn span_of(
        &mut self,
        state: &mut FunctionState,
        values: [ValueId; 3],
        size: ValueId,
    ) -> (ValueId, ValueId) {
        let smaller = self.math(state, MathFunction::Minimum, vec![values[0], values[1]]);
        let smallest = self.math(state, MathFunction::Minimum, vec![smaller, values[2]]);
        let larger = self.math(state, MathFunction::Maximum, vec![values[0], values[1]]);
        let largest = self.math(state, MathFunction::Maximum, vec![larger, values[2]]);
        let zero = self.float(state, 0.0);
        let limit = self.as_float(state, size);
        let floor = self.math(state, MathFunction::Floor, vec![smallest]);
        let start = self.math(state, MathFunction::Maximum, vec![floor, zero]);
        let start = self.math(state, MathFunction::Minimum, vec![start, limit]);
        let ceiling = self.math(state, MathFunction::Ceiling, vec![largest]);
        let end = self.math(state, MathFunction::Minimum, vec![ceiling, limit]);
        let length = self.arithmetic(state, BinaryOperator::Subtract, end, start, FLOAT);
        let length = self.math(state, MathFunction::Maximum, vec![length, zero]);
        let start = self.append(
            state,
            Operation::Convert {
                value: start,
                mode: ConversionMode::Exact,
            },
            UINT32,
        );
        let length = self.append(
            state,
            Operation::Convert {
                value: length,
                mode: ConversionMode::Exact,
            },
            UINT32,
        );
        (start, length)
    }

    /// Достаётся ли ребру `from → to` центр, лежащий ровно на нём: из двух треугольников
    /// по разные стороны общего ребра (направления рёбер у них противоположны) — ровно
    /// одному. Ответ — 1.0 (достаётся) или 0.0.
    fn owns_boundary(
        &mut self,
        state: &mut FunctionState,
        from: ScreenVertex,
        to: ScreenVertex,
        sign: ValueId,
    ) -> ValueId {
        let dx = self.arithmetic(state, BinaryOperator::Subtract, to.x, from.x, FLOAT);
        let dy = self.arithmetic(state, BinaryOperator::Subtract, to.y, from.y, FLOAT);
        let dx = self.arithmetic(state, BinaryOperator::Multiply, dx, sign, FLOAT);
        let dy = self.arithmetic(state, BinaryOperator::Multiply, dy, sign, FLOAT);
        let zero = self.float(state, 0.0);
        let one = self.float(state, 1.0);
        let upward = self.compare(state, Comparison::Less, dy, zero);
        let level = self.compare(state, Comparison::Equal, dy, zero);
        let rightward = self.compare(state, Comparison::Greater, dx, zero);
        let level_right = self.select(state, rightward, one, zero, FLOAT);
        let level_value = self.select(state, level, level_right, zero, FLOAT);
        self.select(state, upward, one, level_value, FLOAT)
    }

    /// Одна точка рамки: внутри ли центр; если да — значения, пиксельный шейдер, запись.
    fn draw_point(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        corners: [ScreenVertex; 3],
        (sign, size): (ValueId, ValueId),
        owners: [ValueId; 3],
        (x, y): (ValueId, ValueId),
    ) -> LoweringResult<()> {
        let [a, b, c] = corners;
        let half = self.float(state, 0.5);
        let x_float = self.as_float(state, x);
        let y_float = self.as_float(state, y);
        let center_x = self.arithmetic(state, BinaryOperator::Add, x_float, half, FLOAT);
        let center_y = self.arithmetic(state, BinaryOperator::Add, y_float, half, FLOAT);
        // Вес вершины — доля площади напротив неё.
        let mut weights = Vec::new();
        for (from, to) in [(b, c), (c, a), (a, b)] {
            let edge = self.edge(state, from, to, center_x, center_y);
            weights.push(self.arithmetic(state, BinaryOperator::Multiply, edge, sign, FLOAT));
        }
        // Внутри: все веса больше нуля; ноль — только на своём ребре.
        let zero = self.float(state, 0.0);
        let mut inside = self.constant(state, Constant::Boolean(true), IrType::Boolean);
        for (weight, owner) in weights.iter().zip(owners) {
            let positive = self.compare(state, Comparison::Greater, *weight, zero);
            let on_edge = self.compare(state, Comparison::Equal, *weight, zero);
            let one = self.float(state, 1.0);
            let owned = self.compare(state, Comparison::Equal, owner, one);
            let on_own_edge = self.select_boolean(state, on_edge, owned);
            let counts = self.select_boolean_or(state, positive, on_own_edge);
            inside = self.select_boolean(state, inside, counts);
        }
        self.only_if(state, inside, &mut |lowerer, state| {
            let bary: Vec<ValueId> = weights
                .iter()
                .map(|weight| {
                    lowerer.arithmetic(state, BinaryOperator::Divide, *weight, size, FLOAT)
                })
                .collect();
            let depth = lowerer.weighted(state, &bary, [a.depth, b.depth, c.depth], FLOAT);
            let zero = lowerer.float(state, 0.0);
            let one = lowerer.float(state, 1.0);
            let near_enough = lowerer.compare(state, Comparison::GreaterOrEqual, depth, zero);
            let far_enough = lowerer.compare(state, Comparison::LessOrEqual, depth, one);
            let in_range = lowerer.select_boolean(state, near_enough, far_enough);
            // Проверка глубины «меньше» — до пиксельного шейдера (он глубину не меняет).
            let visible = match context.depth {
                Some(buffer) => {
                    let test = lowerer.depth_function(crate::texture::depth_functions::TEST);
                    let no = lowerer.constant(state, Constant::Boolean(false), IrType::Boolean);
                    let yes = state.builder.create_block();
                    let skip = state.builder.create_block();
                    let merge = state.builder.create_block();
                    let result = state.builder.add_block_parameter(merge, IrType::Boolean);
                    state.builder.branch(in_range, yes, skip, merge);
                    state.builder.switch_to(yes);
                    let passed = lowerer.append(
                        state,
                        Operation::Call {
                            function: test,
                            arguments: vec![buffer, x, y, depth],
                        },
                        IrType::Boolean,
                    );
                    state.builder.jump(merge, vec![passed]);
                    state.builder.switch_to(skip);
                    state.builder.jump(merge, vec![no]);
                    state.builder.switch_to(merge);
                    result
                }
                None => in_range,
            };
            lowerer.only_if(state, visible, &mut |lowerer, state| {
                // Поправка на перспективу: веса, делённые на `w`, и их сумма.
                let mut perspective = Vec::new();
                for (weight, corner) in bary.iter().zip([a, b, c]) {
                    perspective.push(lowerer.arithmetic(
                        state,
                        BinaryOperator::Multiply,
                        *weight,
                        corner.inverse_w,
                        FLOAT,
                    ));
                }
                let partial = lowerer.arithmetic(
                    state,
                    BinaryOperator::Add,
                    perspective[0],
                    perspective[1],
                    FLOAT,
                );
                let total =
                    lowerer.arithmetic(state, BinaryOperator::Add, partial, perspective[2], FLOAT);
                let fields = lowerer.module.structs[context.varying.0].fields.clone();
                let mut values = Vec::new();
                for (index, (name, field_type)) in fields.iter().enumerate() {
                    if name == "position" {
                        values.push(lowerer.append(
                            state,
                            Operation::MakeVector {
                                lanes: vec![center_x, center_y, depth, total],
                            },
                            IrType::Vector(4),
                        ));
                        continue;
                    }
                    let mut parts = Vec::new();
                    for corner in [a, b, c] {
                        parts.push(lowerer.append(
                            state,
                            Operation::ExtractField {
                                value: corner.output,
                                field: index,
                            },
                            field_type.clone(),
                        ));
                    }
                    let value = match field_type {
                        IrType::Float32 | IrType::Vector(_) => {
                            let mixed = lowerer.weighted(
                                state,
                                &perspective,
                                [parts[0], parts[1], parts[2]],
                                field_type.clone(),
                            );
                            let divisor = lowerer.splat(state, total, field_type);
                            lowerer.arithmetic(
                                state,
                                BinaryOperator::Divide,
                                mixed,
                                divisor,
                                field_type.clone(),
                            )
                        }
                        // Целые не смешиваются: значение первой вершины.
                        _ => lowerer.append(
                            state,
                            Operation::ExtractField {
                                value: context.provoking,
                                field: index,
                            },
                            field_type.clone(),
                        ),
                    };
                    values.push(value);
                }
                let input = lowerer.append(
                    state,
                    Operation::MakeStruct {
                        layout: context.varying,
                        fields: values,
                    },
                    IrType::Struct(context.varying),
                );
                // Скорости изменения входа (скрытые параметры шейдера): разности с соседней
                // точкой в паре квадрата 2×2, как у видеокарты: у чётной — со следующей, у
                // нечётной — с предыдущей.
                let mut changes = Vec::new();
                for (coordinate, along_x) in [(x, true), (y, false)] {
                    let one_index = lowerer.constant(state, Constant::Integer(1), UINT32);
                    let low_bit = lowerer.arithmetic(
                        state,
                        BinaryOperator::BitwiseAnd,
                        coordinate,
                        one_index,
                        UINT32,
                    );
                    let odd = lowerer.compare(state, Comparison::Equal, low_bit, one_index);
                    let forward = lowerer.float(state, 1.0);
                    let backward = lowerer.float(state, -1.0);
                    let step = lowerer.select(state, odd, backward, forward, FLOAT);
                    let (neighbor_x, neighbor_y) = if along_x {
                        let moved =
                            lowerer.arithmetic(state, BinaryOperator::Add, center_x, step, FLOAT);
                        (moved, center_y)
                    } else {
                        let moved =
                            lowerer.arithmetic(state, BinaryOperator::Add, center_y, step, FLOAT);
                        (center_x, moved)
                    };
                    let neighbor = lowerer.varying_at(
                        state,
                        context,
                        [a, b, c],
                        (sign, size),
                        (neighbor_x, neighbor_y),
                    );
                    changes.push(lowerer.varying_change(state, context, input, neighbor, odd));
                }
                let mut arguments = vec![input];
                arguments.extend(&context.fragment_values);
                arguments.extend(&changes);
                let color = lowerer.append(
                    state,
                    Operation::Call {
                        function: context.fragment_function,
                        arguments,
                    },
                    IrType::Vector(4),
                );
                let color = lowerer.blend(state, context, color, (x, y));
                let write = lowerer.texture_function(if context.float_target {
                    texture_functions::FLOAT_WRITE
                } else {
                    texture_functions::WRITE
                });
                lowerer.append(
                    state,
                    Operation::Call {
                        function: write,
                        arguments: vec![context.texture, x, y, color],
                    },
                    IrType::Unit,
                );
                Ok(())
            })
        })
    }

    /// Смешивание с прежним цветом точки по правилам Vulkan для цели RGBA8: цвет шейдера
    /// сначала обрезается до 0…1 (NaN — 0); прозрачность — `цвет·a + прежний·(1 − a)`
    /// (у самой прозрачности — `a + прежняя·(1 − a)`), сложение — `цвет + прежний`. У дробной
    /// цели цвет не обрезается.
    fn blend(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        color: ValueId,
        (x, y): (ValueId, ValueId),
    ) -> ValueId {
        if context.blending == Blending::Replace {
            return color;
        }
        let mut lanes = Vec::new();
        for lane in 0..4 {
            let value = self.lane(state, color, lane);
            if context.float_target {
                lanes.push(value);
                continue;
            }
            let zero = self.float(state, 0.0);
            let one = self.float(state, 1.0);
            let positive = self.compare(state, Comparison::Greater, value, zero);
            let limited = self.math(state, MathFunction::Minimum, vec![value, one]);
            lanes.push(self.select(state, positive, limited, zero, FLOAT));
        }
        let source = self.append(
            state,
            Operation::MakeVector {
                lanes: lanes.clone(),
            },
            IrType::Vector(4),
        );
        let read = self.texture_function(if context.float_target {
            texture_functions::FLOAT_READ
        } else {
            texture_functions::READ
        });
        let previous = self.append(
            state,
            Operation::Call {
                function: read,
                arguments: vec![context.texture, x, y],
            },
            IrType::Vector(4),
        );
        if context.blending == Blending::Add {
            return self.arithmetic(
                state,
                BinaryOperator::Add,
                source,
                previous,
                IrType::Vector(4),
            );
        }
        let alpha = lanes[3];
        let one = self.float(state, 1.0);
        let rest = self.arithmetic(state, BinaryOperator::Subtract, one, alpha, FLOAT);
        let source_factor = self.append(
            state,
            Operation::MakeVector {
                lanes: vec![alpha, alpha, alpha, one],
            },
            IrType::Vector(4),
        );
        let previous_factor = self.splat(state, rest, &IrType::Vector(4));
        let source_part = self.arithmetic(
            state,
            BinaryOperator::Multiply,
            source,
            source_factor,
            IrType::Vector(4),
        );
        let previous_part = self.arithmetic(
            state,
            BinaryOperator::Multiply,
            previous,
            previous_factor,
            IrType::Vector(4),
        );
        self.arithmetic(
            state,
            BinaryOperator::Add,
            source_part,
            previous_part,
            IrType::Vector(4),
        )
    }

    /// `w0·v0 + w1·v1 + w2·v2` (векторы — каждое место).
    fn weighted(
        &mut self,
        state: &mut FunctionState,
        weights: &[ValueId],
        values: [ValueId; 3],
        value_type: IrType,
    ) -> ValueId {
        let mut total: Option<ValueId> = None;
        for (weight, value) in weights.iter().zip(values) {
            let weight = self.splat(state, *weight, &value_type);
            let part = self.arithmetic(
                state,
                BinaryOperator::Multiply,
                weight,
                value,
                value_type.clone(),
            );
            total = Some(match total {
                None => part,
                Some(sum) => {
                    self.arithmetic(state, BinaryOperator::Add, sum, part, value_type.clone())
                }
            });
        }
        total.unwrap_or(values[0])
    }

    /// Число `float32`, размноженное на все места вектора (у числа — само число).
    fn splat(&mut self, state: &mut FunctionState, value: ValueId, value_type: &IrType) -> ValueId {
        match value_type {
            IrType::Vector(lanes) => self.append(
                state,
                Operation::MakeVector {
                    lanes: vec![value; usize::from(*lanes)],
                },
                value_type.clone(),
            ),
            _ => value,
        }
    }

    /// `(to − from) × (point − from)`: положительно слева от ребра (при `y` вниз — справа).
    fn edge(
        &mut self,
        state: &mut FunctionState,
        from: ScreenVertex,
        to: ScreenVertex,
        x: ValueId,
        y: ValueId,
    ) -> ValueId {
        let dx = self.arithmetic(state, BinaryOperator::Subtract, to.x, from.x, FLOAT);
        let dy = self.arithmetic(state, BinaryOperator::Subtract, to.y, from.y, FLOAT);
        let px = self.arithmetic(state, BinaryOperator::Subtract, x, from.x, FLOAT);
        let py = self.arithmetic(state, BinaryOperator::Subtract, y, from.y, FLOAT);
        let first = self.arithmetic(state, BinaryOperator::Multiply, dx, py, FLOAT);
        let second = self.arithmetic(state, BinaryOperator::Multiply, dy, px, FLOAT);
        self.arithmetic(state, BinaryOperator::Subtract, first, second, FLOAT)
    }

    /// Вход пиксельного шейдера в точке `(center_x, center_y)` (и за краем треугольника —
    /// продолжением тех же весов): те же шаги, что у самой точки.
    fn varying_at(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        corners: [ScreenVertex; 3],
        (sign, size): (ValueId, ValueId),
        (center_x, center_y): (ValueId, ValueId),
    ) -> ValueId {
        let [a, b, c] = corners;
        let mut bary = Vec::new();
        for (from, to) in [(b, c), (c, a), (a, b)] {
            let edge = self.edge(state, from, to, center_x, center_y);
            let weight = self.arithmetic(state, BinaryOperator::Multiply, edge, sign, FLOAT);
            bary.push(self.arithmetic(state, BinaryOperator::Divide, weight, size, FLOAT));
        }
        let depth = self.weighted(state, &bary, [a.depth, b.depth, c.depth], FLOAT);
        let mut perspective = Vec::new();
        for (weight, corner) in bary.iter().zip([a, b, c]) {
            perspective.push(self.arithmetic(
                state,
                BinaryOperator::Multiply,
                *weight,
                corner.inverse_w,
                FLOAT,
            ));
        }
        let partial = self.arithmetic(
            state,
            BinaryOperator::Add,
            perspective[0],
            perspective[1],
            FLOAT,
        );
        let total = self.arithmetic(state, BinaryOperator::Add, partial, perspective[2], FLOAT);
        let fields = self.module.structs[context.varying.0].fields.clone();
        let mut values = Vec::new();
        for (index, (name, field_type)) in fields.iter().enumerate() {
            if name == "position" {
                values.push(self.append(
                    state,
                    Operation::MakeVector {
                        lanes: vec![center_x, center_y, depth, total],
                    },
                    IrType::Vector(4),
                ));
                continue;
            }
            let value = match field_type {
                IrType::Float32 | IrType::Vector(_) => {
                    let mut parts = Vec::new();
                    for corner in [a, b, c] {
                        parts.push(self.append(
                            state,
                            Operation::ExtractField {
                                value: corner.output,
                                field: index,
                            },
                            field_type.clone(),
                        ));
                    }
                    let mixed = self.weighted(
                        state,
                        &perspective,
                        [parts[0], parts[1], parts[2]],
                        field_type.clone(),
                    );
                    let divisor = self.splat(state, total, field_type);
                    self.arithmetic(
                        state,
                        BinaryOperator::Divide,
                        mixed,
                        divisor,
                        field_type.clone(),
                    )
                }
                _ => self.append(
                    state,
                    Operation::ExtractField {
                        value: context.provoking,
                        field: index,
                    },
                    field_type.clone(),
                ),
            };
            values.push(value);
        }
        self.append(
            state,
            Operation::MakeStruct {
                layout: context.varying,
                fields: values,
            },
            IrType::Struct(context.varying),
        )
    }

    /// Разность входа с соседней точкой по полям: `сосед − своя` (у нечётной точки —
    /// `своя − сосед`). У целых полей разности нет — там своё значение.
    fn varying_change(
        &mut self,
        state: &mut FunctionState,
        context: &DrawContext,
        own: ValueId,
        neighbor: ValueId,
        odd: ValueId,
    ) -> ValueId {
        let fields = self.module.structs[context.varying.0].fields.clone();
        let mut values = Vec::new();
        for (index, (_, field_type)) in fields.iter().enumerate() {
            let mut parts = Vec::new();
            for whole in [own, neighbor] {
                parts.push(self.append(
                    state,
                    Operation::ExtractField {
                        value: whole,
                        field: index,
                    },
                    field_type.clone(),
                ));
            }
            values.push(match field_type {
                IrType::Float32 | IrType::Vector(_) => {
                    let forward = self.arithmetic(
                        state,
                        BinaryOperator::Subtract,
                        parts[1],
                        parts[0],
                        field_type.clone(),
                    );
                    let backward = self.arithmetic(
                        state,
                        BinaryOperator::Subtract,
                        parts[0],
                        parts[1],
                        field_type.clone(),
                    );
                    self.select(state, odd, backward, forward, field_type.clone())
                }
                _ => parts[0],
            });
        }
        self.append(
            state,
            Operation::MakeStruct {
                layout: context.varying,
                fields: values,
            },
            IrType::Struct(context.varying),
        )
    }

    // ----- Короткие команды -----

    fn float(&mut self, state: &mut FunctionState, value: f32) -> ValueId {
        self.constant(state, Constant::Float(f64::from(value)), FLOAT)
    }

    fn as_float(&mut self, state: &mut FunctionState, value: ValueId) -> ValueId {
        self.append(
            state,
            Operation::Convert {
                value,
                mode: ConversionMode::Nearest,
            },
            FLOAT,
        )
    }

    fn lane(&mut self, state: &mut FunctionState, vector: ValueId, lane: usize) -> ValueId {
        self.append(state, Operation::VectorLane { vector, lane }, FLOAT)
    }

    fn arithmetic(
        &mut self,
        state: &mut FunctionState,
        operator: BinaryOperator,
        left: ValueId,
        right: ValueId,
        value_type: IrType,
    ) -> ValueId {
        self.append(state, checked(operator, left, right), value_type)
    }

    pub(crate) fn compare(
        &mut self,
        state: &mut FunctionState,
        comparison: Comparison,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        self.append(
            state,
            Operation::Compare {
                comparison,
                left,
                right,
            },
            IrType::Boolean,
        )
    }

    fn math(
        &mut self,
        state: &mut FunctionState,
        function: MathFunction,
        arguments: Vec<ValueId>,
    ) -> ValueId {
        self.append(
            state,
            Operation::Math {
                function,
                arguments,
            },
            FLOAT,
        )
    }

    /// `condition ? if_true : if_false` (оба значения уже посчитаны).
    fn select(
        &mut self,
        state: &mut FunctionState,
        condition: ValueId,
        if_true: ValueId,
        if_false: ValueId,
        value_type: IrType,
    ) -> ValueId {
        let yes = state.builder.create_block();
        let no = state.builder.create_block();
        let merge = state.builder.create_block();
        let result = state.builder.add_block_parameter(merge, value_type);
        state.builder.branch(condition, yes, no, merge);
        state.builder.switch_to(yes);
        state.builder.jump(merge, vec![if_true]);
        state.builder.switch_to(no);
        state.builder.jump(merge, vec![if_false]);
        state.builder.switch_to(merge);
        result
    }

    /// `left && right` (оба уже посчитаны).
    fn select_boolean(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        let no = self.constant(state, Constant::Boolean(false), IrType::Boolean);
        self.select(state, left, right, no, IrType::Boolean)
    }

    /// `left || right` (оба уже посчитаны).
    fn select_boolean_or(
        &mut self,
        state: &mut FunctionState,
        left: ValueId,
        right: ValueId,
    ) -> ValueId {
        let yes = self.constant(state, Constant::Boolean(true), IrType::Boolean);
        self.select(state, left, yes, right, IrType::Boolean)
    }

    /// `if (condition) { body }`.
    fn only_if(
        &mut self,
        state: &mut FunctionState,
        condition: ValueId,
        body: &mut dyn FnMut(&mut Self, &mut FunctionState) -> LoweringResult<()>,
    ) -> LoweringResult<()> {
        let inside = state.builder.create_block();
        let merge = state.builder.create_block();
        state.builder.branch(condition, inside, merge, merge);
        state.builder.switch_to(inside);
        body(self, state)?;
        if !state.builder.is_current_terminated() {
            state.builder.jump(merge, Vec::new());
        }
        state.builder.switch_to(merge);
        Ok(())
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
