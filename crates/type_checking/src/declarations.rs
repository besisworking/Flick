//! Сбор сигнатур объявлений и перевод записей типов (`Array<Projectile>`) в типы компилятора.

use diagnostics::codes;
use std::collections::HashSet;

use name_resolution::{Resolution, SymbolId, SymbolKind};
use source_files::{FileId, Span};
use syntax_tree::{
    BitPosition, EffectKind, ExtendDeclaration, FunctionDeclaration, FunctionKind, Item, ItemKind,
    Name, RegistersDeclaration, TypeParameterDeclaration, TypeReference,
};

use crate::checker::{AliasState, Checker, FieldInfo, Signature, VariantInfo};
use crate::literals::parse_integer;
use crate::types::{
    Contract, FunctionEffects, FunctionType, Primitive, Type, TypeParameter, normalized_passing,
};

impl<'a> Checker<'a> {
    pub(crate) fn collect_declarations(&mut self) {
        let files = self.files;

        // Сначала все объявления и их параметры типа: дальше любые типы можно переводить
        // в любом порядке, ведь известно, сколько аргументов ждёт каждый тип.
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                let Some((name, type_parameters)) = name_and_type_parameters(item) else {
                    continue;
                };
                let Some(symbol) = self.symbol_at(name.span) else {
                    continue;
                };
                self.items.insert(symbol, (FileId(index), item));
                if matches!(&item.kind, ItemKind::Struct(declaration) if declaration.is_resource)
                    || matches!(&item.kind, ItemKind::Enum(declaration) if declaration.is_resource)
                {
                    self.resource_types.insert(symbol);
                }
                if matches!(&item.kind, ItemKind::Contract(declaration) if declaration.is_resource)
                {
                    self.resource_contracts.insert(symbol);
                }
                self.type_parameter_counts
                    .insert(symbol, type_parameters.len());
                self.register_type_parameters(symbol, type_parameters, false);
            }
        }

        // Блоки `extend`: параметры типа (`T` в `extend Box<T>`) и методы. Нужны все типы,
        // поэтому отдельным проходом.
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                if let ItemKind::Extend(declaration) = &item.kind {
                    self.register_extend(declaration, FileId(index));
                }
                // Методы контракта со своими параметрами типа: `T Pick<Comparable T>(…)`.
                if let ItemKind::Contract(declaration) = &item.kind {
                    for function in &declaration.methods {
                        let Some(method_symbol) = self.symbol_at(function.name.span) else {
                            continue;
                        };
                        self.type_parameter_counts
                            .insert(method_symbol, function.type_parameters.len());
                        self.register_type_parameters(
                            method_symbol,
                            &function.type_parameters,
                            false,
                        );
                    }
                }
            }
        }

        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                self.collect_signature(item);
            }
        }

        self.check_fulfillments(files);
        self.check_resource_declarations(files);
        self.register_cleanup_declarations(files);
        self.register_operator_methods(files);
        self.check_kernel_declarations(files);
        self.reject_distinct_cycles();
        self.reject_infinite_types();
    }

    /// `kernel(64) function void Scale(GpuThread thread, ...)`: функция верхнего уровня без
    /// результата; первый параметр — `GpuThread`, дальше массивы `GpuArray<T>` (`shared` —
    /// читать, `exclusive` — писать свой элемент) и значения.
    fn check_kernel_declarations(&mut self, files: &[name_resolution::ProgramFile]) {
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(function) => {
                        if let Some(kernel) = &function.kernel {
                            self.check_kernel_declaration(function, kernel);
                        }
                        if let Some(shader) = &function.shader {
                            self.check_shader_declaration(function, shader);
                        }
                    }
                    ItemKind::Extend(declaration) => {
                        for method in &declaration.methods {
                            let ItemKind::Function(function) = &method.kind else {
                                continue;
                            };
                            let span = function
                                .kernel
                                .as_ref()
                                .map(|kernel| kernel.span)
                                .or(function.shader.as_ref().map(|shader| shader.span));
                            if let Some(span) = span {
                                self.error(
                                    codes::KERNEL_DECLARATION,
                                    span,
                                    "kernels and shaders are functions, not methods".to_string(),
                                    Some("declare it outside `extend`".to_string()),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// `vertex function Point Project(Vertex vertex, ...)` и `fragment function
    /// vector4_float32 Shade(Point point, ...)`: первый параметр — структура входов (числа
    /// 32 бита и векторы), остальные — значения на весь рисунок. Вершинный шейдер даёт
    /// структуру с полем `vector4_float32 position` (место на экране) и данными для пикселей,
    /// пиксельный — цвет.
    fn check_shader_declaration(
        &mut self,
        function: &syntax_tree::FunctionDeclaration,
        shader: &syntax_tree::ShaderDeclaration,
    ) {
        let Some(symbol) = self.symbol_at(function.name.span) else {
            return;
        };
        let Some(signature) = self.functions.get(&symbol).cloned() else {
            return;
        };
        let name = &function.name.text;
        let word = shader.stage.keyword();
        if function.kind != syntax_tree::FunctionKind::Function
            || !function.type_parameters.is_empty()
        {
            self.error(
                codes::SHADER_DECLARATION,
                function.name.span,
                format!("{word} shader `{name}` must be a plain function without type parameters"),
                None,
            );
        }
        for effect in &function.effects {
            if effect.kind != syntax_tree::EffectKind::Realtime {
                self.error(
                    codes::SHADER_DECLARATION,
                    effect.span,
                    format!("a shader cannot be `{}`", effect.kind.keyword()),
                    Some(
                        "shader code is `realtime`: it runs on the GPU in bounded time".to_string(),
                    ),
                );
            }
        }
        match (function.parameters.first(), signature.parameters.first()) {
            (Some(parameter), Some(info))
                if parameter.passing.is_none() && self.is_shader_interface(&info.field_type) => {}
            _ => self.error(codes::SHADER_DECLARATION,
                function.name.span,
                format!(
                    "the first parameter of {word} shader `{name}` is a struct of 32-bit numbers and vectors: its inputs"
                ),
                Some(match shader.stage {
                    syntax_tree::ShaderStage::Vertex => {
                        "for example `Vertex vertex` with `vector3_float32 position` and `vector3_float32 normal`".to_string()
                    }
                    syntax_tree::ShaderStage::Fragment => {
                        "use the struct the vertex shader returns".to_string()
                    }
                }),
            ),
        }
        // `vertex(instance: unit)`: второй параметр — данные копии (как вход вершины).
        let mut first_value = 1;
        if let Some(instance) = &shader.instance {
            let second = function.parameters.get(1).zip(signature.parameters.get(1));
            match second {
                Some((parameter, info))
                    if parameter.name.text == instance.text
                        && parameter.passing.is_none()
                        && self.is_shader_interface(&info.field_type) =>
                {
                    first_value = 2;
                    self.instanced_shaders.insert(symbol);
                }
                _ => self.error(codes::SHADER_DECLARATION,
                    instance.span,
                    format!(
                        "`instance: {}` names the second parameter of vertex shader `{name}`: a struct of 32-bit numbers and vectors, the data of one copy",
                        instance.text
                    ),
                    Some("for example `vertex(instance: unit) function Painted Place(Corner corner, Unit unit)`".to_string()),
                ),
            }
        }
        for (parameter, info) in function
            .parameters
            .iter()
            .zip(&signature.parameters)
            .skip(first_value)
        {
            let passing_fits = matches!(
                parameter.passing,
                None | Some(syntax_tree::PassingMode::Shared)
            );
            // Текстуру и массив видеокарты шейдер только читает.
            let is_resource = matches!(self.underlying(&info.field_type),
                Type::Named { symbol, .. } if self.resource_types.contains(&symbol))
                && !self.is_gpu_texture(&info.field_type)
                && self.gpu_array_element(&info.field_type).is_none();
            if !passing_fits || is_resource {
                self.error(codes::SHADER_DECLARATION,
                    parameter.span,
                    format!(
                        "shader parameter `{}` is a value for the whole drawing: a plain or `shared` value (or a `shared GpuTexture` or `GpuArray`), not a resource",
                        parameter.name.text
                    ),
                    Some("the same value reaches every vertex and pixel of the drawing".to_string()),
                );
            }
        }
        let returns = &signature.return_type;
        let fits = match shader.stage {
            syntax_tree::ShaderStage::Vertex => {
                self.is_shader_interface(returns) && self.has_position_field(returns)
            }
            syntax_tree::ShaderStage::Fragment => {
                matches!(
                    self.underlying(returns),
                    Type::Primitive(Primitive::Vector4Float32)
                )
            }
        };
        if !fits {
            let message = match shader.stage {
                syntax_tree::ShaderStage::Vertex => format!(
                    "vertex shader `{name}` returns a struct with `vector4_float32 position` (the place on the screen) and the data for pixels"
                ),
                syntax_tree::ShaderStage::Fragment => {
                    format!("fragment shader `{name}` returns the color: `vector4_float32`")
                }
            };
            self.error(codes::SHADER_DECLARATION, function.name.span, message, None);
        }
        self.shaders.insert(symbol, shader.stage);
    }

    /// Структура, поля которой видеокарта передаёт между стадиями: числа 32 бита и векторы.
    fn is_shader_interface(&self, value_type: &Type) -> bool {
        let Type::Named { symbol, arguments } = self.underlying(value_type) else {
            return false;
        };
        if self.resource_types.contains(&symbol) || !arguments.is_empty() {
            return false;
        }
        let Some(fields) = self.struct_fields.get(&symbol) else {
            return false;
        };
        !fields.is_empty()
            && fields.iter().all(|field| {
                matches!(
                    self.underlying(&field.field_type),
                    Type::Primitive(
                        Primitive::Int32
                            | Primitive::UInt32
                            | Primitive::Float32
                            | Primitive::Vector2Float32
                            | Primitive::Vector3Float32
                            | Primitive::Vector4Float32
                    )
                )
            })
    }

    fn has_position_field(&self, value_type: &Type) -> bool {
        let Type::Named { symbol, .. } = self.underlying(value_type) else {
            return false;
        };
        self.struct_fields.get(&symbol).is_some_and(|fields| {
            fields.iter().any(|field| {
                field.name.as_deref() == Some("position")
                    && matches!(
                        self.underlying(&field.field_type),
                        Type::Primitive(Primitive::Vector4Float32)
                    )
            })
        })
    }

    fn check_kernel_declaration(
        &mut self,
        function: &syntax_tree::FunctionDeclaration,
        kernel: &syntax_tree::KernelDeclaration,
    ) {
        let Some(symbol) = self.symbol_at(function.name.span) else {
            return;
        };
        let Some(signature) = self.functions.get(&symbol).cloned() else {
            return;
        };
        let name = &function.name.text;
        let threads: u64 = kernel
            .group_size
            .iter()
            .map(|size| u64::from(*size))
            .product();
        if threads > 1024 {
            self.error(
                codes::INVALID_KERNEL_GROUP,
                kernel.span,
                format!("a group of {threads} threads is too large: at most 1024"),
                Some("1024 threads per group is what every Vulkan GPU supports".to_string()),
            );
        }
        if function.kind != syntax_tree::FunctionKind::Function
            || !function.type_parameters.is_empty()
            || !signature.return_type.is_void()
        {
            self.error(
                codes::KERNEL_DECLARATION,
                function.name.span,
                format!("kernel `{name}` must be a `function void` without type parameters"),
                Some("a kernel writes its results into `GpuArray` parameters".to_string()),
            );
        }
        for effect in &function.effects {
            if effect.kind != syntax_tree::EffectKind::Realtime {
                self.error(
                    codes::KERNEL_DECLARATION,
                    effect.span,
                    format!("a kernel cannot be `{}`", effect.kind.keyword()),
                    Some(
                        "kernel code is `realtime`: it runs on the GPU in bounded time".to_string(),
                    ),
                );
            }
        }
        let is_thread = |checker: &Self, value_type: &Type| {
            matches!(checker.underlying(value_type), Type::Named { symbol, .. }
                if Some(symbol) == checker.library.gpu_thread)
        };
        match (function.parameters.first(), signature.parameters.first()) {
            (Some(parameter), Some(info))
                if parameter.passing.is_none() && is_thread(self, &info.field_type) => {}
            _ => self.error(
                codes::KERNEL_DECLARATION,
                function.name.span,
                format!("the first parameter of kernel `{name}` is `GpuThread thread`"),
                Some("it tells each thread which element is its own".to_string()),
            ),
        }
        for (parameter, info) in function
            .parameters
            .iter()
            .zip(&signature.parameters)
            .skip(1)
        {
            let is_array = self.gpu_array_element(&info.field_type).is_some()
                || self.is_gpu_texture(&info.field_type);
            if let Some(element) = self.gpu_atomic_array_element(&info.field_type) {
                if !matches!(
                    parameter.passing,
                    None | Some(syntax_tree::PassingMode::Shared)
                ) {
                    self.error(codes::KERNEL_DECLARATION,
                        parameter.span,
                        format!(
                            "kernel parameter `{}` is a `GpuArrayAtomic`, so it is `shared`",
                            parameter.name.text
                        ),
                        Some(
                            "all threads change its elements together, each operation is indivisible"
                                .to_string(),
                        ),
                    );
                }
                if !element.is_error()
                    && !matches!(
                        self.underlying_primitive(&element),
                        Some(Primitive::Int32 | Primitive::UInt32)
                    )
                {
                    let message = format!(
                        "`GpuArrayAtomic` holds `int32` or `uint32`, not `{}`",
                        self.describe(&element)
                    );
                    self.error(
                        codes::KERNEL_DECLARATION,
                        parameter.span,
                        message,
                        Some("GPU atomic operations work on 32-bit integers".to_string()),
                    );
                }
                continue;
            }
            let allowed = match parameter.passing {
                None | Some(syntax_tree::PassingMode::Shared) => true,
                Some(syntax_tree::PassingMode::Exclusive) => is_array,
                Some(syntax_tree::PassingMode::Owned) => false,
            };
            if !allowed {
                self.error(codes::KERNEL_DECLARATION,
                    parameter.span,
                    format!(
                        "kernel parameter `{}` can only be `shared`{}",
                        parameter.name.text,
                        if is_array { " or `exclusive`" } else { "" }
                    ),
                    Some(
                        "values are copied to every thread; arrays are read (`shared`) or written element by element (`exclusive`)"
                            .to_string(),
                    ),
                );
            }
        }
        self.kernels.insert(symbol, kernel.group_size.clone());
    }

    /// `cleanup function void Close(owned this)`: один на тип-ресурс, забирает `this`, без
    /// параметров и результата — его вызывает компилятор, когда владелец кончается.
    /// `operator(*) function Matrix4 Multiply(this, Matrix4 other)`: знак для метода
    /// математического типа — структуры из чисел и векторов (перегрузка операторов — только
    /// для них, `charter.md`).
    fn register_operator_methods(&mut self, files: &[name_resolution::ProgramFile]) {
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(function) => {
                        if let Some(operator) = function.operator {
                            self.error(
                                codes::OPERATOR_DECLARATION,
                                operator.span,
                                "only a method of a math type can be an operator".to_string(),
                                Some(
                                    "declare it inside `extend` of a struct of numbers and vectors"
                                        .to_string(),
                                ),
                            );
                        }
                    }
                    ItemKind::Extend(declaration) => {
                        let Some(Resolution::Reference(owner)) =
                            self.resolution(declaration.type_name.span).cloned()
                        else {
                            continue;
                        };
                        for method in &declaration.methods {
                            if let ItemKind::Function(function) = &method.kind
                                && let Some(operator) = function.operator
                            {
                                self.register_operator_method(owner, function, operator);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn register_operator_method(
        &mut self,
        owner: SymbolId,
        function: &syntax_tree::FunctionDeclaration,
        operator: syntax_tree::OperatorDeclaration,
    ) {
        let Some(method) = self.symbol_at(function.name.span) else {
            return;
        };
        let Some(signature) = self.functions.get(&method).cloned() else {
            return;
        };
        let symbol = operator.operator.symbol();
        let type_name = self.program.symbol(owner).name.clone();
        let owner_type = Type::Named {
            symbol: owner,
            arguments: Vec::new(),
        };
        if !self.is_math_type(&owner_type, 0) {
            self.error(codes::OPERATOR_DECLARATION,
                operator.span,
                format!("`{type_name}` is not a math type, so it has no operators"),
                Some(
                    "operators are for structs of numbers and vectors (vectors, matrices, quaternions); use a named method"
                        .to_string(),
                ),
            );
            return;
        }
        let takes_this = function.receiver.is_some_and(|receiver| {
            receiver
                .passing
                .is_none_or(|passing| passing == syntax_tree::PassingMode::Shared)
        });
        let unary = function.parameters.is_empty();
        let shape_fits = takes_this
            && function.type_parameters.is_empty()
            && !signature.return_type.is_void()
            && function.parameters.len() <= 1
            && (!unary || operator.operator == syntax_tree::OverloadedOperator::Subtract)
            && function.parameters.iter().all(|parameter| {
                parameter
                    .passing
                    .is_none_or(|passing| passing == syntax_tree::PassingMode::Shared)
            });
        if !shape_fits {
            self.error(
                codes::OPERATOR_DECLARATION,
                operator.span,
                format!("`operator({symbol})` is a method `(this, other)` that returns the result"),
                Some(
                    "`operator(-)` with only `this` is negation `-a`; nothing is changed in place"
                        .to_string(),
                ),
            );
            return;
        }
        let key = (owner, operator.operator, unary);
        let parameter_type = signature
            .parameters
            .first()
            .map(|info| info.field_type.clone());
        let duplicate = self.operator_methods.get(&key).is_some_and(|methods| {
            methods.iter().any(|other| {
                self.functions
                    .get(other)
                    .map(|other| other.parameters.first().map(|info| info.field_type.clone()))
                    == Some(parameter_type.clone())
            })
        });
        if duplicate {
            self.error(
                codes::OPERATOR_DECLARATION,
                operator.span,
                format!("`{type_name}` already has `operator({symbol})` for this kind of value"),
                None,
            );
            return;
        }
        self.operator_methods.entry(key).or_default().push(method);
    }

    /// Структура из чисел, векторов и таких же структур (не ресурс и без параметров типа).
    pub(crate) fn is_math_type(&self, value_type: &Type, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        match self.underlying(value_type) {
            Type::Primitive(primitive) => {
                primitive.is_integer() || primitive.is_float() || primitive.is_vector()
            }
            Type::Named { symbol, arguments } => {
                arguments.is_empty()
                    && !self.resource_types.contains(&symbol)
                    && self.struct_fields.get(&symbol).is_some_and(|fields| {
                        !fields.is_empty()
                            && fields
                                .iter()
                                .all(|field| self.is_math_type(&field.field_type, depth + 1))
                    })
            }
            _ => false,
        }
    }

    fn register_cleanup_declarations(&mut self, files: &[name_resolution::ProgramFile]) {
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                match &item.kind {
                    ItemKind::Function(function) if function.is_cleanup => {
                        self.error(codes::CLEANUP_DECLARATION,
                            function.name.span,
                            "only a method of a resource can be `cleanup`".to_string(),
                            Some(
                                "declare it inside `extend` of a `resource struct` or `resource enum`"
                                    .to_string(),
                            ),
                        );
                    }
                    ItemKind::Extend(declaration) => {
                        let Some(Resolution::Reference(owner)) =
                            self.resolution(declaration.type_name.span).cloned()
                        else {
                            continue;
                        };
                        for method in &declaration.methods {
                            if let ItemKind::Function(function) = &method.kind
                                && function.is_cleanup
                            {
                                self.register_cleanup_method(owner, function);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn register_cleanup_method(
        &mut self,
        owner: SymbolId,
        function: &syntax_tree::FunctionDeclaration,
    ) {
        let name = &function.name;
        let Some(method) = self.symbol_at(name.span) else {
            return;
        };
        let type_name = self.program.symbol(owner).name.clone();
        if !self.resource_types.contains(&owner) {
            self.error(
                codes::CLEANUP_DECLARATION,
                name.span,
                format!("`{type_name}` is not a resource, so it has nothing to clean up"),
                Some(format!(
                    "declare it as `resource struct {type_name}` if its values must be released"
                )),
            );
            return;
        }
        let takes_this = function
            .receiver
            .is_some_and(|receiver| receiver.passing == Some(syntax_tree::PassingMode::Owned));
        let returns_void = self
            .functions
            .get(&method)
            .is_some_and(|signature| signature.return_type.is_void());
        if !takes_this
            || !function.parameters.is_empty()
            || !function.type_parameters.is_empty()
            || !returns_void
        {
            self.error(codes::CLEANUP_DECLARATION,
                name.span,
                "a `cleanup` method is `function void Name(owned this)`".to_string(),
                Some(
                    "the compiler calls it by itself when the owner ends, so it takes only the value"
                        .to_string(),
                ),
            );
            return;
        }
        if let Some(&existing) = self.cleanups.methods.get(&owner) {
            let existing = self.program.symbol(existing).name.clone();
            self.error(
                codes::CLEANUP_DECLARATION,
                name.span,
                format!("`{type_name}` already has a `cleanup` method, `{existing}`"),
                None,
            );
            return;
        }
        self.cleanups.methods.insert(owner, method);
    }

    /// Тип, который держит ресурс, сам ресурс: иначе копия держателя скопировала бы ресурс.
    /// Поэтому `resource` пишется явно и у держателя — цена видна в объявлении.
    fn check_resource_declarations(&mut self, files: &[name_resolution::ProgramFile]) {
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                let (name, type_references, what): (&Name, Vec<&syntax_tree::TypeReference>, &str) =
                    match &item.kind {
                        ItemKind::Struct(declaration) if !declaration.is_resource => (
                            &declaration.name,
                            declaration
                                .fields
                                .iter()
                                .map(|field| &field.type_reference)
                                .collect(),
                            "struct",
                        ),
                        ItemKind::Enum(declaration) if !declaration.is_resource => (
                            &declaration.name,
                            declaration
                                .variants
                                .iter()
                                .flat_map(|variant| &variant.payload)
                                .map(|field| &field.type_reference)
                                .collect(),
                            "enum",
                        ),
                        _ => continue,
                    };
                let Some(symbol) = self.symbol_at(name.span) else {
                    continue;
                };
                // Типы полей уже переведены (`collect_signature`): повторный перевод
                // повторил бы сообщения об ошибках в них.
                let held_types: Vec<Type> = match self.struct_fields.get(&symbol) {
                    Some(fields) => fields
                        .iter()
                        .map(|field| field.field_type.clone())
                        .collect(),
                    None => self
                        .enum_variants
                        .get(&symbol)
                        .into_iter()
                        .flatten()
                        .flat_map(|variant| variant.payload.iter())
                        .map(|field| field.field_type.clone())
                        .collect(),
                };
                for (type_reference, held) in type_references.into_iter().zip(held_types) {
                    if self.is_resource(&held) {
                        let message = format!(
                            "`{}` holds `{}`, a resource, so it must be a `resource {what}` too",
                            name.text,
                            self.describe(&held)
                        );
                        self.error(
                            codes::RESOURCE_OWNERSHIP,
                            type_reference.span,
                            message,
                            Some(format!("write `resource {what} {}`", name.text)),
                        );
                    }
                }
            }
        }
    }

    /// `extend Circle fulfills Shape`: у типа есть каждый метод контракта, и подписи
    /// совпадают (способ передачи `this` и параметров, типы, результат).
    fn check_fulfillments(&mut self, files: &[name_resolution::ProgramFile]) {
        for (index, file) in files.iter().enumerate() {
            self.current_file = FileId(index);
            if file.tree.module.is_none() {
                continue;
            }
            for item in &file.tree.items {
                let ItemKind::Extend(declaration) = &item.kind else {
                    continue;
                };
                let Some(Resolution::Reference(owner)) =
                    self.resolution(declaration.type_name.span).cloned()
                else {
                    continue;
                };
                for contract_name in &declaration.contracts {
                    let Some(contract) = self.symbol_at(contract_name.span) else {
                        continue;
                    };
                    if self.symbol_kind(contract) != SymbolKind::Contract {
                        continue;
                    }
                    if self.program.symbol(contract).location.is_none() {
                        self.error(codes::INVALID_FULFILLS,
                            contract_name.span,
                            format!(
                                "`{}` is built in: a type satisfies it by what it is, not by `fulfills`",
                                contract_name.text
                            ),
                            Some("remove it from the `fulfills` list".to_string()),
                        );
                        continue;
                    }
                    self.fulfillments.insert((owner, contract));
                    self.check_fulfillment(owner, contract, contract_name);
                }
            }
        }
    }

    fn check_fulfillment(&mut self, owner: SymbolId, contract: SymbolId, contract_name: &Name) {
        let mut contract_methods: Vec<(String, SymbolId)> = self
            .program
            .methods
            .get(&contract)
            .map(|methods| {
                methods
                    .iter()
                    .map(|(name, symbol)| (name.clone(), *symbol))
                    .collect()
            })
            .unwrap_or_default();
        contract_methods.sort_by_key(|(_, symbol)| *symbol);
        let type_name = self.symbol_name(owner).to_string();
        for (method_name, contract_method) in contract_methods {
            let implementation = self
                .program
                .methods
                .get(&owner)
                .and_then(|methods| methods.get(&method_name))
                .copied();
            let Some(implementation) = implementation else {
                self.error(
                    codes::CONTRACT_NOT_FULFILLED,
                    contract_name.span,
                    format!(
                        "`{type_name}` fulfills `{}` but has no method `{method_name}`",
                        contract_name.text
                    ),
                    Some(format!(
                        "add `{}` to the `extend {type_name}` block",
                        self.render_signature(contract_method, &method_name)
                    )),
                );
                continue;
            };
            let (Some(wanted), Some(written)) = (
                self.functions.get(&contract_method).cloned(),
                self.functions.get(&implementation).cloned(),
            ) else {
                continue;
            };
            let same_receiver = match (&wanted.receiver, &written.receiver) {
                (Some((wanted_passing, _)), Some((written_passing, _))) => {
                    wanted_passing == written_passing
                }
                _ => false,
            };
            // Свои параметры типа метода сравниваются по порядку: `T` реализации — это `T`
            // контракта, с теми же контрактами.
            let as_contract_parameters: Vec<Type> = wanted
                .explicit_parameters
                .iter()
                .map(|parameter| Type::Parameter(*parameter))
                .collect();
            let renamed = |written_type: &Type| {
                written_type.substitute(implementation, &as_contract_parameters)
            };
            let same_type_parameters = wanted.explicit_parameters.len()
                == written.explicit_parameters.len()
                && wanted
                    .explicit_parameters
                    .iter()
                    .zip(&written.explicit_parameters)
                    .all(|(wanted, written)| {
                        let wanted_contracts = self
                            .type_parameter_contracts
                            .get(wanted)
                            .cloned()
                            .unwrap_or_default();
                        let written_contracts = self
                            .type_parameter_contracts
                            .get(written)
                            .cloned()
                            .unwrap_or_default();
                        wanted_contracts.len() == written_contracts.len()
                            && wanted_contracts
                                .iter()
                                .all(|contract| written_contracts.contains(contract))
                    });
            let same_parameters =
                wanted.parameters.len() == written.parameters.len()
                    && wanted.parameters.iter().zip(&written.parameters).all(
                        |(wanted, written)| {
                            wanted.passing == written.passing
                                && wanted.field_type == renamed(&written.field_type)
                        },
                    );
            if !same_receiver
                || !same_parameters
                || wanted.return_type != renamed(&written.return_type)
                || !same_type_parameters
            {
                let location = self.program.symbol(implementation).location;
                let span = location.map_or(contract_name.span, |location| location.span);
                let file = location.map_or(self.current_file, |location| location.file);
                let saved = std::mem::replace(&mut self.current_file, file);
                self.error(
                    codes::CONTRACT_NOT_FULFILLED,
                    span,
                    format!(
                        "method `{method_name}` of `{type_name}` does not match contract `{}`",
                        contract_name.text
                    ),
                    Some(format!(
                        "the contract wants `{}`",
                        self.render_signature(contract_method, &method_name)
                    )),
                );
                self.current_file = saved;
                continue;
            }
            self.contract_implementations
                .entry(contract_method)
                .or_default()
                .push(implementation);
        }
    }

    /// Подпись метода для сообщений: `function float32 Area(exclusive this, float32 factor)`.
    fn render_signature(&self, method: SymbolId, name: &str) -> String {
        let Some(signature) = self.functions.get(&method) else {
            return name.to_string();
        };
        let passing_word = |passing: Option<syntax_tree::PassingMode>| {
            passing.map_or(String::new(), |mode| format!("{} ", mode.keyword()))
        };
        let mut parts = Vec::new();
        if let Some((passing, _)) = &signature.receiver {
            parts.push(format!("{}this", passing_word(*passing)));
        }
        for parameter in &signature.parameters {
            parts.push(format!(
                "{}{} {}",
                passing_word(parameter.passing),
                self.describe(&parameter.field_type),
                parameter.name.clone().unwrap_or_default()
            ));
        }
        // Свои параметры типа: `Pick<Comparable T>`.
        let type_parameters: Vec<String> = signature
            .explicit_parameters
            .iter()
            .map(|parameter| {
                let contracts: Vec<String> = self
                    .type_parameter_contracts
                    .get(parameter)
                    .map(|contracts| {
                        contracts
                            .iter()
                            .map(|contract| self.contract_name(*contract))
                            .collect()
                    })
                    .unwrap_or_default();
                let name = self.describe(&Type::Parameter(*parameter));
                if contracts.is_empty() {
                    name
                } else {
                    format!("{} {name}", contracts.join(" + "))
                }
            })
            .collect();
        let generic = if type_parameters.is_empty() {
            String::new()
        } else {
            format!("<{}>", type_parameters.join(", "))
        };
        format!(
            "function {} {name}{generic}({})",
            self.describe(&signature.return_type),
            parts.join(", ")
        )
    }

    /// Запоминает параметры типа объявления и их контракты. В `extend Box<T>` параметры
    /// принадлежат типу `Box`: контракт там можно повторить или не писать, но не изменить.
    fn register_type_parameters(
        &mut self,
        owner: SymbolId,
        declarations: &[TypeParameterDeclaration],
        is_extend: bool,
    ) {
        for (position, declaration) in declarations.iter().enumerate() {
            let parameter = TypeParameter {
                owner,
                index: position,
            };
            if let Some(parameter_symbol) = self.symbol_at(declaration.name.span) {
                self.type_parameters.insert(parameter_symbol, parameter);
                self.type_parameter_names
                    .entry(parameter)
                    .or_insert_with(|| declaration.name.text.clone());
            }
            let mut contracts: Vec<Contract> = Vec::new();
            for written in &declaration.contracts {
                let Some(symbol) = self.symbol_at(written.span) else {
                    continue;
                };
                let contract = if self.program.symbol(symbol).location.is_none() {
                    Contract::from_name(self.symbol_name(symbol))
                } else {
                    (self.symbol_kind(symbol) == SymbolKind::Contract)
                        .then_some(Contract::User(symbol))
                };
                let Some(contract) = contract else {
                    continue;
                };
                if contracts.contains(&contract) {
                    self.error(
                        codes::INVALID_FULFILLS,
                        written.span,
                        format!("contract `{}` is written twice", written.text),
                        Some("write each contract once".to_string()),
                    );
                    continue;
                }
                contracts.push(contract);
            }
            if !is_extend {
                if !contracts.is_empty() {
                    self.type_parameter_contracts.insert(parameter, contracts);
                }
                continue;
            }
            let declared = self
                .type_parameter_contracts
                .get(&parameter)
                .cloned()
                .unwrap_or_default();
            let same = contracts.len() == declared.len()
                && contracts.iter().all(|contract| declared.contains(contract));
            if let Some(first_written) = declaration.contracts.first()
                && !contracts.is_empty()
                && !same
            {
                let type_name = self.symbol_name(owner);
                let help = if declared.is_empty() {
                    format!("write just `{}`", declaration.name.text)
                } else {
                    let names: Vec<String> = declared
                        .iter()
                        .map(|contract| self.contract_name(*contract))
                        .collect();
                    format!(
                        "`{type_name}` declares it as `{} {}`; write that or just `{}`",
                        names.join(" + "),
                        declaration.name.text,
                        declaration.name.text
                    )
                };
                self.error(
                    codes::INVALID_EXTEND,
                    first_written.span,
                    format!(
                        "the contract of a type parameter is set where `{type_name}` is declared"
                    ),
                    Some(help),
                );
            }
        }
    }

    /// `extend Box<T>`: `T` блока — это первый параметр типа `Box`. Методы блока
    /// запоминаются как объявления со своими параметрами типа.
    fn register_extend(&mut self, declaration: &'a ExtendDeclaration, file: FileId) {
        let Some(Resolution::Reference(owner)) = self.resolution(declaration.type_name.span) else {
            return;
        };
        let owner = *owner;
        let expected = self.type_parameter_counts.get(&owner).copied().unwrap_or(0);
        let given = declaration.type_parameters.len();
        if given != expected {
            let name = self.symbol_name(owner);
            let names: Vec<String> = (0..expected)
                .map(|index| {
                    self.type_parameter_names
                        .get(&TypeParameter { owner, index })
                        .cloned()
                        .unwrap_or_else(|| "T".to_string())
                })
                .collect();
            let help = if expected == 0 {
                format!("write `extend {name}`")
            } else {
                format!(
                    "name its type parameters: `extend {name}<{}>`",
                    names.join(", ")
                )
            };
            self.error(
                codes::INVALID_EXTEND,
                declaration.type_name.span,
                format!(
                    "`{name}` has {expected} type parameter{}, but this `extend` names {given}",
                    if expected == 1 { "" } else { "s" }
                ),
                Some(help),
            );
        }
        let usable = &declaration.type_parameters[..given.min(expected)];
        self.register_type_parameters(owner, usable, true);

        for method in &declaration.methods {
            let ItemKind::Function(function) = &method.kind else {
                continue;
            };
            let Some(method_symbol) = self.symbol_at(function.name.span) else {
                continue;
            };
            self.items.insert(method_symbol, (file, method));
            self.type_parameter_counts
                .insert(method_symbol, function.type_parameters.len());
            self.register_type_parameters(method_symbol, &function.type_parameters, false);
        }
    }

    /// Сигнатура функции или метода. `owner` — тип, которому принадлежит метод.
    fn function_signature(
        &mut self,
        declaration: &FunctionDeclaration,
        symbol: SymbolId,
        owner: Option<SymbolId>,
    ) -> Signature {
        let mut effects = FunctionEffects::default();
        for effect in &declaration.effects {
            match effect.kind {
                EffectKind::Realtime => effects.realtime = true,
                EffectKind::MayBlock => effects.may_block = true,
                EffectKind::TouchesHardware => effects.touches_hardware = true,
                EffectKind::InterruptHandler => effects.interrupt_handler = true,
                _ => {}
            }
        }
        // Проверки и замеры могут ждать (см. проверку эффектов).
        if matches!(
            declaration.kind,
            FunctionKind::Test | FunctionKind::Benchmark
        ) {
            effects.may_block = true;
        }
        self.function_effects.insert(symbol, effects);
        let own_parameters: Vec<TypeParameter> = (0..declaration.type_parameters.len())
            .map(|index| TypeParameter {
                owner: symbol,
                index,
            })
            .collect();
        let mut inferred_parameters = Vec::new();
        let mut receiver = None;
        if let Some(owner) = owner {
            let count = self.type_parameter_counts.get(&owner).copied().unwrap_or(0);
            let owner_parameters: Vec<TypeParameter> = (0..count)
                .map(|index| TypeParameter { owner, index })
                .collect();
            let receiver_type = Type::Named {
                symbol: owner,
                arguments: owner_parameters
                    .iter()
                    .map(|parameter| Type::Parameter(*parameter))
                    .collect(),
            };
            receiver = declaration
                .receiver
                .map(|this| (this.passing, receiver_type));
            inferred_parameters.extend(owner_parameters);
        }
        inferred_parameters.extend(own_parameters.iter().copied());

        let parameters = declaration
            .parameters
            .iter()
            .map(|parameter| FieldInfo {
                name: Some(parameter.name.text.clone()),
                field_type: self.lower_type(&parameter.type_reference),
                passing: parameter.passing,
            })
            .collect();
        let return_type = self.lower_type(&declaration.return_type);
        Signature {
            inferred_parameters,
            explicit_parameters: own_parameters,
            receiver,
            parameters,
            return_type,
        }
    }

    fn collect_signature(&mut self, item: &Item) {
        // Методы контракта: подписи без тела; `this` — тип, выполняющий контракт.
        if let ItemKind::Contract(declaration) = &item.kind {
            let Some(contract) = self.symbol_at(declaration.name.span) else {
                return;
            };
            for function in &declaration.methods {
                let Some(method_symbol) = self.symbol_at(function.name.span) else {
                    continue;
                };
                let signature = self.function_signature(function, method_symbol, Some(contract));
                self.functions.insert(method_symbol, signature);
            }
            return;
        }
        if let ItemKind::Extend(declaration) = &item.kind {
            for method in &declaration.methods {
                let ItemKind::Function(function) = &method.kind else {
                    continue;
                };
                let Some(method_symbol) = self.symbol_at(function.name.span) else {
                    continue;
                };
                let SymbolKind::Method { owner } = self.symbol_kind(method_symbol) else {
                    continue;
                };
                let signature = self.function_signature(function, method_symbol, Some(owner));
                self.functions.insert(method_symbol, signature);
            }
            return;
        }
        let Some((name, _)) = name_and_type_parameters(item) else {
            return;
        };
        let Some(symbol) = self.symbol_at(name.span) else {
            return;
        };
        match &item.kind {
            ItemKind::Registers(declaration) => self.collect_registers(symbol, declaration),
            ItemKind::Struct(declaration) => {
                let fields = declaration
                    .fields
                    .iter()
                    .map(|field| {
                        FieldInfo::new(
                            Some(field.name.text.clone()),
                            self.lower_type(&field.type_reference),
                        )
                    })
                    .collect();
                self.struct_fields.insert(symbol, fields);
                for field in &declaration.fields {
                    if !field.is_public {
                        self.private_fields
                            .insert((symbol, field.name.text.clone()));
                    }
                    if let Some(default) = &field.default {
                        // Значение по умолчанию — константа типа поля, как `constant`.
                        let field_type = self.lower_type(&field.type_reference);
                        let saved_return = self.current_return_type.clone();
                        self.current_return_type = Type::void();
                        self.is_in_constant = true;
                        self.check_expression_against(default, &field_type);
                        self.is_in_constant = false;
                        self.current_return_type = saved_return;
                        self.field_defaults.insert(
                            (symbol, field.name.text.clone()),
                            (self.current_file, default.clone()),
                        );
                    }
                }
            }
            ItemKind::Enum(declaration) => {
                let mut variants = Vec::new();
                for variant in &declaration.variants {
                    let Some(variant_symbol) = self.symbol_at(variant.name.span) else {
                        continue;
                    };
                    let payload = variant
                        .payload
                        .iter()
                        .map(|field| {
                            FieldInfo::new(
                                field.name.as_ref().map(|name| name.text.clone()),
                                self.lower_type(&field.type_reference),
                            )
                        })
                        .collect();
                    variants.push(VariantInfo {
                        symbol: variant_symbol,
                        name: variant.name.text.clone(),
                        payload,
                    });
                }
                self.enum_variants.insert(symbol, variants);
            }
            ItemKind::TypeAlias(declaration) => {
                if declaration.is_distinct {
                    let base = self.lower_type(&declaration.aliased_type);
                    self.distinct_bases.insert(symbol, base);
                } else {
                    self.alias_target(symbol);
                }
            }
            ItemKind::Constant(declaration) => {
                let constant_type = self.lower_type(&declaration.type_reference);
                self.constant_types.insert(symbol, constant_type);
            }
            ItemKind::Function(declaration) => {
                let signature = self.function_signature(declaration, symbol, None);
                self.functions.insert(symbol, signature);
            }
            _ => {}
        }
    }

    /// `distinct type A = B` и `distinct type B = A`: у таких типов нет основы.
    fn reject_distinct_cycles(&mut self) {
        let mut distinct_types: Vec<SymbolId> = self.distinct_bases.keys().copied().collect();
        distinct_types.sort();
        for start in distinct_types {
            let mut current = self.distinct_bases[&start].clone();
            let mut steps = 0;
            while let Type::Named { symbol, .. } = current {
                if symbol == start {
                    let (file, item) = self.items[&start];
                    let span =
                        name_and_type_parameters(item).map_or(item.span, |(name, _)| name.span);
                    let saved_file = self.current_file;
                    self.current_file = file;
                    self.error(
                        codes::RECURSIVE_TYPE,
                        span,
                        format!(
                            "distinct type `{}` is defined through itself",
                            self.symbol_name(start)
                        ),
                        None,
                    );
                    self.current_file = saved_file;
                    self.distinct_bases.insert(start, Type::Error);
                    break;
                }
                steps += 1;
                match self.distinct_bases.get(&symbol) {
                    Some(base) if steps < 64 => current = base.clone(),
                    _ => break,
                }
            }
        }
    }

    /// Структура или перечисление не может содержать само себя по значению: размер был бы
    /// бесконечным (`enum Shape { Pair(Shape first, Shape second) }`). Массив — ручка, через
    /// него можно: связи между значениями хранятся номерами элементов в массиве региона.
    fn reject_infinite_types(&mut self) {
        let mut types: Vec<SymbolId> = self
            .struct_fields
            .keys()
            .chain(self.enum_variants.keys())
            .copied()
            .filter(|symbol| self.items.contains_key(symbol))
            .collect();
        types.sort();
        for start in types {
            let mut visited: HashSet<SymbolId> = HashSet::new();
            let mut pending: Vec<Type> = self.contained_types(start);
            let mut contains_itself = false;
            while let Some(value_type) = pending.pop() {
                let Type::Named { symbol, arguments } = value_type else {
                    continue;
                };
                if self.library.array == Some(symbol) {
                    continue;
                }
                pending.extend(arguments);
                if symbol == start {
                    contains_itself = true;
                    break;
                }
                if visited.insert(symbol) {
                    pending.extend(self.contained_types(symbol));
                }
            }
            if !contains_itself {
                continue;
            }
            let (file, item) = self.items[&start];
            let span = name_and_type_parameters(item).map_or(item.span, |(name, _)| name.span);
            let saved_file = self.current_file;
            self.current_file = file;
            let name = self.symbol_name(start).to_string();
            self.error(
                codes::RECURSIVE_TYPE,
                span,
                format!("`{name}` contains itself, so its size would be infinite"),
                Some(
                    "keep such values in an array in a region and link them by element numbers"
                        .to_string(),
                ),
            );
            self.current_file = saved_file;
        }
    }

    /// Типы, которые значение типа `symbol` хранит внутри себя (поля, данные вариантов, основа).
    fn contained_types(&self, symbol: SymbolId) -> Vec<Type> {
        let mut types: Vec<Type> = Vec::new();
        if let Some(fields) = self.struct_fields.get(&symbol) {
            types.extend(fields.iter().map(|field| field.field_type.clone()));
        }
        if let Some(variants) = self.enum_variants.get(&symbol) {
            types.extend(
                variants.iter().flat_map(|variant| {
                    variant.payload.iter().map(|field| field.field_type.clone())
                }),
            );
        }
        if let Some(base) = self.distinct_bases.get(&symbol) {
            types.push(base.clone());
        }
        types
    }

    // ----- Перевод записи типа в тип -----

    pub(crate) fn lower_type(&mut self, type_reference: &TypeReference) -> Type {
        if let Some(function) = &type_reference.function {
            return self.lower_function_type(function);
        }
        let arguments: Vec<Type> = type_reference
            .arguments
            .iter()
            .map(|argument| self.lower_type(argument))
            .collect();
        let Some(last) = type_reference.path.segments.last() else {
            return Type::Error;
        };
        let Some(Resolution::Reference(symbol)) = self.resolution(last.span) else {
            // Имя не найдено: об этом уже сообщил анализ имён.
            return Type::Error;
        };
        if type_reference.is_dynamic {
            // Не контракт — об этом сообщил анализ имён.
            if self.symbol_kind(*symbol) != SymbolKind::Contract {
                return Type::Error;
            }
            // У метода со своими параметрами типа нет одного адреса: копия — на каждый тип.
            let generic_method = self.program.methods.get(symbol).and_then(|methods| {
                methods
                    .iter()
                    .filter(|(_, method)| {
                        self.type_parameter_counts.get(method).copied().unwrap_or(0) > 0
                    })
                    .map(|(name, _)| name.clone())
                    .min()
            });
            if let Some(method_name) = generic_method {
                let contract_name = self.symbol_name(*symbol).to_string();
                self.error(codes::INVALID_DYNAMIC,
                    type_reference.span,
                    format!(
                        "`dynamic {contract_name}` is not possible: its method `{method_name}` has type parameters"
                    ),
                    Some(
                        "use a type parameter instead (`<Contract T>`), or a contract without generic methods"
                            .to_string(),
                    ),
                );
                return Type::Error;
            }
            return Type::Dynamic(*symbol);
        }
        self.named_type(*symbol, arguments, type_reference.span)
    }

    /// `realtime function boolean(int32, int32)`.
    fn lower_function_type(&mut self, function: &syntax_tree::FunctionTypeReference) -> Type {
        let mut effects = FunctionEffects::default();
        for effect in &function.effects {
            match effect.kind {
                EffectKind::Realtime => effects.realtime = true,
                EffectKind::MayBlock => effects.may_block = true,
                EffectKind::TouchesHardware => effects.touches_hardware = true,
                EffectKind::InterruptHandler => effects.interrupt_handler = true,
                other => self.error(codes::INVALID_FUNCTION_VALUE,
                    effect.span,
                    format!("`{}` cannot describe a function value", other.keyword()),
                    Some(
                        "a function value may be `realtime`, `may_block`, `touches_hardware` or `interrupt_handler`"
                            .to_string(),
                    ),
                ),
            }
        }
        let parameters = function
            .parameters
            .iter()
            .map(|(passing, parameter)| (normalized_passing(*passing), self.lower_type(parameter)))
            .collect();
        let return_type = self.lower_type(&function.return_type);
        Type::Function(Box::new(FunctionType {
            effects,
            parameters,
            return_type,
        }))
    }

    /// Тип по символу и аргументам типа, с проверкой их числа.
    pub(crate) fn named_type(
        &mut self,
        symbol: SymbolId,
        arguments: Vec<Type>,
        span: Span,
    ) -> Type {
        let kind = self.symbol_kind(symbol);
        let name = self.symbol_name(symbol);
        if kind == SymbolKind::TypeParameter {
            if !arguments.is_empty() {
                self.error(
                    codes::TYPE_ARGUMENT_COUNT,
                    span,
                    format!("type parameter `{name}` takes no type arguments"),
                    None,
                );
            }
            return self
                .type_parameters
                .get(&symbol)
                .map_or(Type::Error, |parameter| Type::Parameter(*parameter));
        }
        if kind == SymbolKind::BuiltinType
            && let Some(primitive) = Primitive::from_name(name)
        {
            if !arguments.is_empty() {
                self.error(
                    codes::TYPE_ARGUMENT_COUNT,
                    span,
                    format!("`{name}` takes no type arguments"),
                    None,
                );
            }
            return Type::Primitive(primitive);
        }
        if !kind.is_type() {
            return Type::Error;
        }

        let expected_count = self
            .type_parameter_counts
            .get(&symbol)
            .copied()
            .unwrap_or(0);
        if arguments.len() != expected_count {
            self.report_type_argument_count(span, name, expected_count, arguments.len());
            return Type::Error;
        }
        let values: Vec<(TypeParameter, Type)> = arguments
            .iter()
            .enumerate()
            .map(|(index, argument)| {
                (
                    TypeParameter {
                        owner: symbol,
                        index,
                    },
                    argument.clone(),
                )
            })
            .collect();
        self.check_contracts(&values, span, name);
        // `Atomic<T>`: процессор меняет атомарно только целые и `boolean`.
        if Some(symbol) == self.library.atomic
            && let Some(element) = arguments.first()
            && !element.is_error()
            && !matches!(self.underlying_primitive(element), Some(primitive)
                if primitive.is_integer() || primitive == Primitive::Boolean)
        {
            let message = format!(
                "`Atomic` holds an integer or `boolean`, not `{}`",
                self.describe(element)
            );
            self.error(
                codes::INVALID_TYPE_ARGUMENT,
                span,
                message,
                Some("share bigger data between tasks through a queue".to_string()),
            );
            return Type::Error;
        }
        // `Columns<T>`: столбцами хранятся поля структуры.
        if Some(symbol) == self.library.columns
            && let Some(element) = arguments.first()
            && !matches!(element, Type::Error | Type::Parameter(_))
            && let Some(problem) = self.columns_problem(element)
        {
            self.error(codes::INVALID_TYPE_ARGUMENT, span, problem, None);
            return Type::Error;
        }
        if kind == SymbolKind::TypeAlias {
            return self.alias_target(symbol).substitute(symbol, &arguments);
        }
        Type::Named { symbol, arguments }
    }

    pub(crate) fn report_type_argument_count(
        &mut self,
        span: Span,
        name: &str,
        expected: usize,
        given: usize,
    ) {
        let message = if expected == 0 {
            format!("`{name}` takes no type arguments")
        } else {
            format!(
                "`{name}` takes {expected} type argument{}, but {given} {} given",
                if expected == 1 { "" } else { "s" },
                if given == 1 { "was" } else { "were" }
            )
        };
        self.error(codes::TYPE_ARGUMENT_COUNT, span, message, None);
    }

    /// Во что раскрывается псевдоним `type Grid<T> = Array<Array<T>>`.
    pub(crate) fn alias_target(&mut self, symbol: SymbolId) -> Type {
        match self.alias_targets.get(&symbol) {
            Some(AliasState::Done(target)) => return target.clone(),
            Some(AliasState::InProgress) => {
                self.alias_targets
                    .insert(symbol, AliasState::Done(Type::Error));
                if let Some(&(file, item)) = self.items.get(&symbol) {
                    let span =
                        name_and_type_parameters(item).map_or(item.span, |(name, _)| name.span);
                    let saved_file = self.current_file;
                    self.current_file = file;
                    self.error(
                        codes::RECURSIVE_TYPE,
                        span,
                        format!("type alias `{}` refers to itself", self.symbol_name(symbol)),
                        None,
                    );
                    self.current_file = saved_file;
                }
                return Type::Error;
            }
            None => {}
        }

        let Some(&(file, item)) = self.items.get(&symbol) else {
            return Type::Error;
        };
        let ItemKind::TypeAlias(declaration) = &item.kind else {
            return Type::Error;
        };
        self.alias_targets.insert(symbol, AliasState::InProgress);
        let saved_file = self.current_file;
        self.current_file = file;
        let target = self.lower_type(&declaration.aliased_type);
        self.current_file = saved_file;
        let target = match self.alias_targets.get(&symbol) {
            Some(AliasState::Done(Type::Error)) => Type::Error,
            _ => target,
        };
        self.alias_targets
            .insert(symbol, AliasState::Done(target.clone()));
        target
    }

    // ----- Регистры -----

    /// Регистр — беззнаковое целое, а битовые поля помещаются в его ширину.
    pub(crate) fn check_registers(&mut self, declaration: &RegistersDeclaration) {
        for register in &declaration.registers {
            let register_type = self.lower_type(&register.type_reference);
            let width = match &register_type {
                Type::Error => continue,
                Type::Primitive(primitive)
                    if primitive.is_unsigned_integer() && *primitive != Primitive::Index =>
                {
                    primitive.bit_width().unwrap_or(64)
                }
                other => {
                    let message = format!(
                        "a register must have an unsigned integer type such as `uint32`, found `{}`",
                        self.describe(other)
                    );
                    self.error(
                        codes::REGISTER_DECLARATION,
                        register.type_reference.span,
                        message,
                        None,
                    );
                    continue;
                }
            };

            for field in &register.fields {
                if field.name.text == crate::registers::WHOLE_REGISTER_FIELD {
                    self.error(
                        codes::REGISTER_DECLARATION,
                        field.name.span,
                        format!(
                            "a bit field cannot be named `{}`: it means the whole register",
                            field.name.text
                        ),
                        Some("read the whole number as `register.Read().value`".to_string()),
                    );
                }
                let (first, last) = match &field.position {
                    BitPosition::Single(bit) => (bit, bit),
                    BitPosition::Range { first, last } => (first, last),
                };
                let (Some(first_bit), Some(last_bit)) =
                    (parse_integer(&first.text), parse_integer(&last.text))
                else {
                    continue;
                };
                if first_bit > last_bit {
                    self.error(
                        codes::REGISTER_DECLARATION,
                        field.span,
                        format!("bit range `{}..{}` goes backwards", first.text, last.text),
                        Some(format!("write `{}..{}`", last.text, first.text)),
                    );
                } else if last_bit >= u128::from(width) {
                    self.error(
                        codes::REGISTER_DECLARATION,
                        field.span,
                        format!(
                            "bit {} does not exist in the {width}-bit register `{}`",
                            last.text, register.name.text
                        ),
                        Some(format!(
                            "bits of `{}` are numbered 0..{}",
                            register.name.text,
                            width - 1
                        )),
                    );
                }
            }
        }
    }
}

/// Имя объявления и его параметры типа. `None` у объявлений без имени типа или функции.
pub(crate) fn name_and_type_parameters(
    item: &Item,
) -> Option<(&Name, &[TypeParameterDeclaration])> {
    match &item.kind {
        ItemKind::Struct(declaration) => Some((&declaration.name, &declaration.type_parameters)),
        ItemKind::Enum(declaration) => Some((&declaration.name, &declaration.type_parameters)),
        ItemKind::TypeAlias(declaration) => Some((&declaration.name, &declaration.type_parameters)),
        ItemKind::Function(declaration) => Some((&declaration.name, &declaration.type_parameters)),
        ItemKind::Constant(declaration) => Some((&declaration.name, &[])),
        ItemKind::Registers(declaration) => Some((&declaration.name, &[])),
        ItemKind::Contract(declaration) => Some((&declaration.name, &[])),
        ItemKind::Import(_) | ItemKind::HardwarePermissions(_) | ItemKind::Extend(_) => None,
    }
}
