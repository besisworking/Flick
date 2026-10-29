"""Эталоны кратчайшей записи дробных чисел для `library/standard/text/number_text_tests.flick`.

Цифры даёт Python (`repr` для float64 — алгоритм Гэя, numpy Dragon4 `unique=True` для float32),
запись — правила JavaScript `Number.prototype.toString`. Запуск: `python3 make_tests.py`.
"""

import random
import struct
from decimal import Decimal
from pathlib import Path

import numpy

OUTPUT = Path(__file__).resolve().parents[2] / "library/standard/text/number_text_tests.flick"


def javascript_form(digits: str, point: int, negative: bool) -> str:
    """Цифры `0.d1d2… × 10^point` — как в JavaScript."""
    sign = "-" if negative else ""
    count = len(digits)
    if count <= point <= 21:
        return sign + digits + "0" * (point - count)
    if 0 < point <= 21:
        return sign + digits[:point] + "." + digits[point:]
    if -6 < point <= 0:
        return sign + "0." + "0" * (-point) + digits
    exponent = point - 1
    mark = "+" if exponent >= 0 else "-"
    body = digits[0] + ("." + digits[1:] if count > 1 else "")
    return sign + body + "e" + mark + str(abs(exponent))


def shortest(text: str, negative: bool) -> str:
    sign, digit_tuple, exponent = Decimal(text).normalize().as_tuple()
    digits = "".join(map(str, digit_tuple))
    return javascript_form(digits, len(digits) + exponent, negative)


def format64(bits: int) -> str:
    value = struct.unpack("<d", struct.pack("<Q", bits))[0]
    negative = bits >> 63 == 1
    if value != value:
        return "NaN"
    if value in (float("inf"), float("-inf")):
        return "-inf" if negative else "inf"
    if value == 0:
        return "-0" if negative else "0"
    return shortest(repr(abs(value)), negative)


def format32(bits: int) -> str:
    value = numpy.frombuffer(struct.pack("<I", bits), dtype=numpy.float32)[0]
    negative = bits >> 31 == 1
    if numpy.isnan(value):
        return "NaN"
    if numpy.isinf(value):
        return "-inf" if negative else "inf"
    if value == 0:
        return "-0" if negative else "0"
    return shortest(numpy.format_float_scientific(abs(value), unique=True), negative)


def bits64(value: float) -> int:
    return struct.unpack("<Q", struct.pack("<d", value))[0]


def bits32(value: float) -> int:
    return struct.unpack("<I", struct.pack("<f", value))[0]


def main() -> None:
    generator = random.Random(20261029)
    special64 = [0.0, -0.0, 1.0, -1.0, 0.1, 0.2, 0.3, 1 / 3, 100.0, 123456.0, 1e21, 1e20,
                 123456789012345678901.0, 1e-6, 1e-7, 1.5e-7, 0.000001234, 5e-324, 2.2250738585072014e-308,
                 2.225073858507201e-308, 1.7976931348623157e308, 9007199254740992.0,
                 9007199254740993.0, 2.0 ** 60, 2.0 ** -60, 1e23, 8.41e21, 5e-310,
                 float("inf"), float("-inf"), 0.5, 2.5, 1e-323, 4.35, 0.07, 299792458.0]
    cases64 = [bits64(value) for value in special64] + [0x7FF8000000000000, 0x0010000000000000,
                                                        0x0000000000000001, 0x000FFFFFFFFFFFFF]
    for _ in range(400):
        cases64.append(generator.getrandbits(64))
    for _ in range(200):
        # Числа обычного размера: игры чаще всего пишут именно их.
        exponent = generator.randint(1023 - 30, 1023 + 30)
        cases64.append((generator.getrandbits(1) << 63) | (exponent << 52) | generator.getrandbits(52))
    for _ in range(100):
        cases64.append(bits64(round(generator.uniform(-1000, 1000), generator.randint(0, 4))))
    special32 = [0.1, 0.2, 1.0, 1e-45, 3.4028235e38, 1.1754944e-38, 16777216.0, 16777218.0, 0.3, 1e10]
    cases32 = [bits32(value) for value in special32] + [0x80000000, 0x7FC00000, 0xFF800000, 0x00000001]
    for _ in range(400):
        cases32.append(generator.getrandbits(32))
    for _ in range(100):
        cases32.append(bits32(round(generator.uniform(-100, 100), generator.randint(0, 3))))

    def text_constant(name: str, lines: list[str]) -> str:
        return f'constant Text {name} = "' + "\\n".join(lines) + '"\n'

    def number_constant(name: str, kind: str, values: list[int]) -> str:
        rows = []
        for start in range(0, len(values), 4):
            rows.append("    " + ", ".join(f"0x{value:X}" for value in values[start:start + 4]) + ",")
        rows[-1] = rows[-1].rstrip(",")
        return f"constant Array<{kind}> {name} = [\n" + "\n".join(rows) + "\n]\n"

    parts = [
        "module standard.text\n\n",
        "// Создан tools/number_tests/make_tests.py: кратчайшие цифры — от Python (float64) и numpy\n",
        "// (float32), запись — по правилам JavaScript. Числа заданы битами.\n\n",
        number_constant("Float64Cases", "uint64", cases64),
        "\n",
        text_constant("Float64Expected", [format64(bits) for bits in cases64]),
        "\n",
        number_constant("Float32Cases", "uint32", cases32),
        "\n",
        text_constant("Float32Expected", [format32(bits) for bits in cases32]),
        TESTS,
    ]
    OUTPUT.write_text("".join(parts))


TESTS = """
test Float64IsWrittenWithShortestDigits
{
    region frame capacity 4096
    {
        var line = match (TextBuilder.Create(frame, 64))
        {
            Ok(builder) => builder
            Error(_) => return
        }
        mutable index start = 0
        let expected = Float64Expected.Bytes()
        for (let bits in Float64Cases)
        {
            line.Clear()
            Test.Expect(line.AppendFloat64(float64.FromBits(bits)))
            Test.Expect(SameLine(line, expected, start))
            start = start + line.ByteCount() + 1
        }
        Test.Expect(start == expected.count + 1)
    }
}

test Float32IsWrittenWithShortestDigits
{
    region frame capacity 4096
    {
        var line = match (TextBuilder.Create(frame, 64))
        {
            Ok(builder) => builder
            Error(_) => return
        }
        mutable index start = 0
        let expected = Float32Expected.Bytes()
        for (let bits in Float32Cases)
        {
            line.Clear()
            Test.Expect(line.AppendFloat32(float32.FromBits(bits)))
            Test.Expect(SameLine(line, expected, start))
            start = start + line.ByteCount() + 1
        }
        Test.Expect(start == expected.count + 1)
    }
}

test ShortNumbersReadBack
{
    region frame capacity 4096
    {
        var line = match (TextBuilder.Create(frame, 64))
        {
            Ok(builder) => builder
            Error(_) => return
        }
        for (let bits in Float64Cases)
        {
            let value = float64.FromBits(bits)
            line.Clear()
            Test.Expect(line.AppendFloat64(value))
            let text = match (line.ToText(frame))
            {
                Ok(text) => text
                Error(_) => return
            }
            if (value == value && value - value == 0.0)
            {
                match (float64.Parse(text))
                {
                    Some(back) => Test.Expect(back.Bits() == bits)
                    None => Test.Expect(false)
                }
            }
        }
    }
}

test NumbersThatDoNotFitAreNotWritten
{
    region frame capacity 1024
    {
        var short = match (TextBuilder.Create(frame, 4))
        {
            Ok(builder) => builder
            Error(_) => return
        }
        Test.Expect(!short.AppendFloat64(0.125))
        Test.Expect(short.ByteCount() == 0)
        Test.Expect(short.AppendFloat64(0.25))
        Test.Expect(!short.AppendFloat64(1.0))
        Test.Expect(short.ByteCount() == 4)
        short.Clear()
        Test.Expect(!short.AppendFloat32(-1e-7))
        Test.Expect(!short.AppendFloat64(1e21))
        Test.Expect(short.AppendFloat64(1e300) == false)
        Test.Expect(short.ByteCount() == 0)
    }
}

/// Собранная строка совпадает со строкой эталона, которая начинается с `start`.
function boolean SameLine(TextBuilder line, Array<uint8> expected, index start)
{
    let count = line.ByteCount()
    if (start + count > expected.count)
    {
        return false
    }
    if (start + count < expected.count && expected[start + count] != 10)
    {
        return false
    }
    for (let offset in 0..count)
    {
        if (line.buffer[offset] != expected[start + offset])
        {
            return false
        }
    }
    return true
}
"""

if __name__ == "__main__":
    main()
