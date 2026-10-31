//! Удобная сборка функции: новые блоки, новые значения, команды в текущий блок.

use crate::{
    Block, BlockId, Construct, Function, Instruction, IrType, Operation, Terminator, ValueId,
};

pub struct FunctionBuilder {
    function: Function,
    current: BlockId,
    /// Место текста, которое сейчас переводится: его получают новые команды и переходы.
    pub position: Option<crate::SourcePosition>,
    /// Закрыт ли текущий блок переходом. Команды после закрытия попадают в новый,
    /// недостижимый блок — так проще собирать код после `return`.
    is_terminated: Vec<bool>,
}

impl FunctionBuilder {
    /// Функция с входным блоком, параметры которого — параметры функции.
    pub fn new(name: String, parameter_types: Vec<IrType>, return_type: IrType) -> Self {
        let mut builder = FunctionBuilder {
            function: Function {
                name,
                parameters: Vec::new(),
                return_type,
                blocks: Vec::new(),
                value_types: Vec::new(),
                constructs: Vec::new(),
            },
            current: BlockId(0),
            is_terminated: Vec::new(),
            position: None,
        };
        let entry = builder.create_block();
        builder.current = entry;
        for parameter_type in parameter_types {
            let value = builder.add_block_parameter(entry, parameter_type);
            builder.function.parameters.push(value);
        }
        builder
    }

    pub fn finish(mut self) -> Function {
        // Незакрытые блоки (например, после `return` в середине) никуда не ведут.
        for (index, is_terminated) in self.is_terminated.iter().enumerate() {
            if !is_terminated {
                self.function.blocks[index].terminator = Terminator::Unreachable;
            }
        }
        self.function
    }

    pub fn parameters(&self) -> &[ValueId] {
        &self.function.parameters
    }

    pub fn return_type(&self) -> &IrType {
        &self.function.return_type
    }

    pub fn value_type(&self, value: ValueId) -> &IrType {
        &self.function.value_types[value.0]
    }

    fn new_value(&mut self, value_type: IrType) -> ValueId {
        self.function.value_types.push(value_type);
        ValueId(self.function.value_types.len() - 1)
    }

    pub fn create_block(&mut self) -> BlockId {
        self.function.blocks.push(Block {
            parameters: Vec::new(),
            instructions: Vec::new(),
            terminator: Terminator::Unreachable,
            position: None,
        });
        self.is_terminated.push(false);
        BlockId(self.function.blocks.len() - 1)
    }

    pub fn add_block_parameter(&mut self, block: BlockId, value_type: IrType) -> ValueId {
        let value = self.new_value(value_type);
        self.function.blocks[block.0].parameters.push(value);
        value
    }

    pub fn switch_to(&mut self, block: BlockId) {
        self.current = block;
    }

    pub fn current_block(&self) -> BlockId {
        self.current
    }

    /// Закрыт ли текущий блок (после `return`, `break`...).
    pub fn is_current_terminated(&self) -> bool {
        self.is_terminated[self.current.0]
    }

    /// Добавляет команду в текущий блок и возвращает её значение.
    pub fn append(&mut self, operation: Operation, result_type: IrType) -> ValueId {
        if self.is_current_terminated() {
            let unreachable = self.create_block();
            self.current = unreachable;
        }
        let result = self.new_value(result_type);
        self.function.blocks[self.current.0]
            .instructions
            .push(Instruction {
                result,
                operation,
                position: self.position,
            });
        result
    }

    /// Закрывает текущий блок переходом. Если блок уже закрыт, переход не нужен.
    pub fn terminate(&mut self, terminator: Terminator) {
        if self.is_current_terminated() {
            return;
        }
        self.function.blocks[self.current.0].terminator = terminator;
        self.function.blocks[self.current.0].position = self.position;
        self.is_terminated[self.current.0] = true;
    }

    pub fn jump(&mut self, target: BlockId, arguments: Vec<ValueId>) {
        self.terminate(Terminator::Jump { target, arguments });
    }

    /// Условный переход, ветки которого сходятся в `merge` (развилка «если»).
    pub fn branch(
        &mut self,
        condition: ValueId,
        if_true: BlockId,
        if_false: BlockId,
        merge: BlockId,
    ) {
        if self.is_current_terminated() {
            return;
        }
        let header = self.current;
        self.terminate(Terminator::Branch {
            condition,
            if_true,
            if_false,
        });
        self.function
            .constructs
            .push((header, Construct::Selection { merge }));
    }

    /// Вход в цикл: текущий блок становится заголовком цикла и переходит в `body`.
    pub fn enter_loop(&mut self, body: BlockId, merge: BlockId, continue_target: BlockId) {
        if self.is_current_terminated() {
            return;
        }
        let header = self.current;
        self.jump(body, Vec::new());
        self.function.constructs.push((
            header,
            Construct::Loop {
                merge,
                continue_target,
            },
        ));
    }
}
