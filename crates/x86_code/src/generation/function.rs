//! Одна функция: кадр, ячейки значений, переходы, вызовы.

use intermediate_representation::{
    BlockId, Comparison, DataLayout, Function, FunctionId, IntegerType, IrType, Module, Operation,
    SourcePosition, Terminator, TrapCode, TypeLayout, ValueId,
};
use runtime_interface::{RuntimeTrap, TRAP_HANDLER_NAME};

use super::loop_registers::LoopPlace;
use super::{GenerationResult, MINIMUM_CALL_AREA, Piece, ProgramState, ValueClass, class_of};
use crate::encoding::{
    ArithmeticOperation, Assembler, Condition, FloatKind, Label, Memory, Register, Symbol,
    VectorLocation, VectorRegister, Width,
};

/// Регистры, через которые идут значения при переходе (параллельное копирование; больше
/// трёх — через стек). Рабочие `rsi`, `rdi` и `r11` могут держать значения.
const COPY_REGISTERS: [Register; 3] = [Register::Rax, Register::Rcx, Register::Rdx];

/// Размер страницы: кадр больше страницы трогается по странице (пробы стека).
const PAGE_SIZE: u32 = 4096;

/// Аргумент функции среды выполнения: откуда взять и в какой регистр (целый или дробный).
#[derive(Debug, Clone, Copy)]
pub(super) enum RuntimeArgument {
    /// 8 байт из памяти — в целый регистр.
    Word(Memory),
    /// Число — в целый регистр.
    Immediate(i64),
    /// Значение из регистра значений (`rbx`, `r12`–`r15`: ни одна система не передаёт в них
    /// аргументы, поэтому порядок пересылок не важен).
    Register(Register),
    /// Дробное из регистра SIMD значений (`xmm4`–`xmm15`) — в регистр SIMD.
    FloatRegister(VectorRegister),
    /// 64 бита регистра SIMD значений — в целый регистр.
    FloatBits(VectorRegister),
    /// Адрес — в целый регистр.
    Address(Memory),
    /// `float32` из памяти — в регистр SIMD.
    Float32(Memory),
    /// `float64` из памяти — в регистр SIMD.
    Float64(Memory),
}

impl RuntimeArgument {
    fn is_float(self) -> bool {
        matches!(
            self,
            RuntimeArgument::Float32(_)
                | RuntimeArgument::Float64(_)
                | RuntimeArgument::FloatRegister(_)
        )
    }
}

/// Какую функцию вызывают: известную или по адресу из значения.
#[derive(Debug, Clone, Copy)]
enum Callee {
    Direct(FunctionId),
    Indirect(ValueId),
}

/// Места кадра функции.
struct Frame {
    /// Ячейка каждого значения: смещение от `rbp`.
    homes: Vec<Option<i32>>,
    /// Регистр значения (`allocation`): тогда ячейка не используется (у параметров
    /// функции ячейка — место, где их положил вызывающий; оттуда они берутся при входе).
    registers: Vec<Option<Register>>,
    /// Регистр SIMD дробного значения.
    vector_registers: Vec<Option<VectorRegister>>,
    /// Ячейки для сохранения регистров значений (`rbx`, `r12`–`r15`), которые меняет функция.
    saved_registers: i32,
    /// Место содержимого составного значения, которое создаёт команда (и параметров
    /// блоков составного типа).
    storage: Vec<Option<i32>>,
    /// Промежуточное место для составных аргументов перехода.
    jump_temporary: i32,
    /// Рабочие ячейки (по 8 байт) для промежуточных значений одной команды.
    scratch: i32,
    /// Область одной команды: ответы среды, таблицы аргументов ядер, буферы `parallel`.
    operation_area: i32,
    /// Ячейка скрытого адреса результата (составной результат функции).
    return_pointer: Option<i32>,
    /// Векторы-параметры: адрес пришёл в `[rbp + смещение]`, сам вектор копируется в
    /// значение-параметр (регистр или ячейку) при входе.
    vector_parameters: Vec<(i32, ValueId)>,
    size: u32,
}

/// Сколько рабочих ячеек у каждой функции.
const SCRATCH_SLOTS: i32 = 4;

pub(super) struct FunctionGenerator<'a> {
    pub(super) program: &'a mut ProgramState,
    pub(super) module: &'a Module,
    pub(super) layout: &'a DataLayout,
    pub(super) function: &'a Function,
    pub(super) assembler: Assembler,
    pub(super) classes: Vec<ValueClass>,
    frame: Frame,
    blocks: Vec<Label>,
    /// Остановки, собранные в конце функции: метка, причина, номер места.
    traps: Vec<(Label, RuntimeTrap, u32)>,
    call_sites: Vec<(u32, u32, u32)>,
    position: Option<SourcePosition>,
    /// Данные каждой постоянной таблицы функции (номер куска данных).
    pub(super) constant_arrays: std::collections::HashMap<ValueId, u32>,
    /// Целые и `boolean`-константы: биты значения. Такое значение не занимает ни регистра,
    /// ни ячейки — число подставляется прямо в команду.
    constants: Vec<Option<i64>>,
    /// Сравнения, которые слиты с ветвлением сразу за ними (`cmp` + `jcc`): их `boolean`
    /// нигде не хранится.
    pub(super) fused: Vec<bool>,
    /// Адреса элементов, которые нужны только чтению или записи сразу за ними: адрес не
    /// считается, команда памяти берёт `[данные + номер × размер]` (массив, номер, с
    /// проверкой ли границ).
    pub(super) folded: Vec<Option<(ValueId, ValueId, bool)>>,
    /// Произведения, которые выводит следующее за ними сложение (`scaled_products`):
    /// множимое и множитель.
    pub(super) scaled: Vec<Option<(ValueId, u8)>>,
    /// Дробные константы: метка их битов в таблице после кода функции (дробные команды
    /// берут число прямо из памяти, регистр константа не занимает).
    float_constants: std::collections::HashMap<ValueId, Label>,
    /// Векторы из одних дробных констант: метка и биты четырёх чисел в таблице функции.
    pub(super) vector_constants: std::collections::HashMap<ValueId, (Label, [u32; 4])>,
    /// Значения в меняемых вызовом регистрах, живущие через команду с вызовом (блок,
    /// номер команды): до команды — в свою ячейку, после — обратно.
    preserved: std::collections::HashMap<(usize, usize), Vec<ValueId>>,
    /// Значения из памяти с регистром на время цикла (`loop_registers`): по блокам — где
    /// они в этом блоке; блоки перед циклом читают их в регистр перед переходом; после
    /// команды с вызовом внутри цикла регистр читается снова.
    loop_places: Vec<Vec<(ValueId, LoopPlace)>>,
    entry_loads: Vec<Vec<(ValueId, LoopPlace)>>,
    loop_reloads: std::collections::HashMap<(usize, usize), Vec<(ValueId, LoopPlace)>>,
    /// Места текущего блока (`loop_places` выводимого блока).
    current_loop_places: Vec<(ValueId, LoopPlace)>,
    /// Флаги сейчас — от сравнения этих дробных (первое, второе); `None` — неизвестно.
    pub(super) float_flags: Option<(ValueId, ValueId)>,
    /// Куда на деле ведёт переход в каждый блок: пустой блок без параметров, чей переход
    /// ничего не пересылает, не выводится — переходы в него идут сразу дальше.
    forwarded: Vec<usize>,
    /// Живые на входе каждого блока (биты по номерам значений).
    live_in: Vec<Vec<u64>>,
    /// Сколько переходов ведёт в каждый блок.
    predecessor_counts: Vec<usize>,
    /// Рабочие регистры, которые пишет код каждого места (`clobbers`), и номер места входа
    /// каждого блока (как у раскладки).
    clobbers: Vec<u8>,
    block_starts: Vec<usize>,
    /// Записи рабочих регистров, которых нет в таблице: место и регистры.
    unexpected_writes: Vec<(usize, u8)>,
    /// Дыры в циклах (`loop_holes`): значения, которые блок пишет в свои ячейки перед
    /// переходом, и чтения на переходах (откуда, куда).
    hole_stores: Vec<Vec<ValueId>>,
    hole_reloads: std::collections::HashMap<(usize, usize), Vec<ValueId>>,
    /// Переходы ветвлений с чтениями: метка кусочка после функции (чтения и переход в
    /// цель).
    edge_stubs: std::collections::HashMap<(usize, usize), Label>,
}

impl<'a> FunctionGenerator<'a> {
    /// `extra_clobbers` — рабочие регистры, которые места пишут сверх таблицы (так их
    /// нашёл прошлый вывод этой функции).
    pub(super) fn new(
        program: &'a mut ProgramState,
        module: &'a Module,
        layout: &'a DataLayout,
        function: &'a Function,
        extra_clobbers: &[u8],
    ) -> GenerationResult<FunctionGenerator<'a>> {
        let classes = function
            .value_types
            .iter()
            .map(class_of)
            .collect::<GenerationResult<Vec<_>>>()?;
        let mut frame = plan_frame(module, layout, function, &classes)?;
        let mut constants = integer_constants(function, &classes);
        // Аргументы ядер и рисования передаются адресом ячейки: константе там нужна ячейка.
        for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
            if let Operation::GpuRun { arguments, .. } | Operation::GpuDraw { arguments, .. } =
                &instruction.operation
            {
                for argument in arguments {
                    constants[argument.0] = None;
                }
            }
        }
        let (fused, fused_reads) = fused_compares(function, &classes);
        let (folded, mut extra_operands) = folded_addresses(function, layout, &classes);
        for (place, values) in fused_reads {
            extra_operands.entry(place).or_default().extend(values);
        }
        let scaled = scaled_products(function, &classes, &constants);
        let excluded: Vec<bool> = (0..classes.len())
            .map(|value| {
                constants[value].is_some()
                    || fused[value]
                    || folded[value].is_some()
                    || scaled[value].is_some()
            })
            .collect();
        let mut clobbers = super::clobbers::position_clobbers(&super::clobbers::Inputs {
            function,
            layout,
            classes: &classes,
            constants: &constants,
            fused: &fused,
            folded: &folded,
            scaled: &scaled,
        });
        for (clobber, extra) in clobbers.iter_mut().zip(extra_clobbers) {
            *clobber |= extra;
        }
        let allocation = super::allocation::allocate_registers(
            function,
            &classes,
            &excluded,
            &clobbers,
            &extra_operands,
        );
        let mut block_starts = Vec::with_capacity(function.blocks.len());
        let mut start = 0;
        for block in &function.blocks {
            block_starts.push(start);
            start += 2 + block.instructions.len();
        }
        frame.registers = allocation.registers;
        frame.vector_registers = allocation.vector_registers;
        let preserved = allocation.preserved;
        let live_in = allocation.live_in;
        let hole_stores = allocation.hole_stores;
        let hole_reloads = allocation.hole_reloads;
        let mut predecessor_counts = vec![0usize; function.blocks.len()];
        for block in &function.blocks {
            for target in block.terminator.targets() {
                predecessor_counts[target.0] += 1;
            }
        }
        // Регистры на время циклов: по блокам — какие значения где, где читать при входе и
        // после вызовов.
        let mut loop_places = vec![Vec::new(); function.blocks.len()];
        let mut entry_loads = vec![Vec::new(); function.blocks.len()];
        let mut loop_reloads: std::collections::HashMap<(usize, usize), Vec<(ValueId, LoopPlace)>> =
            std::collections::HashMap::new();
        for assigned in &allocation.loop_registers {
            for places in &mut loop_places[assigned.first_block..=assigned.last_block] {
                places.push((assigned.value, assigned.place));
            }
            for entry in &assigned.entries {
                entry_loads[*entry].push((assigned.value, assigned.place));
            }
            for place in &assigned.reloads {
                loop_reloads
                    .entry(*place)
                    .or_default()
                    .push((assigned.value, assigned.place));
            }
        }
        let mut assembler = Assembler::new();
        let mut edge_stubs = std::collections::HashMap::new();
        let mut edges: Vec<(usize, usize)> = hole_reloads.keys().copied().collect();
        edges.sort_unstable();
        for (from, to) in edges {
            if matches!(function.blocks[from].terminator, Terminator::Branch { .. }) {
                edge_stubs.insert((from, to), assembler.new_label());
            }
        }
        let float_constants = (0..classes.len())
            .filter(|value| {
                constants[*value].is_some()
                    && matches!(classes[*value], ValueClass::Float32 | ValueClass::Float64)
            })
            .map(|value| (ValueId(value), assembler.new_label()))
            .collect();
        let mut vector_constants = std::collections::HashMap::new();
        for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
            let Operation::MakeVector { lanes } = &instruction.operation else {
                continue;
            };
            // Недостающие места — нули, как у сборки по местам.
            if lanes.is_empty()
                || lanes.len() > 4
                || !matches!(classes[instruction.result.0], ValueClass::Vector(_))
                || !lanes.iter().all(|lane| {
                    constants[lane.0].is_some() && classes[lane.0] == ValueClass::Float32
                })
            {
                continue;
            }
            let bits: [u32; 4] = std::array::from_fn(|lane| {
                lanes
                    .get(lane)
                    .and_then(|value| constants[value.0])
                    .unwrap_or(0) as u32
            });
            vector_constants.insert(instruction.result, (assembler.new_label(), bits));
        }
        let blocks = function
            .blocks
            .iter()
            .map(|_| assembler.new_label())
            .collect();
        Ok(FunctionGenerator {
            program,
            module,
            layout,
            function,
            assembler,
            classes,
            frame,
            blocks,
            traps: Vec::new(),
            call_sites: Vec::new(),
            position: None,
            constant_arrays: std::collections::HashMap::new(),
            constants,
            fused,
            folded,
            scaled,
            float_constants,
            vector_constants,
            preserved,
            loop_places,
            entry_loads,
            loop_reloads,
            current_loop_places: Vec::new(),
            float_flags: None,
            forwarded: Vec::new(),
            live_in,
            predecessor_counts,
            clobbers,
            block_starts,
            unexpected_writes: Vec::new(),
            hole_stores,
            hole_reloads,
            edge_stubs,
        })
    }

    /// Порядок вывода блоков: по номерам, но блок, в который ведёт только переход из
    /// только что выведенного, идёт сразу за ним (переход в него — провал без `jmp`:
    /// обратный переход цикла сразу за ветвлением, а не прыжок на него). Блоки-остановки
    /// (холодные) — в конце, чтобы горячий путь шёл подряд и не перепрыгивал через вызов
    /// остановки.
    fn block_order(&self, is_cold: &dyn Fn(usize) -> bool) -> Vec<usize> {
        let blocks = &self.function.blocks;
        let count = blocks.len();
        let emitted = |index: usize| self.forwarded[index] == index;
        // Куда на деле ведут переходы блока (через ступеньки) — кроме переходов с кусочком
        // чтений дыр: в них не провалиться.
        let successors = |index: usize| -> Vec<usize> {
            let targets = match &blocks[index].terminator {
                Terminator::Branch {
                    if_true, if_false, ..
                } => vec![*if_false, *if_true],
                terminator => terminator.targets(),
            };
            targets
                .into_iter()
                .filter(|target| !self.edge_stubs.contains_key(&(index, target.0)))
                .map(|target| self.forwarded[target.0])
                .collect()
        };
        let mut incoming = vec![0usize; count];
        for index in (0..count).filter(|index| emitted(*index)) {
            for target in blocks[index].terminator.targets() {
                incoming[self.forwarded[target.0]] += 1;
            }
        }
        let depth = super::allocation::loop_depths(self.function);
        let mut placed = vec![false; count];
        let mut order = Vec::with_capacity(count);
        for start in 0..count {
            if placed[start] || !emitted(start) || is_cold(start) {
                continue;
            }
            let mut current = start;
            loop {
                placed[current] = true;
                order.push(current);
                // Из подходящих — тот, что глубже в циклах (тело, а не выход), затем
                // раньше по номеру.
                let next = successors(current)
                    .into_iter()
                    .filter(|target| {
                        !placed[*target]
                            && *target != 0
                            && emitted(*target)
                            && !is_cold(*target)
                            && incoming[*target] == 1
                    })
                    .min_by_key(|target| (std::cmp::Reverse(depth[*target]), *target));
                match next {
                    Some(target) => current = target,
                    None => break,
                }
            }
        }
        order.extend((0..count).filter(|index| emitted(*index) && is_cold(*index)));
        order
    }

    /// Пишет значения с дырой в цикле в их ячейки (перед входом в цикл).
    fn store_hole_values(&mut self, index: usize) -> GenerationResult<()> {
        for value in self.hole_stores[index].clone() {
            if let Some(register) = self.frame.registers[value.0] {
                let home = self.spill_slot(value)?;
                self.assembler.store(Width::Quad, home, register);
            }
        }
        Ok(())
    }

    /// Читает значения с дырой в цикле из ячеек на выходе `(from, to)`.
    fn reload_hole_values(&mut self, from: usize, to: usize) -> GenerationResult<u8> {
        let Some(values) = self.hole_reloads.get(&(from, to)).cloned() else {
            return Ok(0);
        };
        let mut written = 0;
        for value in values {
            if let Some(register) = self.frame.registers[value.0] {
                let home = self.spill_slot(value)?;
                self.assembler.load(Width::Quad, register, home);
                written |= super::clobbers::scratch_bit(register);
            }
        }
        Ok(written)
    }

    /// Куда ведёт переход ветвления `from` → `to`: в кусочек с чтениями, если они есть.
    fn edge_label(&self, from: usize, to: BlockId) -> Label {
        match self.edge_stubs.get(&(from, to.0)) {
            Some(stub) => *stub,
            None => self.block_label(to),
        }
    }

    /// Рабочие регистры среди регистров значений.
    fn scratch_of_values(&self, values: impl IntoIterator<Item = ValueId>) -> u8 {
        values
            .into_iter()
            .filter_map(|value| self.frame.registers[value.0])
            .fold(0, |mask, register| {
                mask | super::clobbers::scratch_bit(register)
            })
    }

    /// Проверка таблицы: код места `position` с прошлой проверки писал только рабочие
    /// регистры из таблицы и регистры своих результатов (`results`).
    fn check_written(&mut self, position: usize, results: u8) {
        let written = super::clobbers::scratch_of_written(self.assembler.take_written());
        let unexpected = written & !self.clobbers[position] & !results;
        if unexpected != 0 {
            self.unexpected_writes.push((position, unexpected));
        }
    }

    /// Регистры, в которые переход в конце блока `index` пишет параметры (у ветвления —
    /// и пересылки обратного перехода цикла, которые стоят перед сравнением).
    fn terminator_results(&self, index: usize) -> u8 {
        let blocks = &self.function.blocks;
        let parameters_of = |target: BlockId| blocks[target.0].parameters.iter().copied();
        match &blocks[index].terminator {
            Terminator::Jump { target, .. } => self.scratch_of_values(parameters_of(*target)),
            Terminator::Branch {
                if_true, if_false, ..
            } => [if_true, if_false]
                .into_iter()
                .filter_map(|edge| match &blocks[edge.0].terminator {
                    Terminator::Jump { target, .. } => {
                        Some(self.scratch_of_values(parameters_of(*target)))
                    }
                    _ => None,
                })
                .fold(0, |mask, results| mask | results),
            _ => 0,
        }
    }

    /// Код функции и записи рабочих регистров, которых нет в таблице (место, регистры):
    /// если они есть, функцию надо вывести заново, добавив их в таблицу.
    pub(super) fn generate(mut self) -> GenerationResult<(Piece, Vec<(usize, u8)>)> {
        self.emit_prologue()?;
        self.assembler.take_written();
        self.forwarded = self.forwarding_targets();
        // Место в исходнике на входе каждого блока — по исходному порядку (остановка без
        // своего места сообщает место перед ней).
        let mut entry_positions = Vec::with_capacity(self.function.blocks.len());
        let mut position = None;
        for block in &self.function.blocks {
            entry_positions.push(position);
            for instruction in &block.instructions {
                position = instruction.position.or(position);
            }
            position = block.position.or(position);
        }
        // Порядок вывода: блоки-остановки (холодные) — в конце, чтобы горячий путь шёл
        // подряд и не перепрыгивал через вызов остановки.
        let blocks = &self.function.blocks;
        let is_cold = |index: usize| {
            index != 0
                && matches!(
                    blocks[index].terminator,
                    Terminator::Trap(_) | Terminator::Unreachable
                )
        };
        let order = self.block_order(&is_cold);
        for (place, &index) in order.iter().enumerate() {
            let block = &self.function.blocks[index];
            let next = order.get(place + 1).map(|later| self.blocks[*later]);
            self.position = entry_positions[index];
            self.current_loop_places = self.loop_places[index].clone();
            self.float_flags = None;
            self.assembler.bind(self.blocks[index]);
            for (number, instruction) in block.instructions.iter().enumerate() {
                if instruction.position.is_some() {
                    self.position = instruction.position;
                }
                let result = instruction.result.0;
                let position = self.block_starts[index] + 1 + number;
                if self.constants[result].is_some()
                    || self.fused[result]
                    || self.folded[result].is_some()
                    || self.scaled[result].is_some()
                {
                    self.check_written(position, 0);
                    continue;
                }
                // Флаги дробного сравнения переживают только следующее сравнение.
                if !matches!(instruction.operation, Operation::Compare { .. }) {
                    self.float_flags = None;
                }
                let preserved = self.preserved.get(&(index, number)).cloned();
                if let Some(values) = &preserved {
                    self.preserve_registers(values, true)?;
                }
                self.generate_operation(instruction.result, &instruction.operation)?;
                if let Some(values) = &preserved {
                    self.preserve_registers(values, false)?;
                }
                if let Some(places) = self.loop_reloads.get(&(index, number)).cloned() {
                    self.load_loop_places(&places)?;
                }
                let results = self.scratch_of_values([instruction.result]);
                self.check_written(position, results);
            }
            if block.position.is_some() {
                self.position = block.position;
            }
            // Переход в цикл: значения, которые там живут в регистрах, — в регистры
            // (`mov` флагов не трогает: слитое сравнение перехода идёт после).
            self.store_hole_values(index)?;
            let entering = self.entry_loads[index].clone();
            self.load_loop_places(&entering)?;
            let reloaded = self.generate_terminator(index, &block.terminator, next)?;
            // Перед переходом в цикл пишутся его регистры значений из памяти.
            let loaded = entering
                .iter()
                .filter_map(|(_, place)| match place {
                    LoopPlace::General(register) | LoopPlace::ArrayData(register) => {
                        Some(super::clobbers::scratch_bit(*register))
                    }
                    LoopPlace::Vector(_) => None,
                })
                .fold(0, |mask, bit| mask | bit);
            let results = self.terminator_results(index) | loaded | reloaded;
            self.check_written(
                self.block_starts[index] + 1 + block.instructions.len(),
                results,
            );
        }
        // Выходы из циклов с чтениями значений с дырой, затем остановки — в конце функции,
        // вне пути выполнения.
        self.emit_edge_stubs()?;
        for (label, trap, site) in std::mem::take(&mut self.traps) {
            self.assembler.bind(label);
            self.emit_trap_call(trap, site);
        }
        // Таблица дробных констант: по 8 байт (у `float32` — младшие 4).
        let mut float_constants: Vec<(ValueId, Label)> = self
            .float_constants
            .iter()
            .map(|(value, label)| (*value, *label))
            .collect();
        float_constants.sort_unstable_by_key(|(value, _)| value.0);
        if !float_constants.is_empty() {
            self.assembler.align(8, 0xCC);
        }
        for (value, label) in float_constants {
            self.assembler.bind(label);
            let bits = self.constants[value.0].unwrap_or(0);
            self.assembler.emit_bytes(&bits.to_le_bytes());
        }
        // Таблица векторных констант: по 16 байт, выровнено.
        let mut vector_constants: Vec<(ValueId, Label, [u32; 4])> = self
            .vector_constants
            .iter()
            .map(|(value, (label, bits))| (*value, *label, *bits))
            .collect();
        vector_constants.sort_unstable_by_key(|(value, _, _)| value.0);
        if !vector_constants.is_empty() {
            self.assembler.align(16, 0xCC);
        }
        for (_, label, bits) in vector_constants {
            self.assembler.bind(label);
            for lane in bits {
                self.assembler.emit_bytes(&lane.to_le_bytes());
            }
        }
        let code = self.assembler.finish()?;
        Ok((
            Piece {
                code,
                call_sites: self.call_sites,
            },
            self.unexpected_writes,
        ))
    }

    /// `push rbp; mov rbp, rsp; sub rsp, кадр` — с пробами стека, если кадр больше страницы.
    /// Потом в ячейки параметров блоков составного типа кладётся адрес их места.
    fn emit_prologue(&mut self) -> GenerationResult<()> {
        let assembler = &mut self.assembler;
        assembler.push(Register::Rbp);
        assembler.move_register(Width::Quad, Register::Rbp, Register::Rsp);
        let mut remaining = self.frame.size;
        while remaining > PAGE_SIZE {
            assembler.arithmetic_immediate(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rsp,
                PAGE_SIZE as i32,
            );
            assembler.arithmetic_immediate(
                ArithmeticOperation::Or,
                Width::Quad,
                Memory::at(Register::Rsp, 0),
                0,
            );
            remaining -= PAGE_SIZE;
        }
        if remaining > 0 {
            assembler.arithmetic_immediate(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rsp,
                remaining as i32,
            );
        }
        // Регистры значений принадлежат вызывающему: те, что меняет функция, сохраняются.
        for (number, register) in self.used_registers().into_iter().enumerate() {
            self.assembler.store(
                Width::Quad,
                Memory::at(
                    Register::Rbp,
                    self.frame.saved_registers + 8 * number as i32,
                ),
                register,
            );
        }
        // Параметры в регистрах — из места, куда их положил вызывающий.
        for parameter in &self.function.parameters {
            let Some(incoming) = self.frame.homes[parameter.0] else {
                continue;
            };
            let incoming = Memory::at(Register::Rbp, incoming);
            if let Some(register) = self.frame.registers[parameter.0] {
                self.assembler.load(Width::Quad, register, incoming);
            }
            if let Some(register) = self.frame.vector_registers[parameter.0] {
                self.assembler
                    .load_float(FloatKind::Double, register, incoming);
            }
        }
        // Ячейка параметра блока составного типа всегда указывает на его место (в регистре
        // адрес ставит каждый переход: регистр между переходами может быть занят другим).
        for block in self.function.blocks.iter().skip(1) {
            for parameter in &block.parameters {
                if self.classes[parameter.0] == ValueClass::Composite
                    && self.register_of(*parameter).is_none()
                {
                    self.set_home_to_storage(*parameter)?;
                }
            }
        }
        for (incoming, parameter) in self.frame.vector_parameters.clone() {
            self.assembler.load(
                Width::Quad,
                Register::Rax,
                Memory::at(Register::Rbp, incoming),
            );
            self.assembler
                .load_vector(VectorRegister(0), Memory::at(Register::Rax, 0));
            self.store_vector_value(parameter, VectorRegister(0))?;
        }
        Ok(())
    }

    /// Регистры значений, которые получила функция (по порядку; и на время циклов).
    fn used_registers(&self) -> Vec<Register> {
        super::allocation::ALLOCATABLE
            .iter()
            .copied()
            .filter(|register| {
                self.frame.registers.contains(&Some(*register))
                    || self.loop_places.iter().flatten().any(|(_, place)| {
                        *place == LoopPlace::General(*register)
                            || *place == LoopPlace::ArrayData(*register)
                    })
            })
            .collect()
    }

    /// Значения с регистром на время цикла — из ячеек в регистры.
    fn load_loop_places(&mut self, places: &[(ValueId, LoopPlace)]) -> GenerationResult<()> {
        for (value, place) in places {
            if let LoopPlace::ArrayData(register) = place {
                // Адрес данных — первое слово ручки массива.
                let handle = self.address_register(*value, *register)?;
                self.assembler
                    .load(Width::Quad, *register, Memory::at(handle, 0));
                continue;
            }
            // Дробная константа — из таблицы констант, остальное — из своей ячейки.
            let home = match self.float_constants.get(value) {
                Some(label) => Memory::label(*label),
                None => Memory::at(
                    Register::Rbp,
                    self.frame.homes[value.0]
                        .ok_or_else(|| format!("v{} has no cell to read in a loop", value.0))?,
                ),
            };
            match place {
                LoopPlace::General(register) => {
                    self.assembler.load(Width::Quad, *register, home);
                }
                LoopPlace::ArrayData(_) => {}
                LoopPlace::Vector(register) => {
                    if matches!(self.classes[value.0], ValueClass::Vector(_)) {
                        self.assembler.load_vector(*register, home);
                    } else {
                        self.assembler
                            .load_float(FloatKind::Double, *register, home);
                    }
                }
            }
        }
        Ok(())
    }

    fn emit_epilogue(&mut self) {
        for (number, register) in self.used_registers().into_iter().enumerate() {
            self.assembler.load(
                Width::Quad,
                register,
                Memory::at(
                    Register::Rbp,
                    self.frame.saved_registers + 8 * number as i32,
                ),
            );
        }
        self.assembler
            .move_register(Width::Quad, Register::Rsp, Register::Rbp);
        self.assembler.pop(Register::Rbp);
        self.assembler.return_from_function();
    }

    // ----- Ячейки и места -----

    /// Ячейка значения в памяти (у значения в регистре её нет — это ошибка генератора).
    pub(super) fn home(&self, value: ValueId) -> GenerationResult<Memory> {
        if let Some(label) = self.float_constants.get(&value) {
            return Ok(Memory::label(*label));
        }
        if self.constants[value.0].is_some() {
            return Err(format!("v{} is a constant, not in memory", value.0));
        }
        if self.frame.registers[value.0].is_some() || self.frame.vector_registers[value.0].is_some()
        {
            return Err(format!("v{} is in a register, not in memory", value.0));
        }
        // У значения с регистром на время цикла ячейка верна всегда (оно её не меняет).
        self.frame.homes[value.0]
            .map(|offset| Memory::at(Register::Rbp, offset))
            .ok_or_else(|| format!("v{} has no place", value.0))
    }

    /// Регистр значения, если оно в регистре.
    pub(super) fn register_of(&self, value: ValueId) -> Option<Register> {
        self.frame.registers[value.0].or_else(|| {
            self.current_loop_places
                .iter()
                .find_map(|(known, place)| match place {
                    LoopPlace::General(register) if *known == value => Some(*register),
                    _ => None,
                })
        })
    }

    /// Регистр с адресом данных массива, если он есть у массива в этом цикле.
    pub(super) fn array_data_register(&self, array: ValueId) -> Option<Register> {
        self.current_loop_places
            .iter()
            .find_map(|(known, place)| match place {
                LoopPlace::ArrayData(register) if *known == array => Some(*register),
                _ => None,
            })
    }

    /// Регистр с адресом-значением: его собственный или `scratch` (туда адрес загружается).
    pub(super) fn address_register(
        &mut self,
        value: ValueId,
        scratch: Register,
    ) -> GenerationResult<Register> {
        match self.register_of(value) {
            Some(register) => Ok(register),
            None => {
                self.load(scratch, value)?;
                Ok(scratch)
            }
        }
    }

    /// Запасная ячейка значения: у значения в памяти — его ячейка, у значения в регистре —
    /// место, куда его можно положить на время.
    pub(super) fn spill_slot(&self, value: ValueId) -> GenerationResult<Memory> {
        self.frame.homes[value.0]
            .map(|offset| Memory::at(Register::Rbp, offset))
            .ok_or_else(|| format!("v{} has no place", value.0))
    }

    /// Регистр SIMD дробного значения, если оно в регистре.
    pub(super) fn vector_register_of(&self, value: ValueId) -> Option<VectorRegister> {
        self.frame.vector_registers[value.0].or_else(|| {
            self.current_loop_places
                .iter()
                .find_map(|(known, place)| match place {
                    LoopPlace::Vector(register) if *known == value => Some(*register),
                    _ => None,
                })
        })
    }

    /// Дробное значение как операнд команды: регистр или ячейка.
    pub(super) fn float_operand(&self, value: ValueId) -> GenerationResult<VectorLocation> {
        Ok(match self.vector_register_of(value) {
            Some(register) => VectorLocation::Register(register),
            None => VectorLocation::Memory(self.home(value)?),
        })
    }

    /// Аргумент среды — 64 бита значения (из регистра или ячейки).
    pub(super) fn word_argument(&self, value: ValueId) -> GenerationResult<RuntimeArgument> {
        if let Some(bits) = self.constants[value.0] {
            return Ok(RuntimeArgument::Immediate(bits));
        }
        if let Some(register) = self.vector_register_of(value) {
            return Ok(RuntimeArgument::FloatBits(register));
        }
        Ok(match self.register_of(value) {
            Some(register) => RuntimeArgument::Register(register),
            None => RuntimeArgument::Word(self.home(value)?),
        })
    }

    /// Флаги по `boolean`: «не равно» — истина.
    pub(super) fn test_boolean(&mut self, value: ValueId) -> GenerationResult<()> {
        if let Some(bits) = self.constants[value.0] {
            // Без рабочего регистра: вызывающий уже держит в `rax` и `rcx` свои значения
            // (выбор `select`). `rsp` не ноль: `test` даёт «не равно», `cmp` с собой —
            // «равно».
            if bits != 0 {
                self.assembler
                    .test(Width::Quad, Register::Rsp, Register::Rsp);
            } else {
                self.assembler.arithmetic(
                    ArithmeticOperation::Compare,
                    Width::Quad,
                    Register::Rsp,
                    Register::Rsp,
                );
            }
            return Ok(());
        }
        match self.register_of(value) {
            Some(register) => self.assembler.test(Width::Quad, register, register),
            None => {
                let home = self.home(value)?;
                self.assembler.arithmetic_immediate(
                    ArithmeticOperation::Compare,
                    Width::Byte,
                    home,
                    0,
                );
            }
        }
        Ok(())
    }

    /// Число в значение (в регистр или ячейку).
    pub(super) fn store_immediate_value(
        &mut self,
        value: ValueId,
        bits: i64,
    ) -> GenerationResult<()> {
        if let Some(register) = self.vector_register_of(value) {
            self.assembler.move_immediate(Register::Rax, bits);
            self.assembler
                .move_to_vector(Width::Quad, register, Register::Rax);
            return Ok(());
        }
        if let Some(register) = self.register_of(value) {
            self.assembler.move_immediate(register, bits);
            return Ok(());
        }
        let home = self.home(value)?;
        match i32::try_from(bits) {
            Ok(short) => self.assembler.store_immediate(Width::Quad, home, short),
            Err(_) => {
                self.assembler.move_immediate(Register::Rax, bits);
                self.assembler.store(Width::Quad, home, Register::Rax);
            }
        }
        Ok(())
    }

    /// Флаги по `register` − значение (64 бита).
    pub(super) fn compare_with_value(
        &mut self,
        register: Register,
        value: ValueId,
    ) -> GenerationResult<()> {
        self.apply_operand(ArithmeticOperation::Compare, register, value)
    }

    /// Константа значения (биты), если оно — константа.
    pub(super) fn constant_of(&self, value: ValueId) -> Option<i64> {
        self.constants[value.0]
    }

    /// `op register, значение` (`add`, `sub`, `and`, `or`, `xor`, `cmp`): значение — числом
    /// в команде, регистром или ячейкой.
    pub(super) fn apply_operand(
        &mut self,
        operation: ArithmeticOperation,
        register: Register,
        value: ValueId,
    ) -> GenerationResult<()> {
        self.apply_operand_with_width(operation, Width::Quad, register, value)
    }

    /// То же шириной `width` (у ячейки — её младшие байты: число в ней расширено).
    pub(super) fn apply_operand_with_width(
        &mut self,
        operation: ArithmeticOperation,
        width: Width,
        register: Register,
        value: ValueId,
    ) -> GenerationResult<()> {
        if let Some(bits) = self.constants[value.0] {
            match i32::try_from(bits) {
                Ok(short) => {
                    self.assembler
                        .arithmetic_immediate(operation, width, register, short);
                }
                Err(_) => {
                    self.assembler.move_immediate(Register::R11, bits);
                    self.assembler
                        .arithmetic(operation, width, register, Register::R11);
                }
            }
            return Ok(());
        }
        match self.register_of(value) {
            Some(other) => self.assembler.arithmetic(operation, width, register, other),
            None => {
                let home = self.home(value)?;
                self.assembler
                    .arithmetic_from(operation, width, register, home);
            }
        }
        Ok(())
    }

    /// Место содержимого составного значения, созданного командой.
    pub(super) fn storage(&self, value: ValueId) -> GenerationResult<Memory> {
        self.frame.storage[value.0]
            .map(|offset| Memory::at(Register::Rbp, offset))
            .ok_or_else(|| format!("v{} has no storage", value.0))
    }

    /// Область одной команды (не меньше 64 байт).
    pub(super) fn operation_area(&self) -> Memory {
        Memory::at(Register::Rbp, self.frame.operation_area)
    }

    /// Рабочая ячейка номер `number` (0–3).
    pub(super) fn scratch(&self, number: i32) -> Memory {
        Memory::at(Register::Rbp, self.frame.scratch + 8 * number)
    }

    /// Ячейка значения указывает на его место: `lea rax, место; mov ячейка, rax`.
    pub(super) fn set_home_to_storage(&mut self, value: ValueId) -> GenerationResult<()> {
        let storage = self.storage(value)?;
        self.assembler.load_address(Register::Rax, storage);
        self.store(value, Register::Rax)
    }

    pub(super) fn load(&mut self, register: Register, value: ValueId) -> GenerationResult<()> {
        if let Some(bits) = self.constants[value.0] {
            self.assembler.move_immediate(register, bits);
            return Ok(());
        }
        if let Some(source) = self.register_of(value) {
            if source != register {
                self.assembler.move_register(Width::Quad, register, source);
            }
            return Ok(());
        }
        if let Some(source) = self.vector_register_of(value) {
            self.assembler
                .move_from_vector(Width::Quad, register, source);
            return Ok(());
        }
        let home = self.home(value)?;
        self.assembler.load(Width::Quad, register, home);
        Ok(())
    }

    pub(super) fn store(&mut self, value: ValueId, register: Register) -> GenerationResult<()> {
        if let Some(destination) = self.register_of(value) {
            if destination != register {
                self.assembler
                    .move_register(Width::Quad, destination, register);
            }
            return Ok(());
        }
        if let Some(destination) = self.vector_register_of(value) {
            self.assembler
                .move_to_vector(Width::Quad, destination, register);
            return Ok(());
        }
        let home = self.home(value)?;
        self.assembler.store(Width::Quad, home, register);
        Ok(())
    }

    pub(super) fn load_float(
        &mut self,
        kind: FloatKind,
        register: VectorRegister,
        value: ValueId,
    ) -> GenerationResult<()> {
        if let Some(source) = self.vector_register_of(value) {
            if source != register {
                self.assembler.move_vector(register, source);
            }
            return Ok(());
        }
        let home = self.home(value)?;
        self.assembler.load_float(kind, register, home);
        Ok(())
    }

    pub(super) fn store_float(
        &mut self,
        kind: FloatKind,
        value: ValueId,
        register: VectorRegister,
    ) -> GenerationResult<()> {
        if let Some(destination) = self.vector_register_of(value) {
            if destination != register {
                self.assembler.move_vector(destination, register);
            }
            return Ok(());
        }
        let home = self.home(value)?;
        self.assembler.store_float(kind, home, register);
        Ok(())
    }

    pub(super) fn type_layout(&self, value_type: &IrType) -> TypeLayout {
        self.layout.layout_of(value_type)
    }

    /// Расширяет младшие биты регистра до 64 по типу (знаком или нулями).
    pub(super) fn normalize(&mut self, register: Register, integer: IntegerType) {
        let width = Width::of_bits(integer.bits).expect("checked in class_of");
        if width == Width::Quad {
            return;
        }
        if integer.is_signed {
            self.assembler.sign_extend(width, register, register);
        } else {
            self.assembler.zero_extend(width, register, register);
        }
    }

    // ----- Остановки -----

    /// Остановка, если выполнено условие флагов.
    pub(super) fn trap_if(&mut self, condition: Condition, trap: RuntimeTrap) {
        let label = self.assembler.new_label();
        self.assembler.jump_if(condition, label);
        let site = self.program.site(self.position);
        self.traps.push((label, trap, site));
    }

    /// Вызов `flick_runtime_trap(код, место, кадр)`; не возвращается.
    fn emit_trap_call(&mut self, trap: RuntimeTrap, site: u32) {
        let registers = self.program.convention.integer_registers();
        self.assembler.move_immediate(registers[0], trap as i64);
        self.assembler.move_immediate(registers[1], i64::from(site));
        self.assembler
            .move_register(Width::Quad, registers[2], Register::Rbp);
        let handler = self.program.external(TRAP_HANDLER_NAME);
        self.assembler.call_indirect(Memory::symbol(handler, 0));
        self.assembler.undefined_instruction();
    }

    // ----- Команды -----

    fn generate_operation(
        &mut self,
        result: ValueId,
        operation: &Operation,
    ) -> GenerationResult<()> {
        match operation {
            Operation::Constant(constant) => self.generate_constant(result, constant),
            Operation::Unary { operator, operand } => {
                self.generate_unary(result, *operator, *operand)
            }
            Operation::Binary {
                operator,
                mode,
                left,
                right,
            } => self.generate_binary(result, *operator, *mode, *left, *right),
            Operation::Compare {
                comparison,
                left,
                right,
            } => self.generate_compare(result, *comparison, *left, *right),
            Operation::Convert { value, mode } => self.generate_conversion(result, *value, *mode),
            Operation::Math {
                function,
                arguments,
            } => self.generate_math(result, *function, arguments),
            Operation::Select {
                condition,
                if_true,
                if_false,
            } => {
                match self.classes[result.0] {
                    ValueClass::Unit => return Ok(()),
                    ValueClass::Vector(_) => {
                        return self.select_vector(result, *condition, *if_true, *if_false);
                    }
                    ValueClass::Float32 | ValueClass::Float64 => {
                        return self.select_floats(result, *condition, *if_true, *if_false);
                    }
                    _ => {}
                }
                // `boolean` с постоянной ветвью — логика без выбора: `c ? true : x` — это
                // `c | x`, `c ? x : false` — `c & x` (так выглядят `||` и `&&`).
                if self.classes[result.0] == ValueClass::Boolean {
                    let operation = match (self.constant_of(*if_true), self.constant_of(*if_false))
                    {
                        (Some(1), _) => Some((ArithmeticOperation::Or, *if_false)),
                        (_, Some(0)) => Some((ArithmeticOperation::And, *if_true)),
                        _ => None,
                    };
                    if let Some((operation, other)) = operation {
                        if self.fused[condition.0] {
                            let when_true = self.flags_of_fused(*condition)?;
                            self.assembler
                                .set_condition_to_register(when_true, Register::Rcx);
                            let target = match self.register_of(result) {
                                Some(register) => register,
                                None => Register::Rax,
                            };
                            self.load(target, other)?;
                            self.assembler.arithmetic(
                                operation,
                                Width::Quad,
                                target,
                                Register::Rcx,
                            );
                            return self.store(result, target);
                        }
                        // Условие — прямо из своего регистра или ячейки; результат не
                        // в регистре условия (его прочитали бы уже испорченным).
                        let target = match self.register_of(result) {
                            Some(register) if self.register_of(*condition) != Some(register) => {
                                register
                            }
                            _ => Register::Rax,
                        };
                        self.load(target, other)?;
                        self.apply_operand(operation, target, *condition)?;
                        return self.store(result, target);
                    }
                }
                // Слитое сравнение: флаги, затем `cmov` по его условию (пересылки флагов
                // не трогают).
                if self.fused[condition.0] {
                    let when_true = self.flags_of_fused(*condition)?;
                    let target = self.register_of(result).unwrap_or(Register::Rax);
                    // Значение уже в регистре — `cmov` прямо из него. Если в целевом лежит
                    // ветвь «да», переносится ветвь «нет» по обратному условию.
                    if self.register_of(*if_true) == Some(target) {
                        let source = match self.register_of(*if_false) {
                            Some(register) => register,
                            None => {
                                self.load(Register::Rcx, *if_false)?;
                                Register::Rcx
                            }
                        };
                        self.assembler.conditional_move(
                            when_true.opposite(),
                            Width::Quad,
                            target,
                            source,
                        );
                        return self.store(result, target);
                    }
                    self.load(target, *if_false)?;
                    let source = match self.register_of(*if_true) {
                        Some(register) => register,
                        None => {
                            self.load(Register::Rcx, *if_true)?;
                            Register::Rcx
                        }
                    };
                    self.assembler
                        .conditional_move(when_true, Width::Quad, target, source);
                    return self.store(result, target);
                }
                // У составных значений выбирается адрес — значения SSA не меняются.
                self.load(Register::Rax, *if_false)?;
                self.load(Register::Rcx, *if_true)?;
                self.test_boolean(*condition)?;
                self.assembler.conditional_move(
                    Condition::NotEqual,
                    Width::Quad,
                    Register::Rax,
                    Register::Rcx,
                );
                self.store(result, Register::Rax)
            }
            Operation::Call {
                function,
                arguments,
            } => self.generate_call(result, Callee::Direct(*function), arguments),
            Operation::CallIndirect { callee, arguments } => {
                self.generate_call(result, Callee::Indirect(*callee), arguments)
            }
            Operation::Print {
                value,
                fraction_digits,
                newline,
            } => self.generate_print(*value, *fraction_digits, *newline),
            // Отладочная отметка (`flick trace`): её записывает только интерпретатор,
            // машинный код исполняет программу без неё — вывод тот же.
            Operation::Trace { .. } => Ok(()),
            other => self.generate_value_operation(result, other),
        }
    }

    /// Вызов своей функции: аргументы — в область вызова, результат — из `rax` (составной —
    /// в своё место, адрес которого — первый скрытый аргумент).
    fn generate_call(
        &mut self,
        result: ValueId,
        callee: Callee,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let mut slot = 0;
        if self.classes[result.0] == ValueClass::Composite {
            let storage = self.storage(result)?;
            self.assembler.load_address(Register::Rax, storage);
            self.assembler
                .store(Width::Quad, Memory::at(Register::Rsp, 0), Register::Rax);
            slot += 1;
        }
        for argument in arguments {
            match self.classes[argument.0] {
                ValueClass::Unit => continue,
                // Вектор передаётся адресом своей ячейки.
                ValueClass::Vector(_) => {
                    let home = self.vector_source(*argument)?;
                    self.assembler.load_address(Register::Rax, home);
                }
                _ => self.load(Register::Rax, *argument)?,
            }
            self.assembler.store(
                Width::Quad,
                Memory::at(Register::Rsp, slot * 8),
                Register::Rax,
            );
            slot += 1;
        }
        let site = self.program.site(self.position);
        let start = match callee {
            Callee::Direct(function) => {
                let symbol = self.function_symbol(function)?;
                let start = self.assembler.position();
                self.assembler.call(symbol);
                start
            }
            Callee::Indirect(value) => {
                self.load(Register::Rax, value)?;
                let start = self.assembler.position();
                self.assembler.call_indirect(Register::Rax);
                start
            }
        };
        let end = self.assembler.position();
        self.call_sites.push((start, end, site));
        self.store_call_result(result)
    }

    /// Символ функции программы.
    pub(super) fn function_symbol(&self, function: FunctionId) -> GenerationResult<Symbol> {
        self.program
            .function_symbols
            .get(&function)
            .map(|number| Symbol::Function(*number))
            .ok_or_else(|| format!("function {} is not in the program", function.0))
    }

    /// Результат вызова своей функции: вектор — из `xmm0`, остальное — из `rax`.
    pub(super) fn store_call_result(&mut self, result: ValueId) -> GenerationResult<()> {
        match self.classes[result.0] {
            ValueClass::Unit => Ok(()),
            ValueClass::Vector(_) => self.store_vector_value(result, VectorRegister(0)),
            _ => self.store(result, Register::Rax),
        }
    }

    /// Вызов функции среды выполнения по соглашению системы. Результат — в `rax` или
    /// `xmm0`.
    pub(super) fn call_runtime(
        &mut self,
        name: &'static str,
        arguments: &[RuntimeArgument],
    ) -> GenerationResult<()> {
        let convention = self.program.convention;
        let integer_registers = convention.integer_registers();
        let float_count = convention.float_register_count();
        let windows = convention == super::SystemConvention::Windows;
        // Где каждый аргумент: регистр (целый или дробный) или место в стеке.
        enum Place {
            Integer(Register),
            Float(u8),
            Stack(i32),
        }
        let mut places = Vec::new();
        let (mut integers, mut floats, mut stack) = (0, 0, 0);
        for (position, argument) in arguments.iter().enumerate() {
            let place = if windows {
                if position < 4 {
                    if argument.is_float() {
                        Place::Float(position as u8)
                    } else {
                        Place::Integer(integer_registers[position])
                    }
                } else {
                    stack += 1;
                    Place::Stack(convention.shadow_space() + 8 * (stack - 1))
                }
            } else if argument.is_float() && floats < float_count {
                floats += 1;
                Place::Float(floats as u8 - 1)
            } else if !argument.is_float() && integers < integer_registers.len() {
                integers += 1;
                Place::Integer(integer_registers[integers - 1])
            } else {
                stack += 1;
                Place::Stack(8 * (stack - 1))
            };
            places.push(place);
        }
        let needed = convention.shadow_space() + 8 * stack;
        if needed as u32 > MINIMUM_CALL_AREA {
            return Err(format!("`{name}` takes too many arguments"));
        }
        // Сначала — в стек (через `rax`, он не аргумент ни в одной системе), потом — в регистры.
        for (argument, place) in arguments.iter().zip(&places) {
            if let Place::Stack(offset) = place {
                match argument {
                    RuntimeArgument::Word(memory)
                    | RuntimeArgument::Float32(memory)
                    | RuntimeArgument::Float64(memory) => {
                        self.assembler.load(Width::Quad, Register::Rax, *memory);
                    }
                    RuntimeArgument::Immediate(value) => {
                        self.assembler.move_immediate(Register::Rax, *value);
                    }
                    RuntimeArgument::Register(source) => {
                        self.assembler
                            .move_register(Width::Quad, Register::Rax, *source);
                    }
                    RuntimeArgument::FloatRegister(source) | RuntimeArgument::FloatBits(source) => {
                        self.assembler
                            .move_from_vector(Width::Quad, Register::Rax, *source);
                    }
                    RuntimeArgument::Address(memory) => {
                        self.assembler.load_address(Register::Rax, *memory);
                    }
                }
                self.assembler.store(
                    Width::Quad,
                    Memory::at(Register::Rsp, *offset),
                    Register::Rax,
                );
            }
        }
        for (argument, place) in arguments.iter().zip(&places) {
            match (argument, place) {
                (_, Place::Stack(_)) => {}
                (RuntimeArgument::Word(memory), Place::Integer(register)) => {
                    self.assembler.load(Width::Quad, *register, *memory);
                }
                (RuntimeArgument::Immediate(value), Place::Integer(register)) => {
                    self.assembler.move_immediate(*register, *value);
                }
                (RuntimeArgument::Register(source), Place::Integer(register)) => {
                    self.assembler
                        .move_register(Width::Quad, *register, *source);
                }
                (RuntimeArgument::FloatBits(source), Place::Integer(register)) => {
                    self.assembler
                        .move_from_vector(Width::Quad, *register, *source);
                }
                (RuntimeArgument::FloatRegister(source), Place::Float(number)) => {
                    self.assembler.move_vector(VectorRegister(*number), *source);
                }
                (RuntimeArgument::Address(memory), Place::Integer(register)) => {
                    self.assembler.load_address(*register, *memory);
                }
                (RuntimeArgument::Float32(memory), Place::Float(number)) => {
                    self.assembler
                        .load_float(FloatKind::Single, VectorRegister(*number), *memory);
                }
                (RuntimeArgument::Float64(memory), Place::Float(number)) => {
                    self.assembler
                        .load_float(FloatKind::Double, VectorRegister(*number), *memory);
                }
                _ => unreachable!("places follow the kind of each argument"),
            }
        }
        let function = self.program.external(name);
        self.assembler.call_indirect(Memory::symbol(function, 0));
        Ok(())
    }

    /// Аргумент среды из значения: дробные — в регистр SIMD, остальные — 8 байт ячейки.
    pub(super) fn value_argument(&self, value: ValueId) -> GenerationResult<RuntimeArgument> {
        if let Some(register) = self.vector_register_of(value) {
            return Ok(RuntimeArgument::FloatRegister(register));
        }
        Ok(match self.classes[value.0] {
            ValueClass::Float32 => RuntimeArgument::Float32(self.home(value)?),
            ValueClass::Float64 => RuntimeArgument::Float64(self.home(value)?),
            _ => self.word_argument(value)?,
        })
    }

    // ----- Переходы -----

    /// Сохраняет (`save`) значения из меняемых вызовом регистров в их ячейки или читает их
    /// обратно.
    fn preserve_registers(&mut self, values: &[ValueId], save: bool) -> GenerationResult<()> {
        for value in values {
            let home = Memory::at(
                Register::Rbp,
                self.frame.homes[value.0]
                    .ok_or_else(|| format!("v{} has no cell to keep it over a call", value.0))?,
            );
            if let Some(register) = self.frame.registers[value.0] {
                if save {
                    self.assembler.store(Width::Quad, home, register);
                } else {
                    self.assembler.load(Width::Quad, register, home);
                }
            } else if let Some(register) = self.frame.vector_registers[value.0] {
                let is_vector = matches!(self.classes[value.0], ValueClass::Vector(_));
                match (is_vector, save) {
                    (true, true) => self.assembler.store_vector(home, register),
                    (true, false) => self.assembler.load_vector(register, home),
                    (false, true) => self
                        .assembler
                        .store_float(FloatKind::Double, home, register),
                    (false, false) => self.assembler.load_float(FloatKind::Double, register, home),
                }
            }
        }
        Ok(())
    }

    /// Метка, куда на деле ведёт переход в блок (мимо пропущенных пустых блоков).
    fn block_label(&self, block: BlockId) -> Label {
        self.blocks[self.forwarded[block.0]]
    }

    /// Для каждого блока — куда на деле ведёт переход в него. Пустой блок (не первый, без
    /// параметров и команд), чей переход ничего не пересылает, — только ступенька: переход
    /// в него ведёт сразу в его цель (цепочки — до конца).
    fn forwarding_targets(&self) -> Vec<usize> {
        let blocks = &self.function.blocks;
        let step: Vec<Option<usize>> = blocks
            .iter()
            .enumerate()
            .map(|(index, block)| {
                let Terminator::Jump { target, arguments } = &block.terminator else {
                    return None;
                };
                let is_step = index != 0
                    && target.0 != index
                    && block.parameters.is_empty()
                    && block.instructions.is_empty()
                    // Вход в цикл читает значения в регистры цикла — блок не пустой; так же
                    // запись значений с дырой перед циклом и чтение после.
                    && self.entry_loads[index].is_empty()
                    && self.hole_stores[index].is_empty()
                    && !self.hole_reloads.contains_key(&(index, target.0))
                    && arguments.iter().zip(&blocks[target.0].parameters).all(
                        |(argument, parameter)| !self.argument_needs_move(*argument, *parameter),
                    );
                is_step.then_some(target.0)
            })
            .collect();
        (0..blocks.len())
            .map(|index| {
                let mut current = index;
                for _ in 0..blocks.len() {
                    match step[current] {
                        Some(target) => current = target,
                        None => return current,
                    }
                }
                // Замкнутая цепочка пустых блоков (бесконечный цикл) — выводится как есть.
                index
            })
            .collect()
    }

    /// Нужна ли пересылка аргумента перехода в параметр: не нужна, если это одно значение,
    /// значение без данных или простое значение уже в регистре параметра.
    /// Ветвление, одна ветвь которого — блок только с пересылками и переходом (обычно
    /// обратный переход цикла): пересылки можно сделать до сравнения, если они не пишут
    /// туда, где лежит что-то нужное другой ветви или самому сравнению. Ответ — ведёт ли
    /// туда «да», куда переход и что пересылается.
    fn hoistable_edge(
        &self,
        index: usize,
        condition: ValueId,
        if_true: BlockId,
        if_false: BlockId,
    ) -> Option<(bool, BlockId, Vec<ValueId>)> {
        let blocks = &self.function.blocks;
        for (edge, other, stays_when_true) in
            [(if_true, if_false, true), (if_false, if_true, false)]
        {
            let block = &blocks[edge.0];
            let Terminator::Jump { target, arguments } = &block.terminator else {
                continue;
            };
            let target_parameters = &blocks[target.0].parameters;
            // Только обратный переход (в начало цикла выше): пересылки выхода из цикла
            // внутрь цикла не переносятся — там их регистры могут держать значения цикла.
            let is_edge = edge != other
                && edge.0 != index
                && target.0 <= index
                && self.forwarded[edge.0] == edge.0
                && self.predecessor_counts[edge.0] == 1
                && block.parameters.is_empty()
                && block.instructions.is_empty()
                && self.entry_loads[edge.0].is_empty()
                && self.hole_stores[edge.0].is_empty()
                && !self.hole_reloads.contains_key(&(index, edge.0))
                && !self.hole_reloads.contains_key(&(edge.0, target.0))
                && arguments.len() == target_parameters.len();
            if !is_edge {
                continue;
            }
            // Что пишут пересылки (только простые значения в регистрах или ячейках).
            let mut written = Vec::new();
            for (argument, parameter) in arguments.iter().zip(target_parameters) {
                if !self.argument_needs_move(*argument, *parameter) {
                    continue;
                }
                if matches!(
                    self.classes[parameter.0],
                    ValueClass::Composite | ValueClass::Unit
                ) {
                    return None;
                }
                written.push(self.location_key(*parameter)?);
            }
            if written.is_empty() {
                continue;
            }
            // Сравнение читает свои значения после пересылок.
            let mut read = vec![condition];
            if self.fused[condition.0]
                && let Some(instruction) = blocks[index]
                    .instructions
                    .iter()
                    .find(|instruction| instruction.result == condition)
            {
                read.extend(instruction.operation.operands());
            }
            let clobbers = |value: ValueId| {
                self.location_key(value)
                    .is_some_and(|location| written.contains(&location))
            };
            if read.iter().any(|value| clobbers(*value)) {
                return None;
            }
            // Регистры цикла (значения и адреса данных массивов на время цикла) — живые.
            let is_clobbering_loop = self.current_loop_places.iter().any(|(_, place)| {
                let location = match place {
                    LoopPlace::General(register) | LoopPlace::ArrayData(register) => {
                        (0, i32::from(register.number()))
                    }
                    LoopPlace::Vector(register) => (1, i32::from(register.0)),
                };
                written.contains(&location)
            });
            if is_clobbering_loop {
                return None;
            }
            // Другая ветвь (и всё после неё) не видит того, что перезаписано. Если она —
            // пустые блоки без пересылок, её аргументы уже лежат на местах параметров
            // блока, куда она ведёт: и они не должны перезаписываться.
            // Значения с дырой, которые на этом выходе читаются из ячеек, перезаписывать
            // можно.
            let reloaded = self
                .hole_reloads
                .get(&(index, other.0))
                .map_or(&[][..], Vec::as_slice);
            let other = self.forwarded[other.0];
            let live = &self.live_in[other];
            let is_clobbering_other = (0..self.classes.len())
                .filter(|value| live[value / 64] & (1 << (value % 64)) != 0)
                .any(|value| !reloaded.contains(&ValueId(value)) && clobbers(ValueId(value)))
                || blocks[other]
                    .parameters
                    .iter()
                    .any(|parameter| clobbers(*parameter));
            if is_clobbering_other || !self.entry_loads[other].is_empty() {
                return None;
            }
            return Some((stays_when_true, *target, arguments.clone()));
        }
        None
    }

    fn argument_needs_move(&self, argument: ValueId, parameter: ValueId) -> bool {
        if argument == parameter || self.classes[parameter.0] == ValueClass::Unit {
            return false;
        }
        // Содержимое составных копируется всегда (место аргумента следующий проход цикла
        // перепишет).
        let same_register = self.classes[parameter.0] != ValueClass::Composite
            && matches!(
                (self.location_key(argument), self.location_key(parameter)),
                (Some((kind, place)), Some(other)) if kind < 2 && (kind, place) == other
            );
        !same_register
    }

    /// Ответ — рабочие регистры, в которые переход читает значения с дырой (выход из
    /// цикла).
    fn generate_terminator(
        &mut self,
        index: usize,
        terminator: &Terminator,
        next: Option<Label>,
    ) -> GenerationResult<u8> {
        // `next` — следующий выводимый блок: в него можно не прыгать, а провалиться.
        match terminator {
            Terminator::Jump { target, arguments } => {
                self.copy_block_arguments(*target, arguments)?;
                // Выход из цикла: значения с дырой — обратно в регистры (после пересылок:
                // те могли читать регистры цикла).
                let reloaded = self.reload_hole_values(index, target.0)?;
                let label = self.block_label(*target);
                if next != Some(label) {
                    self.assembler.jump(label);
                }
                return Ok(reloaded);
            }
            Terminator::Branch {
                condition,
                if_true,
                if_false,
            } => {
                // Пересылки обратного перехода цикла — до сравнения: один условный переход
                // назад вместо «выход, иначе пересылки и переход назад».
                if let Some((stays_when_true, header, arguments)) =
                    self.hoistable_edge(index, *condition, *if_true, *if_false)
                {
                    self.copy_block_arguments(header, &arguments)?;
                    let when_true = if self.fused[condition.0] {
                        self.fused_compare(index)?
                    } else {
                        self.test_boolean(*condition)?;
                        Condition::NotEqual
                    };
                    let (stay, other) = if stays_when_true {
                        (when_true, *if_false)
                    } else {
                        (when_true.opposite(), *if_true)
                    };
                    self.assembler.jump_if(stay, self.block_label(header));
                    let other = self.edge_label(index, other);
                    if next != Some(other) {
                        self.assembler.jump(other);
                    }
                    return Ok(0);
                }
                // Слитое сравнение — флаги прямо здесь; иначе — проверка `boolean`.
                let when_true = if self.fused[condition.0] {
                    self.fused_compare(index)?
                } else {
                    self.test_boolean(*condition)?;
                    Condition::NotEqual
                };
                let (if_true, if_false) = (
                    self.edge_label(index, *if_true),
                    self.edge_label(index, *if_false),
                );
                if next == Some(if_true) {
                    self.assembler.jump_if(when_true.opposite(), if_false);
                } else {
                    self.assembler.jump_if(when_true, if_true);
                    if next != Some(if_false) {
                        self.assembler.jump(if_false);
                    }
                }
            }
            Terminator::Return(value) => {
                match (value, self.frame.return_pointer) {
                    (Some(value), Some(pointer)) => {
                        // Составной результат — в место вызывающего; его адрес — в `rax`.
                        let size = self.type_layout(self.function.value_type(*value)).size;
                        self.load(Register::Rsi, *value)?;
                        self.assembler.load(
                            Width::Quad,
                            Register::Rdi,
                            Memory::at(Register::Rbp, pointer),
                        );
                        self.copy_memory(
                            Memory::at(Register::Rdi, 0),
                            Memory::at(Register::Rsi, 0),
                            size,
                        );
                        self.assembler.load(
                            Width::Quad,
                            Register::Rax,
                            Memory::at(Register::Rbp, pointer),
                        );
                    }
                    (Some(value), None) => match self.classes[value.0] {
                        ValueClass::Unit => {}
                        ValueClass::Vector(_) => {
                            self.load_vector_value(VectorRegister(0), *value)?;
                        }
                        _ => self.load(Register::Rax, *value)?,
                    },
                    _ => {}
                }
                self.emit_epilogue();
            }
            Terminator::Unreachable => {
                let site = self.program.site(self.position);
                self.emit_trap_call(RuntimeTrap::UnreachableReached, site);
            }
            Terminator::Trap(code) => {
                let trap = match code {
                    TrapCode::IterationLimitExceeded => RuntimeTrap::IterationLimitExceeded,
                    TrapCode::BitFieldOverflow => RuntimeTrap::BitFieldOverflow,
                    TrapCode::ExpectationFailed => RuntimeTrap::ExpectationFailed,
                    TrapCode::DeviceAccessOutOfBounds => RuntimeTrap::DeviceAccessOutOfBounds,
                    TrapCode::PointOutsideTexture => RuntimeTrap::PointOutsideTexture,
                    TrapCode::RegionFull => RuntimeTrap::RegionFull,
                    TrapCode::SplitLengthsDiffer => RuntimeTrap::SplitLengthsDiffer,
                };
                let site = self.program.site(self.position);
                self.emit_trap_call(trap, site);
            }
        }
        Ok(0)
    }

    /// Кусочки выходов из циклов с ветвлений: чтения значений с дырой и переход в цель.
    fn emit_edge_stubs(&mut self) -> GenerationResult<()> {
        let mut stubs: Vec<((usize, usize), Label)> = self
            .edge_stubs
            .iter()
            .map(|(edge, label)| (*edge, *label))
            .collect();
        stubs.sort_unstable_by_key(|(edge, _)| *edge);
        for ((from, to), label) in stubs {
            self.assembler.bind(label);
            self.reload_hole_values(from, to)?;
            let target = self.block_label(BlockId(to));
            self.assembler.jump(target);
        }
        Ok(())
    }

    /// Где значение: регистр, регистр SIMD, ячейка (константа — нигде).
    fn location_key(&self, value: ValueId) -> Option<(u8, i32)> {
        if let Some(register) = self.register_of(value) {
            return Some((0, i32::from(register.number())));
        }
        if let Some(register) = self.vector_register_of(value) {
            return Some((1, i32::from(register.0)));
        }
        if self.constants[value.0].is_some() {
            return None;
        }
        self.frame.homes[value.0].map(|offset| (2, offset))
    }

    /// Значение `source` — в значение `destination` (простое, одного класса).
    fn move_value(&mut self, destination: ValueId, source: ValueId) -> GenerationResult<()> {
        if let Some(register) = self.register_of(destination) {
            return self.load(register, source);
        }
        if let Some(target) = self.vector_register_of(destination) {
            if let Some(origin) = self.vector_register_of(source) {
                self.assembler.move_vector(target, origin);
                return Ok(());
            }
            // Дробная константа — прямо из таблицы констант (ноль — `vxorps`): без пересылки
            // через `rax` и перехода между целыми и дробными регистрами.
            if self.float_constants.contains_key(&source) {
                match (self.constants[source.0], self.classes[source.0]) {
                    (Some(0), _) => self.assembler.zero_vector(target),
                    (_, ValueClass::Float32) => {
                        self.load_float(FloatKind::Single, target, source)?;
                    }
                    _ => self.load_float(FloatKind::Double, target, source)?,
                }
                return Ok(());
            }
        }
        // Число из регистра — прямо в ячейку, без пересылки через `rax`.
        if let Some(origin) = self.register_of(source)
            && matches!(
                self.classes[source.0],
                ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address
            )
            && self.classes[destination.0] == self.classes[source.0]
        {
            return self.store(destination, origin);
        }
        self.load(Register::Rax, source)?;
        self.store(destination, Register::Rax)
    }

    /// Флаги слитого сравнения — последней команды блока (или предпоследней, если за ним
    /// `not`); ответ — условие «истина».
    fn fused_compare(&mut self, block: usize) -> GenerationResult<Condition> {
        let instructions = &self.function.blocks[block].instructions;
        let (compare, negated) = match instructions.last().map(|last| &last.operation) {
            Some(Operation::Unary { .. }) if instructions.len() >= 2 => {
                (&instructions[instructions.len() - 2].operation, true)
            }
            other => (other.ok_or("a fused compare is missing")?, false),
        };
        self.compare_flags(compare, negated)
    }

    /// Слитое сравнение, которое даёт `condition`.
    pub(super) fn fused_compare_of(&self, condition: ValueId) -> GenerationResult<Operation> {
        self.function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find(|instruction| instruction.result == condition)
            .map(|instruction| instruction.operation.clone())
            .ok_or_else(|| "a fused compare is missing".to_string())
    }

    /// Флаги слитого сравнения, которое даёт `condition` (для `select`).
    fn flags_of_fused(&mut self, condition: ValueId) -> GenerationResult<Condition> {
        let compare = self
            .function
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .find(|instruction| instruction.result == condition)
            .map(|instruction| &instruction.operation)
            .ok_or("a fused compare is missing")?;
        self.compare_flags(compare, false)
    }

    /// Флаги сравнения целых; ответ — условие «истина» (с `negated` — обратное).
    fn compare_flags(&mut self, compare: &Operation, negated: bool) -> GenerationResult<Condition> {
        let Operation::Compare {
            comparison,
            left,
            right,
        } = compare
        else {
            return Err("a fused compare is missing".to_string());
        };
        let (comparison, left, right) = (*comparison, *left, *right);
        if let ValueClass::Float32 | ValueClass::Float64 = self.classes[left.0] {
            let condition = self.compare_float_flags(comparison, left, right)?;
            return Ok(if negated {
                condition.opposite()
            } else {
                condition
            });
        }
        let is_signed =
            matches!(self.classes[left.0], ValueClass::Integer(integer) if integer.is_signed);
        let register = match self.register_of(left) {
            Some(register) => register,
            None => {
                self.load(Register::Rax, left)?;
                Register::Rax
            }
        };
        self.compare_with_value(register, right)?;
        let condition = super::numbers::integer_condition(comparison, is_signed);
        Ok(if negated {
            condition.opposite()
        } else {
            condition
        })
    }

    /// Аргументы перехода — в параметры блока, все сразу: сначала все читаются, потом все
    /// пишутся (иначе `jump b(y, x)` записал бы новое `x` раньше, чем прочитал старое).
    /// Простые значения идут через регистры; содержимое составных — через промежуточное
    /// место в своё место параметра (в ячейке параметра всегда адрес его места).
    fn copy_block_arguments(
        &mut self,
        target: BlockId,
        arguments: &[ValueId],
    ) -> GenerationResult<()> {
        let parameters = &self.function.blocks[target.0].parameters;
        let mut simple = Vec::new();
        let mut composite = Vec::new();
        let mut vectors = Vec::new();
        for (argument, parameter) in arguments.iter().zip(parameters) {
            if !self.argument_needs_move(*argument, *parameter) {
                continue;
            }
            match self.classes[parameter.0] {
                ValueClass::Composite => composite.push((*argument, *parameter)),
                ValueClass::Vector(_) => vectors.push((*argument, *parameter)),
                _ => simple.push((*argument, *parameter)),
            }
        }
        // Составные: сначала все — в промежуточное место, потом — в места параметров.
        let mut temporaries = Vec::new();
        let mut composite_registers = Vec::new();
        let mut offset = self.frame.jump_temporary;
        for (argument, parameter) in &composite {
            let size = self.type_layout(self.function.value_type(*parameter)).size;
            self.load(Register::Rsi, *argument)?;
            self.assembler
                .load_address(Register::Rdi, Memory::at(Register::Rbp, offset));
            self.copy_memory(
                Memory::at(Register::Rdi, 0),
                Memory::at(Register::Rsi, 0),
                size,
            );
            temporaries.push((offset, *parameter, size));
            offset += size.next_multiple_of(16) as i32;
        }
        for (temporary, parameter, size) in temporaries {
            self.assembler
                .load_address(Register::Rsi, Memory::at(Register::Rbp, temporary));
            let storage = self.storage(parameter)?;
            self.assembler.load_address(Register::Rdi, storage);
            self.copy_memory(
                Memory::at(Register::Rdi, 0),
                Memory::at(Register::Rsi, 0),
                size,
            );
            // Адрес места параметра — в его регистр после всех пересылок: регистр может
            // держать простой аргумент, который ещё не переслан.
            if self.register_of(parameter).is_some() {
                composite_registers.push(parameter);
            }
        }
        // Вектор из регистра в регистр — сразу, если регистр назначения не читает ни одна
        // оставшаяся пересылка (цепочки — с конца, как у простых).
        loop {
            let ready = vectors.iter().position(|(argument, parameter)| {
                let (Some(_), Some(destination)) = (
                    self.vector_register_of(*argument),
                    self.vector_register_of(*parameter),
                ) else {
                    return false;
                };
                let key = Some((1, i32::from(destination.0)));
                vectors
                    .iter()
                    .chain(&simple)
                    .all(|(other, _)| other == argument || self.location_key(*other) != key)
            });
            let Some(index) = ready else { break };
            let (argument, parameter) = vectors.remove(index);
            if let (Some(target), Some(origin)) = (
                self.vector_register_of(parameter),
                self.vector_register_of(argument),
            ) {
                self.assembler.move_vector(target, origin);
            }
        }
        // Остальные векторы — на время пересылок в стек (рабочие регистры SIMD нужны
        // пересылкам), в параметры — после.
        let vector_area = 16 * vectors.len() as i32;
        if !vectors.is_empty() {
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Subtract,
                Width::Quad,
                Register::Rsp,
                vector_area,
            );
            for (number, (argument, _)) in vectors.iter().enumerate() {
                self.load_vector_value(VectorRegister(0), *argument)?;
                self.assembler.store_vector(
                    Memory::at(Register::Rsp, 16 * number as i32),
                    VectorRegister(0),
                );
            }
        }
        self.move_simple_arguments(simple)?;
        if !vectors.is_empty() {
            for (number, (_, parameter)) in vectors.iter().enumerate() {
                self.assembler.load_vector(
                    VectorRegister(0),
                    Memory::at(Register::Rsp, 16 * number as i32),
                );
                self.store_vector_value(*parameter, VectorRegister(0))?;
            }
            self.assembler.arithmetic_immediate(
                ArithmeticOperation::Add,
                Width::Quad,
                Register::Rsp,
                vector_area,
            );
        }
        for parameter in composite_registers {
            let storage = self.storage(parameter)?;
            self.assembler.load_address(Register::Rdi, storage);
            self.store(parameter, Register::Rdi)?;
        }
        Ok(())
    }

    /// Пересылки простых аргументов перехода в параметры.
    fn move_simple_arguments(
        &mut self,
        mut simple: Vec<(ValueId, ValueId)>,
    ) -> GenerationResult<()> {
        // Пересылки по одной, пока есть такая, чьё назначение не читает ни одна оставшаяся
        // (цепочка `c <- b <- a` идёт с конца). Остаток — циклы — разом через рабочие.
        loop {
            let ready = simple.iter().position(|(_, parameter)| {
                self.location_key(*parameter).is_none_or(|destination| {
                    simple
                        .iter()
                        .all(|(argument, _)| self.location_key(*argument) != Some(destination))
                })
            });
            let Some(index) = ready else { break };
            let (argument, parameter) = simple.remove(index);
            self.move_value(parameter, argument)?;
        }
        if simple.is_empty() {
            return Ok(());
        }
        if simple.len() <= COPY_REGISTERS.len() {
            for ((argument, _), register) in simple.iter().zip(COPY_REGISTERS) {
                self.load(register, *argument)?;
            }
            for ((_, parameter), register) in simple.iter().zip(COPY_REGISTERS) {
                self.store(*parameter, register)?;
            }
        } else {
            for (argument, _) in &simple {
                match self.register_of(*argument) {
                    Some(register) => self.assembler.push(register),
                    // Константа или дробное в регистре SIMD — через `rax`.
                    None if self.constants[argument.0].is_some()
                        || self.vector_register_of(*argument).is_some() =>
                    {
                        self.load(Register::Rax, *argument)?;
                        self.assembler.push(Register::Rax);
                    }
                    None => {
                        let home = self.home(*argument)?;
                        self.assembler.push_memory(home);
                    }
                }
            }
            for (_, parameter) in simple.iter().rev() {
                match self.register_of(*parameter) {
                    Some(register) => self.assembler.pop(register),
                    None if self.vector_register_of(*parameter).is_some() => {
                        self.assembler.pop(Register::Rax);
                        self.store(*parameter, Register::Rax)?;
                    }
                    None => {
                        let home = self.home(*parameter)?;
                        self.assembler.pop_memory(home);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Биты целых и `boolean`-констант.
fn integer_constants(function: &Function, classes: &[ValueClass]) -> Vec<Option<i64>> {
    let mut constants = vec![None; classes.len()];
    for instruction in function.blocks.iter().flat_map(|block| &block.instructions) {
        let result = instruction.result.0;
        constants[result] = match (&instruction.operation, classes[result]) {
            (Operation::Constant(intermediate_representation::Constant::Boolean(value)), _) => {
                Some(i64::from(*value))
            }
            // Дробные константы — их биты (`float32` — в младших 32): в ячейку и в целый
            // регистр они пишутся числом, а дробные команды читают их из таблицы
            // констант функции (`float_constants`).
            (
                Operation::Constant(intermediate_representation::Constant::Float(value)),
                ValueClass::Float32,
            ) => Some(i64::from((*value as f32).to_bits())),
            (
                Operation::Constant(intermediate_representation::Constant::Float(value)),
                ValueClass::Float64,
            ) => Some(value.to_bits() as i64),
            (
                Operation::Constant(intermediate_representation::Constant::Integer(value)),
                ValueClass::Integer(integer),
            ) => {
                let wrapped = integer.wrap(*value);
                Some(if integer.bits == 64 && !integer.is_signed {
                    wrapped as u64 as i64
                } else {
                    wrapped as i64
                })
            }
            _ => None,
        };
    }
    constants
}

/// Сравнения целых, `boolean` и адресов, которые стоят последними в блоке и нужны только
/// его ветвлению.
/// Адреса элементов, которые читает или пишет только одна команда памяти того же блока
/// (простое значение, элемент в 1, 2, 4 или 8 байт): такой адрес сливается с ней. Адрес с
/// проверкой — только у следующей команды (проверка не переезжает через другие команды);
/// доказанный (`inside`) — и у более поздней: `values[hole] = values[child]` пишет прямо
/// в `[данные + hole·4]`. Тогда массив и номер читает эта команда — им нужно дожить до неё
/// (второй ответ: место команды → значения, которые она читает сверх своих операндов).
#[allow(clippy::type_complexity)]
fn folded_addresses(
    function: &Function,
    layout: &DataLayout,
    classes: &[ValueClass],
) -> (
    Vec<Option<(ValueId, ValueId, bool)>>,
    std::collections::HashMap<(usize, usize), Vec<ValueId>>,
) {
    let mut uses = vec![0usize; classes.len()];
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                uses[operand.0] += 1;
            }
        }
        for operand in block.terminator.operands() {
            uses[operand.0] += 1;
        }
    }
    let is_plain = |value: ValueId| {
        matches!(
            classes[value.0],
            ValueClass::Integer(_)
                | ValueClass::Boolean
                | ValueClass::Address
                | ValueClass::Float32
                | ValueClass::Float64
        )
    };
    let mut folded = vec![None; classes.len()];
    let mut extra_operands: std::collections::HashMap<(usize, usize), Vec<ValueId>> =
        std::collections::HashMap::new();
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (number, instruction) in block.instructions.iter().enumerate() {
            let (array, index, checked) = match &instruction.operation {
                Operation::ArrayElementAddress { array, index } => (*array, *index, true),
                Operation::ArrayElementAddressInside { array, index } => (*array, *index, false),
                _ => continue,
            };
            let address = instruction.result;
            if uses[address.0] != 1 {
                continue;
            }
            let IrType::Array(element_type) = function.value_type(array) else {
                continue;
            };
            if crate::encoding::Scale::of_size(layout.layout_of(element_type).size).is_none() {
                continue;
            }
            let Some(user) = (number + 1..block.instructions.len()).find(|later| {
                block.instructions[*later]
                    .operation
                    .operands()
                    .contains(&address)
            }) else {
                continue;
            };
            if checked && user != number + 1 {
                continue;
            }
            let fits = match &block.instructions[user].operation {
                Operation::Load { pointer } => {
                    *pointer == address && is_plain(block.instructions[user].result)
                }
                Operation::Store { pointer, value } => {
                    *pointer == address && *value != address && is_plain(*value)
                }
                _ => false,
            };
            if !fits {
                continue;
            }
            folded[address.0] = Some((array, index, checked));
            // Следующей команде продлевать не нужно: результат чтения может занять регистр
            // номера (адрес читается до записи ответа), а больше там никто не начинается.
            if user != number + 1 {
                extra_operands
                    .entry((block_index, user))
                    .or_default()
                    .extend([array, index]);
            }
        }
    }
    (folded, extra_operands)
}

/// Произведения 64-битного целого на 2, 4 или 8 без проверки переполнения, которые нужны
/// только следующему за ними сложению без проверки: сложение выводится одной `lea`
/// (`lea 1(x, x, 1)` для `2·x + 1`, `lea (y, x, 4)` для `4·x + y`), а произведение — нигде.
/// Ответ — множимое и множитель.
fn scaled_products(
    function: &Function,
    classes: &[ValueClass],
    constants: &[Option<i64>],
) -> Vec<Option<(ValueId, u8)>> {
    let mut uses = vec![0usize; classes.len()];
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                uses[operand.0] += 1;
            }
        }
        for operand in block.terminator.operands() {
            uses[operand.0] += 1;
        }
    }
    let is_wide = |value: ValueId| matches!(classes[value.0], ValueClass::Integer(integer) if integer.bits == 64);
    let mut scaled = vec![None; classes.len()];
    for block in &function.blocks {
        for pair in block.instructions.windows(2) {
            let Operation::Binary {
                operator: intermediate_representation::BinaryOperator::Multiply,
                mode: intermediate_representation::ArithmeticMode::Wrapping,
                left,
                right,
            } = &pair[0].operation
            else {
                continue;
            };
            let product = pair[0].result;
            let factor = |value: ValueId| {
                constants[value.0].and_then(|bits| match bits {
                    2 | 4 | 8 => Some(bits as u8),
                    _ => None,
                })
            };
            let (multiplicand, scale) = match (factor(*right), factor(*left)) {
                (Some(scale), _) if constants[left.0].is_none() => (*left, scale),
                (_, Some(scale)) if constants[right.0].is_none() => (*right, scale),
                _ => continue,
            };
            if uses[product.0] != 1 || !is_wide(product) {
                continue;
            }
            let Operation::Binary {
                operator: intermediate_representation::BinaryOperator::Add,
                mode: intermediate_representation::ArithmeticMode::Wrapping,
                left,
                right,
            } = &pair[1].operation
            else {
                continue;
            };
            let other = match (*left == product, *right == product) {
                (true, false) => *right,
                (false, true) => *left,
                _ => continue,
            };
            // С числом — только `2·x + c` (`lea c(x, x, 1)`): `lea c(, x, 4)` без основы
            // сборщик не умеет.
            let fits = match constants[other.0] {
                Some(bits) => scale == 2 && i32::try_from(bits).is_ok(),
                None => true,
            };
            if fits && is_wide(pair[1].result) {
                scaled[product.0] = Some((multiplicand, scale));
            }
        }
    }
    scaled
}

/// Второй ответ — что команда (блок, номер) читает сверх своих операндов: операнды
/// сравнения, слитого с несколькими `select`, читает каждый из них.
#[allow(clippy::type_complexity)]
fn fused_compares(
    function: &Function,
    classes: &[ValueClass],
) -> (
    Vec<bool>,
    std::collections::HashMap<(usize, usize), Vec<ValueId>>,
) {
    let mut uses = vec![0usize; classes.len()];
    for block in &function.blocks {
        for instruction in &block.instructions {
            for operand in instruction.operation.operands() {
                uses[operand.0] += 1;
            }
        }
        for operand in block.terminator.operands() {
            uses[operand.0] += 1;
        }
    }
    let mut fused = vec![false; classes.len()];
    let mut reads: std::collections::HashMap<(usize, usize), Vec<ValueId>> =
        std::collections::HashMap::new();
    let is_general = |class: ValueClass| {
        matches!(
            class,
            ValueClass::Integer(_)
                | ValueClass::Boolean
                | ValueClass::Address
                | ValueClass::Composite
        )
    };
    // Целое сравнение, которое нужно только условием `select` своего блока (одному не сразу
    // за ним или нескольким: выбор номера и выбор значения по нему): `cmp` + `cmov` у
    // каждого. Операнды сравнения доживают до последнего из них.
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (number, instruction) in block.instructions.iter().enumerate() {
            let Operation::Compare { left, right, .. } = &instruction.operation else {
                continue;
            };
            let condition = instruction.result;
            if uses[condition.0] == 0
                || !matches!(
                    classes[left.0],
                    ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address
                )
            {
                continue;
            }
            let users: Vec<usize> = (number + 1..block.instructions.len())
                .filter(|later| {
                    block.instructions[*later]
                        .operation
                        .operands()
                        .contains(&condition)
                })
                .collect();
            let are_selections = users.iter().all(|later| {
                let user = &block.instructions[*later];
                matches!(
                    user.operation,
                    Operation::Select { condition: chosen, if_true, if_false }
                        if chosen == condition && if_true != condition && if_false != condition
                ) && is_general(classes[user.result.0])
            });
            let count: usize = users
                .iter()
                .map(|later| {
                    block.instructions[*later]
                        .operation
                        .operands()
                        .iter()
                        .filter(|operand| **operand == condition)
                        .count()
                })
                .sum();
            if !are_selections || count != uses[condition.0] {
                continue;
            }
            fused[condition.0] = true;
            for later in users.into_iter().filter(|later| *later != number + 1) {
                reads
                    .entry((block_index, later))
                    .or_default()
                    .extend([*left, *right]);
            }
        }
    }
    // Сравнение, которое нужно только `select` сразу за ним: `cmp` + `cmov`.
    for block in &function.blocks {
        for pair in block.instructions.windows(2) {
            if let (
                Operation::Compare { left, .. },
                Operation::Select {
                    condition,
                    if_true,
                    if_false,
                },
            ) = (&pair[0].operation, &pair[1].operation)
                && *condition == pair[0].result
                && uses[condition.0] == 1
                && *if_true != *condition
                && *if_false != *condition
                && matches!(
                    classes[left.0],
                    ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address
                )
                && matches!(
                    classes[pair[1].result.0],
                    ValueClass::Integer(_)
                        | ValueClass::Boolean
                        | ValueClass::Address
                        | ValueClass::Composite
                )
            {
                fused[condition.0] = true;
            }
            // Дробные: `vcmpss` + `vblendvps` (маска вместо флагов).
            if let (
                Operation::Compare { left, .. },
                Operation::Select {
                    condition,
                    if_true,
                    if_false,
                },
            ) = (&pair[0].operation, &pair[1].operation)
                && *condition == pair[0].result
                && uses[condition.0] == 1
                && *if_true != *condition
                && *if_false != *condition
                && matches!(classes[left.0], ValueClass::Float32 | ValueClass::Float64)
                && matches!(
                    classes[pair[1].result.0],
                    ValueClass::Float32 | ValueClass::Float64
                )
            {
                fused[condition.0] = true;
            }
        }
    }
    for block in &function.blocks {
        let Terminator::Branch { condition, .. } = &block.terminator else {
            continue;
        };
        let Some(last) = block.instructions.last() else {
            continue;
        };
        if uses[condition.0] != 1 || last.result != *condition {
            continue;
        }
        // `branch (not (a < b))` — то же сравнение с обратным условием.
        let (compare, negation) = match &last.operation {
            Operation::Unary {
                operator: intermediate_representation::UnaryOperator::LogicalNot,
                operand,
            } if uses[operand.0] == 1 && block.instructions.len() >= 2 => {
                let before = &block.instructions[block.instructions.len() - 2];
                if before.result != *operand {
                    continue;
                }
                (before, Some(*condition))
            }
            _ => (last, None),
        };
        // Дробные — только порядок (`<`, `>`, `<=`, `>=`): одно условие флагов, NaN даёт
        // «ложь» (а с `not` — «истину», как и положено).
        if let Operation::Compare {
            left, comparison, ..
        } = &compare.operation
            && match classes[left.0] {
                ValueClass::Integer(_) | ValueClass::Boolean | ValueClass::Address => true,
                ValueClass::Float32 | ValueClass::Float64 => {
                    !matches!(comparison, Comparison::Equal | Comparison::NotEqual)
                }
                _ => false,
            }
        {
            fused[compare.result.0] = true;
            if let Some(negation) = negation {
                fused[negation.0] = true;
            }
        }
    }
    (fused, reads)
}

/// Раскладывает кадр: ячейки значений, места составных значений, промежуточное место
/// переходов, рабочие ячейки и область вызова.
fn plan_frame(
    module: &Module,
    layout: &DataLayout,
    function: &Function,
    classes: &[ValueClass],
) -> GenerationResult<Frame> {
    let mut used: u32 = 0;
    let mut allocate = |size: u64, alignment: u64| -> i32 {
        let alignment = alignment.clamp(1, 16) as u32;
        used = (used + size.max(1) as u32).next_multiple_of(alignment);
        -(used as i32)
    };
    let mut homes = vec![None; classes.len()];
    let mut storage = vec![None; classes.len()];
    // Параметры лежат там, куда их положил вызывающий; составной результат — скрытый
    // первый аргумент.
    let mut incoming = 16;
    let return_pointer = if class_of(&function.return_type)? == ValueClass::Composite {
        incoming += 8;
        Some(16)
    } else {
        None
    };
    let mut vector_incoming = Vec::new();
    for parameter in &function.parameters {
        match classes[parameter.0] {
            ValueClass::Unit => {}
            ValueClass::Vector(_) => {
                vector_incoming.push((*parameter, incoming));
                incoming += 8;
            }
            _ => {
                homes[parameter.0] = Some(incoming);
                incoming += 8;
            }
        }
    }
    for (index, class) in classes.iter().enumerate() {
        match class {
            ValueClass::Unit => {}
            _ if homes[index].is_some() => {}
            ValueClass::Vector(_) => homes[index] = Some(allocate(16, 16)),
            _ => homes[index] = Some(allocate(8, 8)),
        }
    }
    let vector_parameters = vector_incoming
        .iter()
        .map(|(parameter, incoming)| (*incoming, *parameter))
        .collect();
    // Места составных значений.
    let mut call_area = MINIMUM_CALL_AREA;
    let mut jump_temporary_size = 0;
    for block in function.blocks.iter().skip(1) {
        for parameter in &block.parameters {
            if classes[parameter.0] == ValueClass::Composite {
                let type_layout = layout.layout_of(function.value_type(*parameter));
                storage[parameter.0] = Some(allocate(type_layout.size, type_layout.alignment));
            }
        }
    }
    for block in &function.blocks {
        for instruction in &block.instructions {
            let result = instruction.result;
            let needs = match &instruction.operation {
                // Адрес внутри другого значения или выбор из двух — своего места не нужно.
                Operation::ExtractField { .. }
                | Operation::ExtractVariantField { .. }
                | Operation::Select { .. }
                | Operation::PointerCast { .. } => None,
                Operation::StackSlot { slot_type } => Some(slot_type.clone()),
                _ if classes[result.0] == ValueClass::Composite => {
                    Some(function.value_type(result).clone())
                }
                _ => None,
            };
            if let Some(needed_type) = needs {
                let type_layout = layout.layout_of(&needed_type);
                storage[result.0] = Some(allocate(type_layout.size, type_layout.alignment));
            }
            if let Operation::Call { arguments, .. } | Operation::CallIndirect { arguments, .. } =
                &instruction.operation
            {
                call_area = call_area.max(8 * (arguments.len() as u32 + 1));
            }
        }
        if let Terminator::Jump { target, .. } = &block.terminator {
            let size: u64 = function.blocks[target.0]
                .parameters
                .iter()
                .filter(|parameter| classes[parameter.0] == ValueClass::Composite)
                .map(|parameter| {
                    layout
                        .layout_of(function.value_type(*parameter))
                        .size
                        .next_multiple_of(16)
                })
                .sum();
            jump_temporary_size = jump_temporary_size.max(size);
        }
    }
    let jump_temporary = allocate(jump_temporary_size, 16);
    let operation_area_size = function
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .map(|instruction| match &instruction.operation {
            Operation::GpuRun { arguments, .. } | Operation::GpuDraw { arguments, .. } => {
                8 * arguments.len() as u64
            }
            Operation::Parallel { calls } => calls
                .iter()
                .map(|call| 16 + 16 * call.arguments.len() as u64)
                .sum(),
            _ => 0,
        })
        .fold(64, u64::max);
    let operation_area = allocate(operation_area_size, 16);
    let saved_registers = allocate(8 * super::allocation::ALLOCATABLE.len() as u64, 8);
    let scratch = allocate(8 * SCRATCH_SLOTS as u64, 16);
    let _ = module;
    let size = (used + call_area).next_multiple_of(16);
    Ok(Frame {
        homes,
        storage,
        jump_temporary,
        scratch,
        operation_area,
        registers: Vec::new(),
        vector_registers: Vec::new(),
        saved_registers,
        return_pointer,
        vector_parameters,
        size,
    })
}
