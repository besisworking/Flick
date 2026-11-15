//! Проверка оптимизаций на функциях, собранных вручную. Перевод настоящих программ и
//! сравнение ответов до и после оптимизаций — в тестах `lowering`.

use intermediate_representation::{
    ArithmeticMode, BinaryOperator, Comparison, Constant, Function, FunctionBuilder, HostAccess,
    IrType, Module, Operation, Terminator, render_module, verify_module,
};

use crate::optimize_function;

fn render(function: Function) -> String {
    let module = Module {
        functions: vec![function],
        structs: Vec::new(),
        enums: Vec::new(),
        source_files: Vec::new(),
    };
    let errors = verify_module(&module);
    assert!(errors.is_empty(), "the IR is malformed: {errors:?}");
    render_module(&module)
}

fn int32() -> IrType {
    IrType::integer(32, true)
}

/// `var total = 0; var number = 0; while (number < limit) { total = total + number; number = number + 1 }`
fn counting_loop() -> Function {
    let mut builder = FunctionBuilder::new("Sum".to_string(), vec![int32()], int32());
    let limit = builder.parameters()[0];
    let pointer = IrType::pointer_to(int32());
    let zero = builder.append(Operation::Constant(Constant::Integer(0)), int32());
    let total = builder.append(Operation::StackSlot { slot_type: int32() }, pointer.clone());
    builder.append(
        Operation::Store {
            pointer: total,
            value: zero,
        },
        IrType::Unit,
    );
    let number = builder.append(Operation::StackSlot { slot_type: int32() }, pointer);
    builder.append(
        Operation::Store {
            pointer: number,
            value: zero,
        },
        IrType::Unit,
    );
    let header = builder.create_block();
    let body = builder.create_block();
    let exit = builder.create_block();
    builder.jump(header, Vec::new());

    builder.switch_to(header);
    let current = builder.append(Operation::Load { pointer: number }, int32());
    let is_inside = builder.append(
        Operation::Compare {
            comparison: Comparison::Less,
            left: current,
            right: limit,
        },
        IrType::Boolean,
    );
    builder.terminate(Terminator::Branch {
        condition: is_inside,
        if_true: body,
        if_false: exit,
    });

    builder.switch_to(body);
    let old_total = builder.append(Operation::Load { pointer: total }, int32());
    let old_number = builder.append(Operation::Load { pointer: number }, int32());
    let new_total = builder.append(add(old_total, old_number), int32());
    builder.append(
        Operation::Store {
            pointer: total,
            value: new_total,
        },
        IrType::Unit,
    );
    let one = builder.append(Operation::Constant(Constant::Integer(1)), int32());
    let new_number = builder.append(add(old_number, one), int32());
    builder.append(
        Operation::Store {
            pointer: number,
            value: new_number,
        },
        IrType::Unit,
    );
    builder.jump(header, Vec::new());

    builder.switch_to(exit);
    let result = builder.append(Operation::Load { pointer: total }, int32());
    builder.terminate(Terminator::Return(Some(result)));
    builder.finish()
}

fn add(
    left: intermediate_representation::ValueId,
    right: intermediate_representation::ValueId,
) -> Operation {
    Operation::Binary {
        operator: BinaryOperator::Add,
        mode: ArithmeticMode::Checked,
        left,
        right,
    }
}

#[test]
fn loop_variables_become_block_parameters() {
    let mut function = counting_loop();
    optimize_function(&mut function);
    // Переменные стали параметрами блока, а условие цикла проверяется в его конце
    // (поворот цикла): перед циклом — первая проверка, в block2 — тело и следующая.
    // Константа 1 вынесена из цикла; проверяемое сложение осталось на месте.
    assert_eq!(
        render(function),
        "\
function Sum(v0: i32) -> i32
  block0(v0: i32):
    v1 = constant 0 : i32
    v2 = constant 1 : i32
    v3 = less v1, v0 : bool
    branch v3, block1, block5
  block1():
    jump block2(v1, v1)
  block2(v4: i32, v5: i32):
    v6 = add v4, v5 : i32
    v7 = add.wrapping v5, v2 : i32
    v8 = less v7, v0 : bool
    branch v8, block3, block4
  block3():
    jump block2(v6, v7)
  block4():
    jump block6(v6)
  block5():
    jump block6(v1)
  block6(v9: i32):
    return v9
"
    );
}

/// Переменная, которую цикл только читает, и чтение — в блоке с одним входом, через
/// который идёт обратный переход: поиск значения проходит этот блок дважды (второй раз — уже
/// через параметр заголовка) и не должен на этом сдаваться.
#[test]
fn variables_read_only_inside_a_loop_are_promoted() {
    let mut builder =
        FunctionBuilder::new("Read".to_string(), vec![int32(), IrType::Boolean], int32());
    let (value, condition) = (builder.parameters()[0], builder.parameters()[1]);
    let slot = builder.append(
        Operation::StackSlot { slot_type: int32() },
        IrType::pointer_to(int32()),
    );
    builder.append(
        Operation::Store {
            pointer: slot,
            value,
        },
        IrType::Unit,
    );
    let header = builder.create_block();
    let body = builder.create_block();
    let exit = builder.create_block();
    builder.jump(header, Vec::new());
    builder.switch_to(header);
    builder.terminate(Terminator::Branch {
        condition,
        if_true: body,
        if_false: exit,
    });
    builder.switch_to(body);
    let read = builder.append(Operation::Load { pointer: slot }, int32());
    builder.append(add(read, read), int32());
    builder.jump(header, Vec::new());
    builder.switch_to(exit);
    let result = builder.append(Operation::Load { pointer: slot }, int32());
    builder.terminate(Terminator::Return(Some(result)));
    let mut function = builder.finish();
    assert!(crate::memory_to_registers::promote_memory_to_registers(
        &mut function.clone()
    ));
    optimize_function(&mut function);
    let text = render(function);
    assert!(!text.contains("stack_slot"), "{text}");
    assert!(text.contains("return v0"), "{text}");
}

/// Цикл, который пишет точки, но не трогает видеокарту: доступ к точкам — один, до цикла.
/// С вызовом функции, о которой ничего не известно, доступ остаётся в цикле.
#[test]
fn host_accesses_leave_quiet_loops() {
    let build = |with_call: bool| {
        let array = IrType::Array(Box::new(int32()));
        let mut builder = FunctionBuilder::new(
            "Fill".to_string(),
            vec![array, IrType::Boolean],
            IrType::Unit,
        );
        let (texels, condition) = (builder.parameters()[0], builder.parameters()[1]);
        let header = builder.create_block();
        let body = builder.create_block();
        let exit = builder.create_block();
        builder.jump(header, Vec::new());
        builder.switch_to(header);
        builder.terminate(Terminator::Branch {
            condition,
            if_true: body,
            if_false: exit,
        });
        builder.switch_to(body);
        builder.append(
            Operation::GpuHostAccess {
                texels,
                mode: HostAccess::Write,
            },
            IrType::Boolean,
        );
        if with_call {
            // Сама себя: неизвестно, что она делает.
            builder.append(
                Operation::Call {
                    function: intermediate_representation::FunctionId(0),
                    arguments: vec![texels, condition],
                },
                IrType::Unit,
            );
        }
        builder.jump(header, Vec::new());
        builder.switch_to(exit);
        builder.terminate(Terminator::Return(None));
        builder.finish()
    };
    let mut quiet = build(false);
    optimize_function(&mut quiet);
    let text = render(quiet);
    let access = text.find("gpu_host_access").expect("the access stays");
    let branch = text.find("branch").expect("the loop stays");
    assert!(access < branch, "{text}");
    let mut busy = build(true);
    optimize_function(&mut busy);
    let text = render(busy);
    let access = text.find("gpu_host_access").expect("the access stays");
    let branch = text.find("branch").expect("the loop stays");
    assert!(access > branch, "{text}");
}

#[test]
fn constant_conditions_remove_branches() {
    let mut builder = FunctionBuilder::new("Pick".to_string(), Vec::new(), int32());
    let two = builder.append(Operation::Constant(Constant::Integer(2)), int32());
    let three = builder.append(Operation::Constant(Constant::Integer(3)), int32());
    let five = builder.append(add(two, three), int32());
    let is_greater = builder.append(
        Operation::Compare {
            comparison: Comparison::Greater,
            left: five,
            right: three,
        },
        IrType::Boolean,
    );
    let then_block = builder.create_block();
    let else_block = builder.create_block();
    builder.terminate(Terminator::Branch {
        condition: is_greater,
        if_true: then_block,
        if_false: else_block,
    });
    builder.switch_to(then_block);
    builder.terminate(Terminator::Return(Some(five)));
    builder.switch_to(else_block);
    builder.terminate(Terminator::Return(Some(two)));

    let mut function = builder.finish();
    optimize_function(&mut function);
    assert_eq!(
        render(function),
        "\
function Pick() -> i32
  block0():
    v0 = constant 5 : i32
    return v0
"
    );
}

#[test]
fn operations_that_stop_the_program_are_kept() {
    let int8 = IrType::integer(8, true);
    let mut builder = FunctionBuilder::new("Overflow".to_string(), Vec::new(), IrType::Unit);
    let big = builder.append(Operation::Constant(Constant::Integer(100)), int8.clone());
    // Результат не нужен, но `100 + 100` в `int8` обязано остановить программу.
    builder.append(add(big, big), int8.clone());
    let zero = builder.append(Operation::Constant(Constant::Integer(0)), int8.clone());
    // А `100 & 0` ничего не делает и не может остановить программу: удаляется.
    builder.append(
        Operation::Binary {
            operator: BinaryOperator::BitwiseAnd,
            mode: ArithmeticMode::Checked,
            left: big,
            right: zero,
        },
        int8,
    );
    builder.terminate(Terminator::Return(None));
    let mut function = builder.finish();
    optimize_function(&mut function);
    assert_eq!(
        render(function),
        "\
function Overflow() -> unit
  block0():
    v0 = constant 100 : i8
    v1 = add v0, v0 : i8
    return
"
    );
}

#[test]
fn repeated_computations_reuse_the_first_answer() {
    let int32 = int32();
    let mut builder = FunctionBuilder::new(
        "Twice".to_string(),
        vec![int32.clone(), int32.clone()],
        int32.clone(),
    );
    let parameters = builder.parameters().to_vec();
    let first = builder.append(add(parameters[0], parameters[1]), int32.clone());
    let is_positive = builder.append(
        Operation::Compare {
            comparison: Comparison::Greater,
            left: first,
            right: parameters[1],
        },
        IrType::Boolean,
    );
    let then_block = builder.create_block();
    let else_block = builder.create_block();
    builder.terminate(Terminator::Branch {
        condition: is_positive,
        if_true: then_block,
        if_false: else_block,
    });
    // Вход в ветку проходит через block0: сумма там уже посчитана.
    builder.switch_to(then_block);
    let second = builder.append(add(parameters[0], parameters[1]), int32.clone());
    let doubled = builder.append(add(first, second), int32);
    builder.terminate(Terminator::Return(Some(doubled)));
    builder.switch_to(else_block);
    builder.terminate(Terminator::Return(Some(first)));

    let mut function = builder.finish();
    optimize_function(&mut function);
    assert_eq!(
        render(function),
        "\
function Twice(v0: i32, v1: i32) -> i32
  block0(v0: i32, v1: i32):
    v2 = add v0, v1 : i32
    v3 = greater v2, v1 : bool
    branch v3, block1, block2
  block1():
    v4 = add v2, v2 : i32
    return v4
  block2():
    return v2
"
    );
}

/// `name(x) = callee(x)`, или `x * 2`, если вызывать некого.
fn forwarding(name: &str, callee: Option<usize>) -> Function {
    let mut builder = FunctionBuilder::new(name.to_string(), vec![int32()], int32());
    let value = builder.parameters()[0];
    let result = match callee {
        Some(callee) => builder.append(
            Operation::Call {
                function: intermediate_representation::FunctionId(callee),
                arguments: vec![value],
            },
            int32(),
        ),
        None => {
            let two = builder.append(Operation::Constant(Constant::Integer(2)), int32());
            add_operation(&mut builder, BinaryOperator::Multiply, value, two)
        }
    };
    builder.terminate(Terminator::Return(Some(result)));
    builder.finish()
}

fn add_operation(
    builder: &mut FunctionBuilder,
    operator: BinaryOperator,
    left: intermediate_representation::ValueId,
    right: intermediate_representation::ValueId,
) -> intermediate_representation::ValueId {
    builder.append(
        Operation::Binary {
            operator,
            mode: ArithmeticMode::Wrapping,
            left,
            right,
        },
        int32(),
    )
}

fn calls_in(function: &Function) -> usize {
    function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .filter(|instruction| matches!(instruction.operation, Operation::Call { .. }))
        .count()
}

#[test]
fn functions_with_calls_are_inlined_but_recursion_is_not() {
    // 0: Twice — лист; 1: Forward → Twice; 2: Outer → Forward;
    // 3: Ping → Pong, 4: Pong → Ping (рекурсия через друг друга); 5: Self → Self;
    // 6: UsesPing → Ping.
    let mut module = Module {
        functions: vec![
            forwarding("Twice", None),
            forwarding("Forward", Some(0)),
            forwarding("Outer", Some(1)),
            forwarding("Ping", Some(4)),
            forwarding("Pong", Some(3)),
            forwarding("Self", Some(5)),
            forwarding("UsesPing", Some(3)),
        ],
        structs: Vec::new(),
        enums: Vec::new(),
        source_files: Vec::new(),
    };
    crate::optimize_module(&mut module);
    assert!(verify_module(&module).is_empty());
    // Цепочка без рекурсии встроена целиком: в `Outer` не осталось вызовов.
    assert_eq!(calls_in(&module.functions[2]), 0);
    assert_eq!(calls_in(&module.functions[1]), 0);
    // Рекурсивные функции остаются вызовами.
    assert_eq!(calls_in(&module.functions[3]), 1);
    assert_eq!(calls_in(&module.functions[4]), 1);
    assert_eq!(calls_in(&module.functions[5]), 1);
    assert_eq!(calls_in(&module.functions[6]), 1);
}

#[test]
fn cycles_are_found_in_any_graph() {
    // 0 → 1 → 2 → 0 — цикл; 3 → 3 — петля; 4 → 0 — вне цикла; 5 — одинокий.
    let graph = vec![vec![1], vec![2], vec![0], vec![3], vec![0], Vec::new()];
    assert_eq!(
        crate::inlining::in_cycles(&graph),
        vec![true, true, true, true, false, false]
    );
}

fn float32() -> IrType {
    IrType::Float32
}

fn float_operation(
    builder: &mut FunctionBuilder,
    operator: BinaryOperator,
    left: intermediate_representation::ValueId,
    right: intermediate_representation::ValueId,
) -> intermediate_representation::ValueId {
    builder.append(
        Operation::Binary {
            operator,
            mode: ArithmeticMode::Checked,
            left,
            right,
        },
        float32(),
    )
}

/// Шаг цикла `next = x·x − y·y + real; y = 2·x·y + imaginary; x = next`: блок 2 — тело.
/// `is_swapped` — на обратном переходе `x` и `y` меняются местами (`jump (y, next)`).
fn recurrence(is_swapped: bool) -> (Function, [intermediate_representation::ValueId; 5]) {
    let mut builder =
        FunctionBuilder::new("Escape".to_string(), vec![float32(), float32()], float32());
    let (real, imaginary) = (builder.parameters()[0], builder.parameters()[1]);
    let zero = builder.append(Operation::Constant(Constant::Float(0.0)), float32());
    let four = builder.append(Operation::Constant(Constant::Float(4.0)), float32());
    let (header, body, exit) = (
        builder.create_block(),
        builder.create_block(),
        builder.create_block(),
    );
    let x = builder.add_block_parameter(header, float32());
    let y = builder.add_block_parameter(header, float32());
    builder.jump(header, vec![zero, zero]);

    builder.switch_to(header);
    let x_squared = float_operation(&mut builder, BinaryOperator::Multiply, x, x);
    let y_squared = float_operation(&mut builder, BinaryOperator::Multiply, y, y);
    let sum = float_operation(&mut builder, BinaryOperator::Add, x_squared, y_squared);
    let is_inside = builder.append(
        Operation::Compare {
            comparison: Comparison::LessOrEqual,
            left: sum,
            right: four,
        },
        IrType::Boolean,
    );
    builder.terminate(Terminator::Branch {
        condition: is_inside,
        if_true: body,
        if_false: exit,
    });

    builder.switch_to(body);
    let difference = float_operation(&mut builder, BinaryOperator::Subtract, x_squared, y_squared);
    let next = float_operation(&mut builder, BinaryOperator::Add, difference, real);
    let doubled = float_operation(&mut builder, BinaryOperator::Add, x, x);
    let product = float_operation(&mut builder, BinaryOperator::Multiply, doubled, y);
    let next_y = float_operation(&mut builder, BinaryOperator::Add, product, imaginary);
    let arguments = if is_swapped {
        vec![y, next]
    } else {
        vec![next, next_y]
    };
    builder.jump(header, arguments);

    builder.switch_to(exit);
    builder.terminate(Terminator::Return(Some(sum)));
    (
        builder.finish(),
        [difference, next, doubled, product, next_y],
    )
}

fn order_of(function: &Function, block: usize) -> Vec<intermediate_representation::ValueId> {
    function.blocks[block]
        .instructions
        .iter()
        .map(|instruction| instruction.result)
        .collect()
}

#[test]
fn jump_arguments_wait_for_the_last_read_of_their_parameter() {
    // `next` заменит `x`, но `x` ещё читает `x + x`: `next` встаёт за этим чтением и за
    // цепочкой, которая из него вырастает (`doubled` → `product` → `next_y`), — и тогда
    // занимает регистр `x` без пересылки.
    let (mut function, [difference, next, doubled, product, next_y]) = recurrence(false);
    assert!(crate::place_jump_arguments(&mut function));
    assert_eq!(
        order_of(&function, 2),
        [difference, doubled, product, next_y, next]
    );
    // Второй раз переносить нечего.
    assert!(!crate::place_jump_arguments(&mut function));
    render(function);
}

#[test]
fn jump_arguments_stay_when_their_parameter_lives_on() {
    // На переходе `jump (y, next)` значение `next` заменяет `y`, а сам `y` уходит дальше
    // аргументом: переход читает его последним, и ниже этого чтения `next` не поставить.
    let (mut function, [difference, next, doubled, product, next_y]) = recurrence(true);
    let before = order_of(&function, 2);
    assert_eq!(before, [difference, next, doubled, product, next_y]);
    assert!(!crate::place_jump_arguments(&mut function));
    assert_eq!(order_of(&function, 2), before);
}
