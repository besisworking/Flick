//! Регистры устройств (`hardware-access-v1.md`): `registers`, `DeviceRegisters<R>`, чтение,
//! запись и изменение битовых полей.
//!
//! ```text
//! let controller = NvmeControllerRegisters.At(address)      // регистры по адресу
//! let status = controller.controllerStatus.Read()           // одно чтение регистра
//! if (status.ready) { ... }                                 // битовое поле — boolean
//! controller.controllerConfiguration.Modify(enable: true)  // чтение, замена полей, запись
//! controller.interruptMask.Write(vector: 3)                 // запись: остальные биты — нули
//! controller.doorbell.WriteValue(tail)                      // запись всего числа
//! ```
//!
//! Правила:
//! - работа с регистрами — только внутри `hardware { ... }`;
//! - `read_only` нельзя писать; `write_only` нельзя читать; `write_one_to_clear` нельзя
//!   изменять через `Modify` (чтение-запись сбросила бы все взведённые биты);
//! - регистр — не значение: его нельзя сохранить в переменную, только читать и писать;
//! - число, записанное в поле `bits a..b`, должно помещаться в поле: литерал проверяется
//!   при компиляции, остальное — при выполнении (иначе остановка программы).

use diagnostics::codes;
use name_resolution::SymbolId;
use source_files::Span;
use syntax_tree::{Argument, BitPosition, Name, RegisterAccess, RegistersDeclaration};

use crate::checker::{Checker, Signature};
use crate::expressions::is_untyped_literal;
use crate::literals::parse_integer;
use crate::types::{Primitive, Type};

/// Имя поля прочитанного значения, под которым видно всё число регистра.
pub const WHOLE_REGISTER_FIELD: &str = "value";

/// Регистр блока `registers`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterInfo {
    pub name: String,
    pub access: Option<RegisterAccess>,
    /// Беззнаковое целое: ширина обращения к памяти.
    pub value_type: Primitive,
    /// Смещение от начала блока в байтах.
    pub offset: u64,
    pub fields: Vec<BitFieldInfo>,
}

/// Битовое поле: биты `first..=last`. Поле из одного бита (`bit ready at 0`) — `boolean`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitFieldInfo {
    pub name: String,
    pub first: u32,
    pub last: u32,
    pub is_flag: bool,
}

impl BitFieldInfo {
    pub fn width(&self) -> u32 {
        self.last - self.first + 1
    }
}

/// Что делают с регистром.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterOperation {
    Read,
    Write,
    Modify,
    WriteValue,
}

impl RegisterOperation {
    pub fn from_name(name: &str) -> Option<RegisterOperation> {
        Some(match name {
            "Read" => RegisterOperation::Read,
            "Write" => RegisterOperation::Write,
            "Modify" => RegisterOperation::Modify,
            "WriteValue" => RegisterOperation::WriteValue,
            _ => return None,
        })
    }
}

impl Checker<'_> {
    /// Запоминает регистры блока: их нужно знать до проверки тел функций. Ошибки описания
    /// сообщает `check_registers`; здесь неверные регистры и поля просто пропускаются.
    pub(crate) fn collect_registers(
        &mut self,
        symbol: SymbolId,
        declaration: &RegistersDeclaration,
    ) {
        let mut registers = Vec::new();
        for register in &declaration.registers {
            let value_type = match self.lower_type(&register.type_reference) {
                Type::Primitive(primitive)
                    if primitive.is_unsigned_integer() && primitive != Primitive::Index =>
                {
                    primitive
                }
                _ => Primitive::UInt64,
            };
            let width = value_type.bit_width().unwrap_or(64);
            let fields = register
                .fields
                .iter()
                .filter_map(|field| {
                    let (first, last, is_flag) = match &field.position {
                        BitPosition::Single(bit) => (bit, bit, true),
                        BitPosition::Range { first, last } => (first, last, false),
                    };
                    let first = u32::try_from(parse_integer(&first.text)?).ok()?;
                    let last = u32::try_from(parse_integer(&last.text)?).ok()?;
                    (first <= last && last < width).then(|| BitFieldInfo {
                        name: field.name.text.clone(),
                        first,
                        last,
                        is_flag,
                    })
                })
                .collect();
            registers.push(RegisterInfo {
                name: register.name.text.clone(),
                access: register.access,
                value_type,
                offset: parse_integer(&register.offset.text)
                    .and_then(|offset| u64::try_from(offset).ok())
                    .unwrap_or(0),
                fields,
            });
        }
        self.registers.insert(symbol, registers);
    }

    /// `NvmeControllerRegisters.At(address)`: регистры блока по адресу в памяти.
    pub(crate) fn registers_at_signature(&self, block: SymbolId) -> Option<Signature> {
        Some(Signature {
            inferred_parameters: Vec::new(),
            explicit_parameters: Vec::new(),
            receiver: None,
            parameters: vec![crate::checker::FieldInfo::new(
                Some("address".to_string()),
                Type::Primitive(Primitive::UInt64),
            )],
            return_type: self.device_registers_of(block)?,
        })
    }

    pub(crate) fn device_registers_of(&self, block: SymbolId) -> Option<Type> {
        Some(Type::Named {
            symbol: self.library.device_registers?,
            arguments: vec![Type::Named {
                symbol: block,
                arguments: Vec::new(),
            }],
        })
    }

    /// Блок регистров, если `value_type` — `DeviceRegisters<R>`.
    pub(crate) fn device_registers_block(&self, value_type: &Type) -> Option<SymbolId> {
        match value_type {
            Type::Named { symbol, arguments } if Some(*symbol) == self.library.device_registers => {
                match arguments.first()? {
                    Type::Named { symbol, .. } => Some(*symbol),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Номер регистра `name` в блоке.
    pub(crate) fn register_index(&self, block: SymbolId, name: &str) -> Option<usize> {
        self.registers
            .get(&block)?
            .iter()
            .position(|register| register.name == name)
    }

    /// Сообщает, если регистры используются вне блока `hardware`.
    pub(crate) fn require_hardware_block(&mut self, span: Span) {
        if self.hardware_depth == 0 {
            self.error(
                codes::HARDWARE_ACCESS,
                span,
                "device registers, device memory and ports can only be used inside `hardware`"
                    .to_string(),
                Some("wrap the access: `hardware { ... }`".to_string()),
            );
        }
    }

    /// `controller.controllerStatus` без вызова: регистр — не значение.
    pub(crate) fn register_used_as_value(&mut self, block: SymbolId, member: &Name) -> Type {
        let block_name = self.symbol_name(block).to_string();
        if self.register_index(block, &member.text).is_some() {
            self.error(codes::WRONG_KIND_OF_NAME,
                member.span,
                format!("`{}` is a device register, not a value", member.text),
                Some(
                    "read it with `.Read()` or write it with `.Write(...)`, `.Modify(...)`, `.WriteValue(...)`"
                    .to_string(),
                ),
            );
        } else {
            let names: Vec<String> = self
                .registers
                .get(&block)
                .into_iter()
                .flatten()
                .map(|register| register.name.clone())
                .collect();
            let help = crate::expressions::most_similar(&member.text, &names)
                .map(|similar| format!("did you mean `{similar}`?"));
            self.error(
                codes::UNKNOWN_MEMBER,
                member.span,
                format!("`{block_name}` has no register `{}`", member.text),
                help,
            );
        }
        Type::Error
    }

    /// Вызов `.Read()`, `.Write(...)`, `.Modify(...)` или `.WriteValue(...)` у регистра
    /// `register_name` блока `block` (`controller.controllerStatus.Read()`).
    pub(crate) fn register_call(
        &mut self,
        block: SymbolId,
        register_name: &Name,
        method: &Name,
        arguments: &[Argument],
        span: Span,
    ) -> Type {
        let Some(register_index) = self.register_index(block, &register_name.text) else {
            self.register_used_as_value(block, register_name);
            self.check_loose_arguments(arguments);
            return Type::Error;
        };
        self.require_hardware_block(span);
        let register = self.registers[&block][register_index].clone();
        let Some(operation) = RegisterOperation::from_name(&method.text) else {
            self.error(
                codes::UNKNOWN_MEMBER,
                method.span,
                format!("a device register has no method `{}`", method.text),
                Some("use `Read`, `Write`, `Modify` or `WriteValue`".to_string()),
            );
            self.check_loose_arguments(arguments);
            return Type::Error;
        };

        let access_error = match (operation, register.access) {
            (
                RegisterOperation::Write
                | RegisterOperation::Modify
                | RegisterOperation::WriteValue,
                Some(RegisterAccess::ReadOnly),
            ) => Some("it is `read_only`"),
            (
                RegisterOperation::Read | RegisterOperation::Modify,
                Some(RegisterAccess::WriteOnly),
            ) => Some("it is `write_only`"),
            (RegisterOperation::Modify, Some(RegisterAccess::WriteOneToClear)) => Some(
                "it is `write_one_to_clear`: reading and writing back would clear every set bit",
            ),
            _ => None,
        };
        if let Some(reason) = access_error {
            let help = (operation == RegisterOperation::Modify
                && register.access == Some(RegisterAccess::WriteOneToClear))
            .then(|| "write only the bits to clear: `.Write(flag: true)`".to_string());
            self.error(
                codes::HARDWARE_ACCESS,
                method.span,
                format!(
                    "cannot `{}` the register `{}`: {reason}",
                    method.text, register.name
                ),
                help,
            );
        }

        let register_type = Type::Primitive(register.value_type);
        match operation {
            RegisterOperation::Read => {
                if !arguments.is_empty() {
                    self.error(
                        codes::HARDWARE_ACCESS,
                        span,
                        "`Read` takes no values".to_string(),
                        None,
                    );
                    self.check_loose_arguments(arguments);
                }
                Type::RegisterValue {
                    block,
                    register: register_index,
                }
            }
            RegisterOperation::WriteValue => {
                match arguments {
                    [argument] if argument.name.is_none() => {
                        self.check_expression_against(&argument.value, &register_type);
                    }
                    _ => {
                        self.error(
                            codes::HARDWARE_ACCESS,
                            span,
                            "`WriteValue` takes one value without a name".to_string(),
                            None,
                        );
                        self.check_loose_arguments(arguments);
                    }
                }
                Type::void()
            }
            RegisterOperation::Write | RegisterOperation::Modify => {
                self.check_bit_field_arguments(&register, arguments, span, operation);
                Type::void()
            }
        }
    }

    /// Аргументы `Write` и `Modify` — битовые поля по именам, каждое не больше одного раза.
    fn check_bit_field_arguments(
        &mut self,
        register: &crate::registers::RegisterInfo,
        arguments: &[Argument],
        span: Span,
        operation: RegisterOperation,
    ) {
        if operation == RegisterOperation::Modify && arguments.is_empty() {
            self.error(
                codes::HARDWARE_ACCESS,
                span,
                "`Modify` needs at least one bit field to change".to_string(),
                None,
            );
        }
        let mut seen: Vec<&str> = Vec::new();
        for argument in arguments {
            let Some(name) = &argument.name else {
                self.error(
                    codes::HARDWARE_ACCESS,
                    argument.value.span,
                    "bit fields are written by name: `.Write(enable: true)`".to_string(),
                    Some("to write the whole number use `.WriteValue(number)`".to_string()),
                );
                self.check_expression(&argument.value, None);
                continue;
            };
            let Some(field) = register.fields.iter().find(|field| field.name == name.text) else {
                let names: Vec<String> = register
                    .fields
                    .iter()
                    .map(|field| field.name.clone())
                    .collect();
                let help = crate::expressions::most_similar(&name.text, &names)
                    .map(|similar| format!("did you mean `{similar}`?"));
                self.error(
                    codes::UNKNOWN_MEMBER,
                    name.span,
                    format!(
                        "register `{}` has no bit field `{}`",
                        register.name, name.text
                    ),
                    help,
                );
                self.check_expression(&argument.value, None);
                continue;
            };
            if seen.contains(&field.name.as_str()) {
                self.error(
                    codes::HARDWARE_ACCESS,
                    name.span,
                    format!("bit field `{}` is given twice", field.name),
                    None,
                );
            }
            seen.push(&field.name);
            if field.is_flag {
                self.check_expression_against(&argument.value, &Type::boolean());
                continue;
            }
            let register_type = Type::Primitive(register.value_type);
            self.check_expression_against(&argument.value, &register_type);
            if is_untyped_literal(&argument.value)
                && let syntax_tree::ExpressionKind::IntegerLiteral(literal) = &argument.value.kind
                && let Some(value) = parse_integer(literal)
                && value >> field.width() != 0
            {
                self.error(
                    codes::NUMBER_OUT_OF_RANGE,
                    argument.value.span,
                    format!(
                        "{} does not fit the {}-bit field `{}`",
                        literal,
                        field.width(),
                        field.name
                    ),
                    Some(format!(
                        "`{}` holds 0..{}",
                        field.name,
                        (1u128 << field.width()) - 1
                    )),
                );
            }
        }
    }

    /// Поле прочитанного значения регистра: битовое поле или `value` — всё число.
    pub(crate) fn register_value_field(
        &mut self,
        block: SymbolId,
        register_index: usize,
        member: &Name,
    ) -> Type {
        let Some(register) = self
            .registers
            .get(&block)
            .and_then(|registers| registers.get(register_index))
            .cloned()
        else {
            return Type::Error;
        };
        if member.text == WHOLE_REGISTER_FIELD {
            return Type::Primitive(register.value_type);
        }
        if let Some(field) = register
            .fields
            .iter()
            .find(|field| field.name == member.text)
        {
            return if field.is_flag {
                Type::boolean()
            } else {
                Type::Primitive(register.value_type)
            };
        }
        let mut names: Vec<String> = register
            .fields
            .iter()
            .map(|field| field.name.clone())
            .collect();
        names.push(WHOLE_REGISTER_FIELD.to_string());
        let help = crate::expressions::most_similar(&member.text, &names)
            .map(|similar| format!("did you mean `{similar}`?"));
        self.error(
            codes::UNKNOWN_MEMBER,
            member.span,
            format!(
                "register `{}` has no bit field `{}`",
                register.name, member.text
            ),
            help,
        );
        Type::Error
    }
}
