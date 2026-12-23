#!/usr/bin/env python3
"""Случайные программы Flick, выполненные четырьмя способами: интерпретатор без оптимизаций и с ними,
Cranelift и свой генератор кода. Ответы (вывод, место остановки, код выхода) должны совпасть.

    python3 tools/fuzz/fuzz.py --flick target/release/flick --count 500 --seed 1 --out /tmp/fuzz

Расхождения сохраняются в папке `--out` (программа и три вывода). Программа без ошибок
компиляции обязана собираться: ошибка компиляции — тоже находка (или ошибка этого скрипта).
"""

import argparse
import os
import random
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

INTS = {
    "int8": (True, 8),
    "int16": (True, 16),
    "int32": (True, 32),
    "int64": (True, 64),
    "uint8": (False, 8),
    "uint16": (False, 16),
    "uint32": (False, 32),
    "uint64": (False, 64),
    "index": (False, 64),
}
FLOATS = ["float32", "float64"]
ALL_TYPES = list(INTS) + FLOATS + ["boolean"]

PRELUDE = """module fuzz

struct Pair
{
    int32 first
    uint8 second
    float32 third
    int64 fourth
}

struct Nested
{
    Pair pair
    uint16 tag
    float64 weight
}

// `vector3` — 12 байт, следующее поле — в его хвосте (как std430).
struct Body
{
    vector3_float32 place
    uint32 count
    vector3_float32 speed
    uint8 tag
}

enum Shape
{
    Dot
    Line(int16)
    Box(uint32, int64 depth)
    Blob(float32)
}

function uint64 Mix(uint64 seed, uint64 value)
{
    return (seed ^ value).MultiplyWrapping(0x100000001B3).AddWrapping(seed >> 29)
}

function uint32 Bits32(float32 value)
{
    if (value != value)
    {
        return 0x7FC00000
    }
    return value.Bits()
}

function uint64 Bits64(float64 value)
{
    if (value != value)
    {
        return 0x7FF8000000000000
    }
    return value.Bits()
}

function uint64 KeyBoolean(boolean value)
{
    if (value)
    {
        return 1
    }
    return 0
}

function uint64 KeyPair(Pair pair)
{
    return Mix(
        Mix(uint64.FromWrapping(pair.first), uint64.From(pair.second)),
        Mix(uint64.From(Bits32(pair.third)), uint64.FromWrapping(pair.fourth))
    )
}

function uint64 KeyShape(Shape shape)
{
    return match (shape)
    {
        Dot => 11
        Line(length) => Mix(12, uint64.FromWrapping(length))
        Box(width, depth) => Mix(uint64.From(width), uint64.FromWrapping(depth))
        Blob(size) => Mix(14, uint64.From(Bits32(size)))
    }
}

function Result<int32, uint8> Halve(int32 value)
{
    if (value % 2 != 0)
    {
        return error(uint8.FromWrapping(value))
    }
    return ok(value / 2)
}

function Result<int32, uint8> Quarter(int32 value)
{
    let half = try Halve(value)
    let quarter = try Halve(half)
    return ok(quarter.AddWrapping(1))
}

function T Larger<Comparable T>(T first, T second)
{
    if (first < second)
    {
        return second
    }
    return first
}

function int32 Twice(int32 value)
{
    return value.MultiplyWrapping(2)
}

function int32 Flip(int32 value)
{
    return ~value
}

function int32 Apply(function int32(int32) change, int32 value, index times)
{
    mutable int32 current = value
    for (index step in 0..times)
    {
        current = change(current)
    }
    return current
}

contract Scorer
{
    function int64 Score(this, int64 value)
}

struct Adder
{
    int64 amount
}

struct Scaler
{
    int32 factor
    int32 offset
}

extend Adder fulfills Scorer
{
    function int64 Score(this, int64 value)
    {
        return value.AddWrapping(this.amount)
    }
}

extend Scaler fulfills Scorer
{
    function int64 Score(this, int64 value)
    {
        return value.MultiplyWrapping(int64.From(this.factor)).SubtractWrapping(int64.From(this.offset))
    }
}

function int64 ScoreWith<Scorer S>(S scorer, int64 value)
{
    return scorer.Score(value) ^ scorer.Score(value >> 3)
}

function uint64 KeyVector2(vector2_float32 value)
{
    return Mix(uint64.From(Bits32(value.x)), uint64.From(Bits32(value.y)))
}

function uint64 KeyVector3(vector3_float32 value)
{
    return Mix(Mix(uint64.From(Bits32(value.x)), uint64.From(Bits32(value.y))), uint64.From(Bits32(value.z)))
}

function uint64 KeyBody(Body body)
{
    return Mix(
        Mix(KeyVector3(body.place), uint64.From(body.count)),
        Mix(KeyVector3(body.speed), uint64.From(body.tag))
    )
}

function uint64 KeyVector4(vector4_float32 value)
{
    return Mix(
        Mix(uint64.From(Bits32(value.x)), uint64.From(Bits32(value.y))),
        Mix(uint64.From(Bits32(value.z)), uint64.From(Bits32(value.w)))
    )
}

task void Bump(exclusive Array<int32> values, int32 by)
{
    for (index place in 0..values.count)
    {
        values[place] = values[place].AddWrapping(by).MultiplyWrapping(3)
    }
}

function Option<Pair> Maybe(int32 value, float32 size)
{
    if (value % 3 == 0)
    {
        return Option.None
    }
    return Option.Some(Pair{first: value, second: uint8.FromWrapping(value), third: size, fourth: int64.From(value) << 20})
}

function uint64 KeyText(Text text)
{
    mutable uint64 key = uint64.From(text.byteCount)
    for (let byte in text.Bytes())
    {
        key = key.MultiplyWrapping(31).AddWrapping(uint64.From(byte))
    }
    return key
}

function Option<uint16> Find(uint16 value)
{
    if (value % 3 == 0)
    {
        return Option.None
    }
    return Option.Some(value / 3)
}
"""


class Generator:
    def __init__(self, seed):
        self.random = random.Random(seed)
        self.lines = []
        self.depth = 1
        self.scopes = []
        self.counter = 0
        self.functions = []  # (name, [parameter types], return type)
        self.loop_depth = 0
        self.statement_budget = 0
        # Половина программ — с упором на тексты, срезы, столбцы, `parallel`, `dynamic`.
        self.focus = self.random.choice([0.0, 0.3])

    # ----- Основа -----

    def emit(self, text):
        self.lines.append("    " * self.depth + text)

    def fresh(self, prefix="v"):
        self.counter += 1
        return f"{prefix}{self.counter}"

    def variables(self, wanted=None, mutable_only=False):
        found = []
        for scope in self.scopes:
            for name, kind, is_mutable in scope:
                if wanted is not None and kind != wanted:
                    continue
                if mutable_only and not is_mutable:
                    continue
                found.append(name)
        return found

    def declare(self, name, kind, is_mutable):
        self.scopes[-1].append((name, kind, is_mutable))

    def chance(self, probability):
        return self.random.random() < probability

    def pick(self, items):
        return self.random.choice(items)

    # ----- Литералы -----

    def integer_literal(self, kind):
        signed, bits = INTS[kind]
        low = -(1 << (bits - 1)) if signed else 0
        high = (1 << (bits - 1)) - 1 if signed else (1 << bits) - 1
        choice = self.random.random()
        if choice < 0.5:
            value = self.random.randint(max(low, -9), min(high, 9))
        elif choice < 0.7:
            value = self.pick([low, high, low + 1, high - 1, 0, 1])
        elif choice < 0.85:
            value = self.random.randint(low, high)
        else:
            shift = self.random.randint(0, bits - 1)
            value = (1 << shift) + self.pick([-1, 0, 1])
            value = max(low, min(high, value))
        return value

    def float_literal(self):
        choice = self.random.random()
        if choice < 0.5:
            return f"{self.random.randint(-20, 20)}.{self.pick(['0', '5', '25', '125', '75'])}"
        if choice < 0.7:
            return self.pick(["0.0", "1.0", "-1.0", "0.5", "2.0", "1.0e10", "1.0e-10", "3.0e38", "-3.0e38", "1.5e-45", "16777216.0", "0.1"])
        return f"{self.random.uniform(-1000, 1000):.4f}"

    def typed_literal(self, kind):
        """Литерал там, где тип задаёт место (значение объявления)."""
        if kind in INTS:
            return str(self.integer_literal(kind))
        if kind in FLOATS:
            return self.float_literal()
        return self.pick(["true", "false"])

    # ----- Выражения -----

    def expression(self, kind, depth):
        if kind in INTS:
            return self.integer_expression(kind, depth)
        if kind in FLOATS:
            return self.float_expression(kind, depth)
        return self.boolean_expression(depth)

    def leaf(self, kind):
        names = self.variables(kind)
        if names and self.chance(0.85):
            return self.pick(names)
        # Значение другого типа, приведённое к нужному.
        if kind in INTS:
            others = [k for k in INTS if k != kind and self.variables(k)]
            if others:
                other = self.pick(others)
                return f"{kind}.FromWrapping({self.pick(self.variables(other))})"
            floats = [k for k in FLOATS if self.variables(k)]
            if floats:
                other = self.pick(floats)
                return f"{kind}.FromChecked({self.pick(self.variables(other))}).Or({self.small(kind)})"
        if kind in FLOATS:
            others = [k for k in list(INTS) + FLOATS if k != kind and self.variables(k)]
            if others:
                other = self.pick(others)
                return f"{kind}.FromNearest({self.pick(self.variables(other))})"
        if kind == "boolean":
            for other in ALL_TYPES:
                names = self.variables(other)
                if names and other != "boolean":
                    name = self.pick(names)
                    literal = self.typed_literal(other)
                    return f"({name} {self.pick(['<', '<=', '>', '>=', '==', '!='])} {literal})"
            return self.pick(["true", "false"])
        names = self.variables(kind)
        if names:
            return self.pick(names)
        raise RuntimeError(f"no value of {kind}")

    def small(self, kind):
        signed, bits = INTS[kind]
        return str(self.random.randint(-9 if signed else 0, 9))

    def integer_expression(self, kind, depth):
        if depth <= 0 or self.chance(0.2):
            return self.leaf(kind)
        signed, bits = INTS[kind]
        choice = self.random.random()
        left = self.integer_expression(kind, depth - 1)

        def right():
            if self.chance(0.4):
                return str(self.integer_literal(kind)) if not signed else f"({self.integer_literal(kind)})"
            return self.integer_expression(kind, depth - 1)

        if choice < 0.10:
            # Проверяемые действия: чаще над малыми числами, иначе почти каждая программа
            # останавливалась бы по переполнению в самом начале.
            if self.chance(0.9):
                mask = 7 if bits == 8 else 63
                return f"(({left} & {mask}) {self.pick(['+', '-', '*']) if signed else self.pick(['+', '*'])} ({self.integer_expression(kind, depth - 1)} & {mask if bits > 8 else 7}))"
            return f"({left} {self.pick(['+', '-', '*'])} {right()})"
        if choice < 0.32:
            method = self.pick(["AddWrapping", "SubtractWrapping", "MultiplyWrapping"])
            return f"{left}.{method}({right()})"
        if choice < 0.40:
            method = self.pick(["AddSaturating", "SubtractSaturating"])
            return f"{left}.{method}({right()})"
        if choice < 0.46:
            method = self.pick(["AddChecked", "SubtractChecked", "MultiplyChecked"])
            return f"{left}.{method}({right()}).Or({self.small(kind)})"
        if choice < 0.54:
            divisor = f"({self.integer_expression(kind, depth - 1)} | 1)"
            if self.chance(0.3):
                value = self.integer_literal(kind)
                divisor = str(value if value not in (0, -1) else 3)
                if signed:
                    divisor = f"({divisor})"
            return f"({left} {self.pick(['/', '%'])} {divisor})"
        if choice < 0.66:
            return f"({left} {self.pick(['&', '|', '^'])} {right()})"
        if choice < 0.76:
            if self.chance(0.6):
                amount = str(self.random.randint(0, bits - 1))
            else:
                amount = f"({self.integer_expression(kind, depth - 1)} & {min(bits - 1, 127 if signed and bits == 8 else bits - 1)})"
            return f"({left} {self.pick(['<<', '>>'])} {amount})"
        if choice < 0.80:
            return f"(~{left})"
        if choice < 0.83 and signed:
            return f"(-{left})"
        if choice < 0.89:
            return f"{left}.{self.pick(['Minimum', 'Maximum'])}({right()})"
        if choice < 0.93:
            return f"{left}.{self.pick(['OnesCount', 'LeadingZerosCount', 'TrailingZerosCount'])}()"
        if choice < 0.95 and signed:
            return f"{left}.Absolute()"
        # Приведение из выражения другого типа.
        other = self.pick([k for k in ALL_TYPES if k != kind and k != "boolean"])
        if not self.has_any(other):
            return left
        inner = self.expression(other, depth - 1)
        if other in INTS:
            other_signed, other_bits = INTS[other]
            lossless = (other_signed == signed and other_bits <= bits) or (
                not other_signed and signed and other_bits < bits
            )
            if lossless and self.chance(0.6):
                return f"{kind}.From({inner})"
            if self.chance(0.3):
                return f"{kind}.FromChecked({inner}).Or({self.small(kind)})"
            return f"{kind}.FromWrapping({inner})"
        if self.chance(0.3) and ((other == "float32" and kind == "uint32") or (other == "float64" and kind == "uint64")):
            return f"Bits{other[5:]}({inner})"
        return f"{kind}.FromChecked({inner}).Or({self.small(kind)})"

    def has_any(self, kind):
        return bool(self.variables(kind))

    def float_expression(self, kind, depth):
        if depth <= 0 or self.chance(0.2):
            return self.leaf(kind)
        choice = self.random.random()
        left = self.float_expression(kind, depth - 1)

        def right():
            if self.chance(0.35):
                literal = self.float_literal()
                return f"({literal})" if literal.startswith("-") else literal
            return self.float_expression(kind, depth - 1)

        if choice < 0.06:
            # Степени двойки: `2·x` → `x + x`, `x / 2ᵏ` → `x · 2⁻ᵏ` (до бита то же).
            power = self.pick(["2.0", "0.5", "4.0", "1024.0", "0.125", "(-8.0)", "(-2.0)"])
            return self.pick([f"({left} * {power})", f"({power} * {left})", f"({left} / {power})"])
        if choice < 0.5:
            return f"({left} {self.pick(['+', '-', '*', '/'])} {right()})"
        if choice < 0.62:
            return f"{left}.{self.pick(['Minimum', 'Maximum'])}({right()})"
        if choice < 0.70:
            return f"{left}.{self.pick(['Absolute', 'SquareRoot', 'Floor', 'Ceiling', 'Truncate', 'Round'])}()"
        if choice < 0.75:
            return f"(-{left})"
        other = self.pick([k for k in ALL_TYPES if k != kind and k != "boolean"])
        if not self.has_any(other):
            return left
        inner = self.expression(other, depth - 1)
        if other == "float32" and kind == "float64" and self.chance(0.5):
            return f"float64.From({inner})"
        if kind == "float32" and other == "uint32" and self.chance(0.25):
            return f"float32.FromBits({inner})"
        if kind == "float64" and other == "uint64" and self.chance(0.25):
            return f"float64.FromBits({inner})"
        return f"{kind}.FromNearest({inner})"

    def boolean_expression(self, depth):
        if depth <= 0 or self.chance(0.15):
            return self.leaf("boolean")
        choice = self.random.random()
        if choice < 0.55:
            kind = self.pick([k for k in ALL_TYPES if k != "boolean" and self.has_any(k)] or ["boolean"])
            if kind == "boolean":
                return self.leaf("boolean")
            left = self.expression(kind, depth - 1)
            if self.chance(0.4):
                right = self.typed_literal(kind)
                if right.startswith("-"):
                    right = f"({right})"
            else:
                right = self.expression(kind, depth - 1)
            return f"({left} {self.pick(['<', '<=', '>', '>=', '==', '!='])} {right})"
        if choice < 0.8:
            operator = self.pick(["&&", "||"])
            return f"({self.boolean_expression(depth - 1)} {operator} {self.boolean_expression(depth - 1)})"
        if choice < 0.92:
            return f"(!{self.boolean_expression(depth - 1)})"
        return f"({self.boolean_expression(depth - 1)} {self.pick(['==', '!='])} {self.boolean_expression(depth - 1)})"

    # ----- Команды -----

    def key(self, name, kind):
        if kind in INTS:
            signed, bits = INTS[kind]
            if not signed and kind != "index":
                return f"uint64.From({name})"
            return f"uint64.FromWrapping({name})"
        if kind == "float32":
            return f"uint64.From(Bits32({name}))"
        if kind == "float64":
            return f"Bits64({name})"
        if kind == "Text":
            return f"KeyText({name})"
        return f"KeyBoolean({name})"

    def open_scope(self):
        self.scopes.append([])

    def close_scope(self):
        """Все переменные блока попадают в сумму: ни одно вычисление не пропадает."""
        for name, kind, _ in self.scopes[-1]:
            if kind in ALL_TYPES or kind == "Text":
                self.emit(f"acc = Mix(acc, {self.key(name, kind)})")
        self.scopes.pop()

    def block(self, statements):
        self.emit("{")
        self.depth += 1
        self.open_scope()
        for _ in range(statements):
            self.statement()
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def statement(self):
        self.statement_budget -= 1
        nested_allowed = self.depth < 5 and self.statement_budget > 0
        if nested_allowed and self.chance(self.focus):
            self.feature_statement()
            return
        choice = self.random.random()
        if choice < 0.40 or not nested_allowed:
            if choice < 0.28:
                self.declaration()
            else:
                self.assignment()
        elif choice < 0.50:
            self.emit(f"if ({self.boolean_expression(2)})")
            self.block(self.random.randint(1, 3))
            if self.chance(0.5):
                self.emit("else")
                self.block(self.random.randint(1, 3))
        elif choice < 0.60:
            self.for_range()
        elif choice < 0.64:
            self.while_loop()
        elif choice < 0.66:
            self.shape_loop()
        elif choice < 0.72:
            self.shape_match()
        elif choice < 0.76:
            self.pair_statement()
        elif choice < 0.78:
            self.vector_statement()
        elif choice < 0.80:
            self.body_statement()
        elif choice < 0.86:
            self.array_statement()
        elif choice < 0.90:
            self.call_statement()
        elif choice < 0.915:
            self.result_statement()
        elif choice < 0.93:
            self.helper_statement()
        elif choice < 0.95:
            self.difference_statement()
        elif choice < 0.985:
            self.feature_statement()
        else:
            self.loop_exit()

    def difference_statement(self):
        """Вычитание под условием, из которого оно не переполняется (`a - b` под `b < a`,
        `(a - b).Minimum(200) - k` под `b + k <= a`, `a - 1` под `a != 0`), — и изредка под
        условием, из которого это не следует (проверка должна остаться)."""
        kind = self.pick(["uint8", "uint16", "uint32", "uint64", "index"])
        left = self.fresh()
        right = self.fresh()
        self.emit(f"let {left} = {self.expression(kind, 2)}")
        self.declare(left, kind, False)
        self.emit(f"let {right} = {self.expression(kind, 2)}")
        self.declare(right, kind, False)
        offset = self.random.randint(0, 4)
        shape = self.random.random()
        if shape < 0.25:
            condition, value = f"{right} < {left}", f"{left} - {right}"
        elif shape < 0.45:
            condition, value = f"{left} >= {right}", f"{left} - {right}"
        elif shape < 0.65:
            condition = f"{right} + {offset} <= {left}"
            value = f"({left} - {right}).Minimum(200) - {offset}"
        elif shape < 0.8:
            condition, value = f"{left} != 0", f"{left} - 1"
        elif shape < 0.9:
            condition, value = f"{left} > {right}", f"{left} - {right} - 1"
        else:
            condition, value = f"{left} != {right}", f"{left} - {right}"
        result = self.fresh()
        self.emit(f"if ({condition})")
        self.emit("{")
        self.emit(f"    let {result} = {value}")
        self.emit(f"    acc = Mix(acc, {self.key(result, kind)})")
        self.emit("}")

    def declaration(self):
        kind = self.pick(ALL_TYPES)
        name = self.fresh()
        is_mutable = self.chance(0.5)
        if self.chance(0.15):
            value = self.typed_literal(kind)
        else:
            value = self.expression(kind, self.random.randint(1, 3))
        self.emit(f"{'mutable ' if is_mutable else ''}{kind} {name} = {value}")
        self.declare(name, kind, is_mutable)

    def assignment(self):
        names = [
            (name, kind)
            for scope in self.scopes
            for name, kind, is_mutable in scope
            if is_mutable and kind in ALL_TYPES
        ]
        if not names:
            self.declaration()
            return
        name, kind = self.pick(names)
        self.emit(f"{name} = {self.expression(kind, self.random.randint(1, 3))}")

    def for_range(self):
        name = self.fresh("i")
        count = self.random.randint(0, 6)
        if self.chance(0.3) and self.has_any("index"):
            bound = f"({self.leaf('index')} % 7)"
        else:
            bound = str(count)
        start = self.pick(["0", "0", "1", "2"])
        self.emit(f"for (index {name} in {start}..{bound})")
        self.emit("{")
        self.depth += 1
        self.open_scope()
        self.declare(name, "index", False)
        self.loop_depth += 1
        for _ in range(self.random.randint(1, 3)):
            self.statement()
        self.loop_depth -= 1
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def while_loop(self):
        name = self.fresh("n")
        kind = self.pick(["uint8", "int32", "uint32", "int64", "index"])
        limit = self.random.randint(1, 6)
        start = self.pick(["0", "0", "1", "2"])
        self.emit(f"mutable {kind} {name} = {start}")
        self.declare(name, kind, False)
        # Обещание числа шагов: иногда верное, иногда меньше нужного (остановка).
        step = self.pick(["1", "1", "2", "3"])
        promise = ""
        if self.chance(0.5):
            promise = f" maximum_iterations {self.random.randint(1, 8)}"
        test = self.pick([f"{name} < {limit}", f"{name} <= {limit}", f"{limit} > {name}", f"{name} + {step} <= {limit}"])
        if self.chance(0.3):
            # Два выхода из цикла в одно место.
            test = f"{test} && {self.boolean_expression(1)}"
        self.emit(f"while ({test}){promise}")
        self.emit("{")
        self.depth += 1
        self.open_scope()
        self.emit(f"{name} = {name} + {step}")
        self.loop_depth += 1
        for _ in range(self.random.randint(1, 3)):
            self.statement()
        self.loop_depth -= 1
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def shape_loop(self):
        """Цикл удвоения или деления пополам с обещанием числа шагов."""
        name = self.fresh("h")
        kind = self.pick(["uint8", "uint16", "uint32", "index"])
        bits = INTS[kind][1]
        promise = self.random.randint(bits - 2, bits + 2)
        if self.chance(0.5):
            self.emit(f"mutable {kind} {name} = {self.random.randint(0, 3)}")
            self.emit(f"while ({name} < {self.random.randint(1, (1 << bits) - 1)}) maximum_iterations {promise}")
            update = f"{name} * 2 + {self.random.randint(1, 2)}"
        else:
            self.emit(f"mutable {kind} {name} = {self.random.randint(1, (1 << bits) - 1)}")
            self.emit(f"while ({name} > {self.random.randint(0, 3)}) maximum_iterations {promise}")
            update = self.pick([f"({name} - 1) / 2", f"{name} / 2", f"{name} >> 1", f"{name} / 3"])
        self.declare(name, kind, False)
        self.emit("{")
        self.depth += 1
        self.open_scope()
        self.emit(f"acc = Mix(acc, {self.key(name, kind)})")
        self.emit(f"{name} = {update}")
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def loop_exit(self):
        if self.loop_depth == 0:
            self.assignment()
            return
        self.emit(f"if ({self.boolean_expression(2)})")
        self.emit("{")
        self.emit(f"    {self.pick(['break', 'continue'])}")
        self.emit("}")

    def shape_value(self):
        choice = self.random.random()
        if choice < 0.2:
            return "Shape.Dot"
        if choice < 0.45:
            return f"Shape.Line({self.expression('int16', 2)})"
        if choice < 0.75:
            return f"Shape.Box({self.expression('uint32', 2)}, {self.expression('int64', 2)})"
        return f"Shape.Blob({self.expression('float32', 2)})"

    def shape_match(self):
        shapes = self.variables("Shape")
        if not shapes or self.chance(0.4):
            name = self.fresh("s")
            is_mutable = self.chance(0.6)
            self.emit(f"{'mutable ' if is_mutable else ''}Shape {name} = {self.shape_value()}")
            self.declare(name, "Shape", is_mutable)
            self.emit(f"acc = Mix(acc, KeyShape({name}))")
            return
        mutable_shapes = self.variables("Shape", mutable_only=True)
        if mutable_shapes and self.chance(0.3):
            self.emit(f"{self.pick(mutable_shapes)} = {self.shape_value()}")
            return
        shape = self.pick(shapes)
        self.emit(f"match ({shape})")
        self.emit("{")
        self.depth += 1
        arms = [
            ("Dot", []),
            (f"Line({self.fresh('m')})", ["int16"]),
            (f"Box({self.fresh('m')}, {self.fresh('m')})", ["uint32", "int64"]),
            (f"Blob({self.fresh('m')})", ["float32"]),
        ]
        wildcard_from = self.random.randint(1, 4)
        for position, (pattern, kinds) in enumerate(arms):
            if position >= wildcard_from:
                self.emit("_ =>")
                self.block(self.random.randint(1, 2))
                break
            guard = ""
            if position < 3 and self.chance(0.2):
                # Ветка с условием не считается для полноты: в конце будет `_`.
                guard = f" if {self.boolean_expression(1)}"
                wildcard_from = min(wildcard_from, 3)
            self.emit(f"{pattern}{guard} =>")
            self.emit("{")
            self.depth += 1
            self.open_scope()
            for bound, kind in zip(re.findall(r"m\d+", pattern), kinds):
                self.declare(bound, kind, False)
            for _ in range(self.random.randint(1, 2)):
                self.statement()
            self.close_scope()
            self.depth -= 1
            self.emit("}")
        self.depth -= 1
        self.emit("}")

    def pair_value(self):
        return (
            f"Pair{{first: {self.expression('int32', 2)}, second: {self.expression('uint8', 2)}, "
            f"third: {self.expression('float32', 2)}, fourth: {self.expression('int64', 2)}}}"
        )

    def pair_statement(self):
        pairs = self.variables("Pair")
        nested = self.variables("Nested")
        choice = self.random.random()
        if not pairs or choice < 0.3:
            name = self.fresh("p")
            is_mutable = self.chance(0.7)
            self.emit(f"{'mutable ' if is_mutable else ''}Pair {name} = {self.pair_value()}")
            self.declare(name, "Pair", is_mutable)
            self.emit(f"acc = Mix(acc, KeyPair({name}))")
            return
        if choice < 0.45:
            name = self.fresh("q")
            is_mutable = self.chance(0.7)
            self.emit(
                f"{'mutable ' if is_mutable else ''}Nested {name} = Nested{{pair: {self.pick(pairs)}, "
                f"tag: {self.expression('uint16', 2)}, weight: {self.expression('float64', 2)}}}"
            )
            self.declare(name, "Nested", is_mutable)
            return
        fields = [("first", "int32"), ("second", "uint8"), ("third", "float32"), ("fourth", "int64")]
        field, kind = self.pick(fields)
        mutable_pairs = self.variables("Pair", mutable_only=True)
        mutable_nested = self.variables("Nested", mutable_only=True)
        if choice < 0.65 and mutable_pairs:
            self.emit(f"{self.pick(mutable_pairs)}.{field} = {self.expression(kind, 2)}")
        elif choice < 0.75 and mutable_nested:
            target = self.pick(mutable_nested)
            if self.chance(0.5):
                self.emit(f"{target}.pair.{field} = {self.expression(kind, 2)}")
            else:
                self.emit(f"{target}.pair = {self.pick(pairs)}")
        elif choice < 0.85 and nested:
            name = self.fresh()
            source = self.pick(nested)
            self.emit(f"{kind} {name} = {source}.pair.{field}")
            self.declare(name, kind, False)
            self.emit(f"acc = Mix(acc, KeyPair({source}.pair) ^ uint64.From({source}.tag) ^ Bits64({source}.weight))")
        else:
            name = self.fresh()
            self.emit(f"{kind} {name} = {self.pick(pairs)}.{field}")
            self.declare(name, kind, False)

    def body_value(self):
        return (
            f"Body{{place: {self.vector_expression('vector3_float32', 1)}, count: {self.expression('uint32', 2)}, "
            f"speed: {self.vector_expression('vector3_float32', 1)}, tag: {self.expression('uint8', 2)}}}"
        )

    def body_statement(self):
        """Массив структур с `vector3` и полями в его хвосте: записи полей в любом порядке."""
        if self.depth >= 4:
            self.assignment()
            return
        name = self.fresh("b")
        first = self.fresh()
        self.emit(f"Body {first} = {self.body_value()}")
        self.emit(f"match (work.NewArray({self.random.randint(1, 5)}, {first}))")
        self.emit("{")
        self.emit(f"    Ok({name}Found) =>")
        self.emit("    {")
        self.depth += 2
        self.open_scope()
        self.emit(f"var {name} = {name}Found")
        place = self.fresh("i")
        self.emit(f"for (index {place} in 0..{name}.count)")
        self.emit("{")
        for _ in range(self.random.randint(1, 5)):
            choice = self.random.random()
            if choice < 0.25:
                self.emit(f"    {name}[{place}].place = {name}[{place}].place + {self.vector_expression('vector3_float32', 1)}")
            elif choice < 0.45:
                self.emit(f"    {name}[{place}].count = {name}[{place}].count.AddWrapping({self.expression('uint32', 1)})")
            elif choice < 0.6:
                self.emit(f"    {name}[{place}].speed = {name}[{place}].speed.Scaled({self.expression('float32', 1)})")
            elif choice < 0.75:
                self.emit(f"    {name}[{place}].tag = {name}[{place}].tag ^ {self.expression('uint8', 1)}")
            elif choice < 0.9:
                self.emit(f"    {name}[{place}] = {self.body_value()}")
            else:
                self.emit(f"    acc = Mix(acc, KeyBody({name}[{place}]))")
        self.emit("}")
        item = self.fresh("e")
        self.emit(f"for (let {item} in {name})")
        self.emit("{")
        self.emit(f"    acc = Mix(acc, KeyBody({item}))")
        self.emit("}")
        self.close_scope()
        self.depth -= 2
        self.emit("    }")
        self.emit("    Error(_) => {}")
        self.emit("}")

    def array_statement(self):
        arrays = [
            (name, kind)
            for scope in self.scopes
            for name, kind, _ in scope
            if kind.startswith("Array<")
        ]
        if not arrays or self.chance(0.25):
            if self.depth >= 4:
                self.assignment()
                return
            element = self.pick(ALL_TYPES + ["Pair"])
            name = self.fresh("a")
            count = self.random.randint(1, 9)
            if element in ("int32", "uint8") and self.chance(0.08):
                count = self.random.randint(2048, 5000)
            initial = self.pair_value() if element == "Pair" else self.expression(element, 2)
            first = self.fresh()
            self.emit(f"{element} {first} = {initial}")
            self.emit(f"match (work.NewArray({count}, {first}))")
            self.emit("{")
            self.emit(f"    Ok({name}Found) =>")
            self.emit("    {")
            self.depth += 2
            self.open_scope()
            self.emit(f"var {name} = {name}Found")
            self.declare(name, f"Array<{element}>", True)
            for _ in range(self.random.randint(2, 5)):
                self.statement()
            # Все элементы — в сумму.
            item = self.fresh("e")
            self.emit(f"for (let {item} in {name})")
            self.emit("{")
            inner = "KeyPair(" + item + ")" if element == "Pair" else self.key(item, element)
            self.emit(f"    acc = Mix(acc, {inner})")
            self.emit("}")
            self.close_scope()
            self.depth -= 2
            self.emit("    }")
            self.emit("    Error(_) => {}")
            self.emit("}")
            return
        name, kind = self.pick(arrays)
        element = kind[6:-1]
        is_writable = name in self.variables(kind, mutable_only=True)
        if self.has_any("index") and self.chance(0.7):
            position = f"{self.expression('index', 2)} % {name}.count"
        else:
            position = f"{self.random.randint(0, 12)} % {name}.count"
        choice = self.random.random()
        if choice < 0.015:
            # Номер без остатка: может выйти за границы — остановка у всех трёх.
            position = str(self.random.randint(0, 10))
        if element == "Pair":
            if not is_writable:
                self.emit(f"acc = Mix(acc, KeyPair({name}[{position}]))")
            elif self.chance(0.5):
                self.emit(f"{name}[{position}] = {self.pair_value()}")
            elif self.chance(0.5):
                self.emit(f"{name}[{position}].first = {self.expression('int32', 2)}")
            else:
                self.emit(f"acc = Mix(acc, KeyPair({name}[{position}]))")
            return
        if choice < 0.12 and is_writable and self.depth < 5:
            # Одна запись в обеих ветвях: становится записью выбранного значения.
            place = self.fresh("p")
            self.emit(f"index {place} = {position}")
            self.declare(place, "index", False)
            self.emit(f"if ({self.boolean_expression(2)})")
            self.emit("{")
            self.emit(f"    {name}[{place}] = {self.expression(element, 2)}")
            self.emit("}")
            self.emit("else")
            self.emit("{")
            self.emit(f"    {name}[{place}] = {self.expression(element, 2)}")
            self.emit("}")
        elif choice < 0.55 and is_writable:
            self.emit(f"{name}[{position}] = {self.expression(element, 2)}")
        else:
            target = self.fresh()
            self.emit(f"{element} {target} = {name}[{position}]")
            self.declare(target, element, False)

    VECTORS = {"vector2_float32": "xy", "vector3_float32": "xyz", "vector4_float32": "xyzw"}

    def vector_expression(self, kind, depth):
        names = self.variables(kind)
        if depth <= 0 or not names and depth < 2:
            if names and self.chance(0.7):
                return self.pick(names)
            if self.chance(0.3):
                return f"{kind}.Filled({self.expression('float32', 1)})"
            parts = ", ".join(f"{part}: {self.expression('float32', 1)}" for part in self.VECTORS[kind])
            return f"{kind}{{{parts}}}"
        choice = self.random.random()
        left = self.vector_expression(kind, depth - 1)
        if choice < 0.5:
            return f"({left} {self.pick(['+', '-', '*', '/'])} {self.vector_expression(kind, depth - 1)})"
        if choice < 0.6:
            return f"(-{left})"
        if choice < 0.72:
            return f"{left}.Scaled({self.expression('float32', 1)})"
        if choice < 0.86:
            return f"{left}.{self.pick(['Minimum', 'Maximum'])}({self.vector_expression(kind, depth - 1)})"
        return f"{left}.{self.pick(['Absolute', 'SquareRoot'])}()"

    def vector_statement(self):
        kind = self.pick(list(self.VECTORS))
        names = self.variables(kind)
        mutable_names = self.variables(kind, mutable_only=True)
        choice = self.random.random()
        if not names or choice < 0.35:
            name = self.fresh("w")
            is_mutable = self.chance(0.7)
            self.emit(f"{'mutable ' if is_mutable else ''}{kind} {name} = {self.vector_expression(kind, 2)}")
            self.declare(name, kind, is_mutable)
            self.emit(f"acc = Mix(acc, KeyVector{kind[6]}({name}))")
        elif choice < 0.5 and mutable_names:
            self.emit(f"{self.pick(mutable_names)} = {self.vector_expression(kind, 2)}")
        elif choice < 0.65 and mutable_names:
            part = self.pick(self.VECTORS[kind])
            self.emit(f"{self.pick(mutable_names)}.{part} = {self.expression('float32', 2)}")
        elif choice < 0.8:
            target = self.fresh()
            method = self.pick([f"Dot({self.vector_expression(kind, 1)})", "Length()"])
            self.emit(f"float32 {target} = {self.vector_expression(kind, 1)}.{method}")
            self.declare(target, "float32", False)
        elif choice < 0.9:
            target = self.fresh()
            self.emit(f"float32 {target} = {self.pick(names)}.{self.pick(self.VECTORS[kind])}")
            self.declare(target, "float32", False)
        else:
            target = self.fresh()
            operator = self.pick(["==", "!="])
            self.emit(f"boolean {target} = {self.vector_expression(kind, 1)} {operator} {self.vector_expression(kind, 1)}")
            self.declare(target, "boolean", False)

    def helper_statement(self):
        target = self.fresh()
        choice = self.random.random()
        if choice < 0.3:
            kind = self.pick([k for k in ALL_TYPES if k != "boolean"])
            self.emit(f"{kind} {target} = Larger({self.expression(kind, 2)}, {self.expression(kind, 2)})")
            self.declare(target, kind, False)
        elif choice < 0.6:
            change = self.pick(["Twice", "Flip"])
            self.emit(f"int32 {target} = Apply({change}, {self.expression('int32', 2)}, {self.random.randint(0, 5)})")
            self.declare(target, "int32", False)
        elif choice < 0.8:
            self.emit(f"int64 {target} = ScoreWith(Adder{{amount: {self.expression('int64', 2)}}}, {self.expression('int64', 2)})")
            self.declare(target, "int64", False)
        else:
            scaler = f"Scaler{{factor: {self.expression('int32', 1)}, offset: {self.expression('int32', 1)}}}"
            self.emit(f"int64 {target} = ScoreWith({scaler}, {self.expression('int64', 2)})")
            self.declare(target, "int64", False)

    TEXTS = ["", "a", "hello world", "Flick 2026", "0123456789abcdef", "line one / line two", "x=1;y=22;z=333"]

    def template(self):
        parts = []
        for _ in range(self.random.randint(1, 4)):
            kind = self.pick(ALL_TYPES + ["Text"])
            if kind == "Text":
                texts = self.variables("Text")
                if not texts:
                    continue
                parts.append("{" + self.pick(texts) + "}")
            elif kind in FLOATS and self.chance(0.6):
                parts.append("{" + self.expression(kind, 1) + f":{self.random.randint(0, 8)}" + "}")
            else:
                parts.append("{" + self.expression(kind, 1) + "}")
            parts.append(self.pick([" ", ", ", "", " = ", "{{}}"]))
        return '$"' + "".join(parts) + '"'

    def feature_statement(self):
        choice = self.random.random()
        if choice < 0.30:
            self.text_statement()
        elif choice < 0.45:
            self.slice_statement()
        elif choice < 0.55:
            self.parallel_statement()
        elif choice < 0.67:
            target = self.fresh()
            scorer = self.pick([
                f"Adder{{amount: {self.expression('int64', 1)}}}",
                f"Scaler{{factor: {self.expression('int32', 1)}, offset: {self.expression('int32', 1)}}}",
            ])
            self.emit(f"mutable int64 {target} = {self.expression('int64', 1)}")
            self.declare(target, "int64", True)
            self.emit(f"match (work.NewDynamic<dynamic Scorer>({scorer}))")
            self.emit("{")
            self.emit(f"    Ok(scorer) => {target} = scorer.Score({target}) ^ scorer.Score({self.expression('int64', 1)})")
            self.emit("    Error(_) => {}")
            self.emit("}")
        elif choice < 0.80:
            pair = self.fresh("o")
            self.emit(f"match (Maybe({self.expression('int32', 2)}, {self.expression('float32', 1)}))")
            self.emit("{")
            guard = f" if {pair}.first > {self.random.randint(-5, 5)}" if self.chance(0.3) else ""
            self.emit(f"    Some({pair}){guard} =>")
            self.emit("    {")
            self.depth += 2
            self.open_scope()
            self.declare(pair, "Pair", False)
            self.emit(f"acc = Mix(acc, KeyPair({pair}))")
            self.statement()
            self.close_scope()
            self.depth -= 2
            self.emit("    }")
            self.emit("    _ => acc = acc + 3" if guard else "    None => acc = acc + 3")
            self.emit("}")
        elif choice < 0.90:
            self.columns_statement()
        else:
            self.bytes_statement()

    def text_statement(self):
        texts = self.variables("Text")
        choice = self.random.random()
        target = self.fresh("t")
        if not texts or choice < 0.25:
            is_mutable = self.chance(0.5)
            literal = self.pick(self.TEXTS)
            self.emit(f'{"mutable " if is_mutable else ""}Text {target} = "{literal}"')
            self.declare(target, "Text", is_mutable)
        elif choice < 0.5:
            source = self.pick(texts)
            start = self.fresh()
            end = self.fresh()
            self.emit(f"index {start} = {self.expression('index', 1)} % ({source}.byteCount + 1)")
            self.emit(f"index {end} = {start} + {self.expression('index', 1)} % ({source}.byteCount - {start} + 1)")
            self.declare(start, "index", False)
            self.declare(end, "index", False)
            self.emit(f"Text {target} = {source}.Part({start}, {end})")
            self.declare(target, "Text", False)
        elif choice < 0.7:
            other = self.pick(texts) if self.chance(0.5) else '"' + self.pick(self.TEXTS) + '"'
            self.emit(f"boolean {target} = {self.pick(texts)} {self.pick(['==', '!='])} {other}")
            self.declare(target, "boolean", False)
        elif choice < 0.8:
            self.emit(f"index {target} = {self.pick(texts)}.byteCount")
            self.declare(target, "index", False)
        else:
            self.emit(f'mutable Text {target} = "none"')
            self.declare(target, "Text", True)
            self.emit(f"match (work.TextOf({self.template()}))")
            self.emit("{")
            self.emit(f"    Ok(made) => {target} = made")
            self.emit("    Error(_) => {}")
            self.emit("}")

    def arrays(self):
        return [
            (name, kind)
            for scope in self.scopes
            for name, kind, _ in scope
            if kind.startswith("Array<")
        ]

    def slice_statement(self):
        arrays = [(name, kind) for name, kind in self.arrays() if name in self.variables(kind, mutable_only=True)]
        if not arrays:
            self.declaration()
            return
        source, kind = self.pick(arrays)
        start = self.fresh()
        end = self.fresh()
        part = self.fresh("a")
        self.emit(f"index {start} = {self.expression('index', 1)} % ({source}.count + 1)")
        self.emit(f"index {end} = {start} + {self.expression('index', 1)} % ({source}.count - {start} + 1)")
        self.declare(start, "index", False)
        self.declare(end, "index", False)
        self.emit(f"var {part} = {source}[{start}..{end}]")
        self.emit(f"if ({part}.count > 0)")
        self.emit("{")
        self.depth += 1
        self.open_scope()
        self.declare(part, kind, True)
        for _ in range(self.random.randint(1, 3)):
            self.array_statement()
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def parallel_statement(self):
        arrays = self.variables("Array<int32>", mutable_only=True)
        if not arrays:
            self.declaration()
            return
        self.emit("parallel")
        self.emit("{")
        self.emit(f"    Bump(split {self.pick(arrays)}, {self.expression('int32', 1)})")
        self.emit("}")

    def columns_statement(self):
        columns = self.variables("Columns")
        fields = [("first", "int32"), ("second", "uint8"), ("third", "float32"), ("fourth", "int64")]
        if not columns:
            if self.depth >= 4:
                self.assignment()
                return
            name = self.fresh("k")
            first = self.fresh("p")
            self.emit(f"Pair {first} = {self.pair_value()}")
            self.emit(f"match (work.NewColumns({self.random.randint(1, 9)}, {first}))")
            self.emit("{")
            self.emit(f"    Ok({name}Found) =>")
            self.emit("    {")
            self.depth += 2
            self.open_scope()
            self.emit(f"var {name} = {name}Found")
            self.declare(name, "Columns", True)
            for _ in range(self.random.randint(2, 5)):
                self.statement() if self.chance(0.5) else self.columns_statement()
            row = self.fresh("i")
            self.emit(f"for (index {row} in 0..{name}.count)")
            self.emit("{")
            self.emit(f"    acc = Mix(acc, KeyPair({name}[{row}]))")
            self.emit("}")
            self.close_scope()
            self.depth -= 2
            self.emit("    }")
            self.emit("    Error(_) => {}")
            self.emit("}")
            return
        name = self.pick(columns)
        place = f"{self.expression('index', 1)} % {name}.count"
        field, kind = self.pick(fields)
        choice = self.random.random()
        if choice < 0.3:
            self.emit(f"{name}[{place}].{field} = {self.expression(kind, 2)}")
        elif choice < 0.45:
            self.emit(f"{name}.{field}[{place}] = {self.expression(kind, 2)}")
        elif choice < 0.6:
            self.emit(f"{name}[{place}] = {self.pair_value()}")
        elif choice < 0.8:
            target = self.fresh()
            read = self.pick([f"{name}[{place}].{field}", f"{name}.{field}[{place}]"])
            self.emit(f"{kind} {target} = {read}")
            self.declare(target, kind, False)
        else:
            target = self.fresh("p")
            self.emit(f"Pair {target} = {name}[{place}]")
            self.declare(target, "Pair", False)
            self.emit(f"acc = Mix(acc, KeyPair({target}))")

    def bytes_statement(self):
        arrays = self.variables("Array<uint8>", mutable_only=True)
        if not arrays:
            self.declaration()
            return
        name = self.pick(arrays)
        bits = self.pick([16, 32, 64])
        order = self.pick(["Little", "Big"])
        self.emit(f"if ({name}.count >= 8)")
        self.emit("{")
        self.depth += 1
        self.open_scope()
        place = f"{self.expression('index', 1)} % ({name}.count - 7)"
        if self.chance(0.5):
            self.emit(f"{name}.Write{order}Endian{bits}({place}, {self.expression(f'uint{bits}', 2)})")
        else:
            target = self.fresh()
            self.emit(f"uint{bits} {target} = {name}.Read{order}Endian{bits}({place})")
            self.declare(target, f"uint{bits}", False)
        self.close_scope()
        self.depth -= 1
        self.emit("}")

    def call_statement(self):
        if not self.functions:
            self.declaration()
            return
        name, parameters, result = self.pick(self.functions)
        passed = []
        for kind in parameters:
            if kind in ALL_TYPES:
                passed.append(self.expression(kind, 2))
                continue
            # Составной параметр: значение того же вида из видимых (массив для
            # `exclusive` — изменяемый).
            plain = kind.replace("exclusive ", "")
            names = self.variables(plain, mutable_only=kind.startswith("exclusive "))
            if not names:
                self.declaration()
                return
            passed.append(self.pick(names))
        arguments = ", ".join(passed)
        target = self.fresh()
        self.emit(f"{result} {target} = {name}({arguments})")
        self.declare(target, result, False)

    def result_statement(self):
        target = self.fresh()
        choice = self.random.random()
        if choice < 0.5:
            self.emit(f"mutable int32 {target} = 0")
            self.emit(f"match ({self.pick(['Halve', 'Quarter'])}({self.expression('int32', 2)}))")
            self.emit("{")
            self.emit(f"    Ok(found) => {target} = found")
            self.emit(f"    Error(code) => {target} = int32.From(code) - 300")
            self.emit("}")
            self.declare(target, "int32", True)
        else:
            self.emit(f"uint16 {target} = Find({self.expression('uint16', 2)}).Or({self.random.randint(0, 9)})")
            self.declare(target, "uint16", False)

    # ----- Функции и программа -----

    def function(self, number):
        name = f"F{number}"
        parameters = [self.pick(ALL_TYPES) for _ in range(self.random.randint(1, 5))]
        # Иногда — массив, структура, перечисление или текст: такие функции не
        # встраиваются целиком, и значение приходит снаружи.
        if self.chance(0.6):
            parameters.insert(
                self.random.randint(0, len(parameters)),
                self.pick(self.AGGREGATES),
            )
        result = self.pick(ALL_TYPES)
        names = [f"p{position}" for position in range(len(parameters))]
        signature = ", ".join(f"{kind} {parameter}" for kind, parameter in zip(parameters, names))
        self.lines.append("")
        self.lines.append(f"function {result} {name}({signature})")
        self.lines.append("{")
        self.depth = 1
        self.scopes = [[]]
        for kind, parameter in zip(parameters, names):
            self.declare(parameter, kind.replace("exclusive ", ""), kind.startswith("exclusive "))
        self.emit("var acc = uint64.From(0)")
        # По значению каждого типа, чтобы выражению всегда было из чего расти.
        for kind in ALL_TYPES:
            constant = self.fresh("c")
            self.emit(f"{'mutable ' if self.chance(0.4) else ''}{kind} {constant} = {self.typed_literal(kind)}")
            self.scopes[0].append((constant, kind, self.lines[-1].lstrip().startswith("mutable")))
        self.emit("region work capacity 1048576")
        self.emit("{")
        self.depth += 1
        self.open_scope()
        self.statement_budget = self.random.randint(6, 40)
        for _ in range(self.random.randint(3, 14)):
            self.statement()
        self.close_scope()
        self.depth -= 1
        self.emit("}")
        self.scopes[0] = [entry for entry in self.scopes[0]]
        for parameter_name, kind, _ in self.scopes[0]:
            if kind in ALL_TYPES or kind == "Text":
                self.emit(f"acc = Mix(acc, {self.key(parameter_name, kind)})")
            elif kind in ("Pair", "Shape"):
                self.emit(f"acc = Mix(acc, Key{kind}({parameter_name}))")
        # Ответ функции зависит от всей суммы.
        if result in INTS:
            self.emit(f"return {result}.FromWrapping(acc)")
        elif result in FLOATS:
            self.emit(f"return {result}.FromNearest(acc & 0xFFFFFF) / 7.0")
        else:
            self.emit("return acc % 2 == 0")
        self.lines.append("}")
        self.functions.append((name, parameters, result))

    AGGREGATES = [
        "Array<int32>",
        "exclusive Array<int32>",
        "Array<float32>",
        "exclusive Array<float32>",
        "Array<uint8>",
        "exclusive Array<uint8>",
        "Pair",
        "Shape",
        "Text",
    ]

    def main_argument(self, kind):
        if kind in ALL_TYPES:
            return self.typed_literal(kind)
        plain = kind.replace("exclusive ", "")
        if plain == "Array<int32>":
            return "ints"
        if plain == "Array<float32>":
            return "floats"
        if plain == "Array<uint8>":
            return "bytes"
        if plain == "Pair":
            return f"Pair{{first: {self.integer_literal('int32')}, second: {self.integer_literal('uint8')}, third: {self.float_literal()}, fourth: {self.integer_literal('int64')}}}"
        if plain == "Shape":
            return self.pick(["Shape.Dot", f"Shape.Line({self.integer_literal('int16')})", f"Shape.Box({self.integer_literal('uint32')}, {self.integer_literal('int64')})", f"Shape.Blob({self.float_literal()})"])
        return '"' + self.pick(self.TEXTS) + '"'

    def program(self):
        self.lines = [PRELUDE]
        function_count = self.random.randint(2, 6)
        for number in range(function_count):
            self.function(number)
        self.lines.append("")
        self.lines.append("public may_block function int32 Main()")
        self.lines.append("{")
        self.scopes = [[]]
        self.lines.append("    region work capacity 1048576")
        self.lines.append("    {")
        counts = [self.random.randint(1, 12), self.random.randint(1, 12), self.random.randint(8, 24)]
        self.lines.append(
            f"        match (work.NewArray({counts[0]}, int32.From(3)), "
            f"work.NewArray({counts[1]}, float32.From(1.5)), work.NewArray({counts[2]}, uint8.From(9)))"
        )
        self.lines.append("        {")
        self.lines.append("            (Ok(foundInts), Ok(foundFloats), Ok(foundBytes)) =>")
        self.lines.append("            {")
        self.depth = 4
        self.emit("var ints = foundInts")
        self.emit("var floats = foundFloats")
        self.emit("var bytes = foundBytes")
        for name, parameters, result in self.functions:
            for _ in range(self.random.randint(1, 4)):
                arguments = []
                for kind in parameters:
                    literal = self.main_argument(kind)
                    arguments.append(literal)
                call = f"{name}({', '.join(arguments)})"
                shown = self.random.random()
                if shown < 0.5:
                    self.emit(f"Console.PrintLine({self.key(call, result)})")
                elif shown < 0.8 or result == "boolean":
                    self.emit(f"Console.PrintLine({call})")
                elif result in FLOATS:
                    self.emit(f'Console.PrintLine($"{{{call}:{self.random.randint(0, 9)}}} and {{{call}}}")')
                else:
                    self.emit(f'Console.PrintLine($"value {{{call}}}!")')
        # Массивы после всех вызовов: что в них записали функции.
        self.emit("var acc = uint64.From(0)")
        self.emit("for (let item in ints)")
        self.emit("{")
        self.emit("    acc = Mix(acc, uint64.FromWrapping(item))")
        self.emit("}")
        self.emit("for (let item in floats)")
        self.emit("{")
        self.emit("    acc = Mix(acc, uint64.From(Bits32(item)))")
        self.emit("}")
        self.emit("for (let item in bytes)")
        self.emit("{")
        self.emit("    acc = Mix(acc, uint64.From(item))")
        self.emit("}")
        self.emit("Console.PrintLine(acc)")
        self.lines.append("            }")
        self.lines.append("            _ => {}")
        self.lines.append("        }")
        self.lines.append("    }")
        self.depth = 1
        self.emit("return 0")
        self.lines.append("}")
        return "\n".join(self.lines) + "\n"


def run(flick, mode, path, timeout):
    environment = dict(os.environ)
    if "--unoptimized" in mode:
        # Без оптимизаций: ошибка оптимизатора видна как расхождение с остальными.
        mode = [flag for flag in mode if flag != "--unoptimized"]
        environment["FLICK_UNOPTIMIZED"] = "1"
    command = [flick, "run"] + mode + [path]
    try:
        done = subprocess.run(command, capture_output=True, timeout=timeout, env=environment)
    except subprocess.TimeoutExpired:
        return "TIMEOUT"
    output = done.stdout.decode("utf-8", "replace")
    errors = done.stderr.decode("utf-8", "replace")
    if "error(s)" in errors and " 0 error(s)" not in errors:
        return "COMPILE ERROR\n" + errors
    stops = []
    for line in errors.splitlines():
        if "stopped" in line:
            # Слова у интерпретатора подробнее; сверяется место. Цепочка вызовов не
            # сверяется: встроенная функция в ней не видна.
            stops.append("stopped" + (line[line.rindex(" at ") :] if " at " in line else line))

    if done.returncode not in (0, 101) and not stops:
        return f"CRASH code {done.returncode}\n{output}\n{errors[-3000:]}"
    return f"code {done.returncode}\n{output}" + "\n".join(stops)


MODES = {
    "plain": ["--interpreter", "--unoptimized"],
    "interpreter": ["--interpreter"],
    "cranelift": ["--cranelift"],
    "own": [],
}


def check(arguments, seed):
    text = Generator(seed).program()
    path = os.path.join(arguments.out, f"case{seed}.flick")
    with open(path, "w", encoding="utf-8") as file:
        file.write(text)
    answers = {name: run(arguments.flick, mode, path, arguments.timeout) for name, mode in MODES.items()}
    values = list(answers.values())
    is_same = all(value == values[0] for value in values)
    is_bad = not is_same or values[0].startswith(("COMPILE", "CRASH", "TIMEOUT"))
    if not is_bad:
        os.remove(path)
        return None
    with open(os.path.join(arguments.out, f"case{seed}.txt"), "w", encoding="utf-8") as file:
        for name, answer in answers.items():
            file.write(f"===== {name}\n{answer}\n")
    kind = "differs" if not is_same else values[0].split("\n")[0]
    return f"seed {seed}: {kind}"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--flick", default="target/release/flick")
    parser.add_argument("--count", type=int, default=100)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--out", default="/tmp/flick-fuzz")
    parser.add_argument("--timeout", type=float, default=60)
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 2)
    parser.add_argument("--print", type=int, help="print the program of this seed and exit")
    arguments = parser.parse_args()
    if arguments.print is not None:
        sys.stdout.write(Generator(arguments.print).program())
        return
    os.makedirs(arguments.out, exist_ok=True)
    found = 0
    with ThreadPoolExecutor(arguments.jobs) as pool:
        seeds = range(arguments.seed, arguments.seed + arguments.count)
        for report in pool.map(lambda seed: check(arguments, seed), seeds):
            if report:
                found += 1
                print(report, flush=True)
    print(f"{arguments.count} programs, {found} findings")


if __name__ == "__main__":
    main()
