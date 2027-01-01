# Flick message codes

Every message of the compiler has a stable code: `error[unknown-name]`. `flick explain <code>`
prints its section: what it means, a program that gets it, and the same program fixed. A test
checks every section: the first example must get this code, the second must check cleanly.
In examples, `⇥` stands for a tab character and `␍` for a carriage return; a line
`// file: name.flick` starts another file of the same program.

## unclosed-text-value

A value inside a text with values (`$"…{value}…"`) is not closed with `}` on the same line.

```flick
module example

may_block function void Show(int32 score)
{
    Console.PrintLine($"Score: {score
}
```

Close the value with `}`:

```flick
module example

may_block function void Show(int32 score)
{
    Console.PrintLine($"Score: {score}")
}
```

## stray-carriage-return

The file has a carriage return (`\r`) that is not followed by a line feed. Flick lines end with
`\n` or `\r\n`. In the example, `␍` marks the carriage return.

```flick
module example

function int32 One()
{
    return␍ 1
}
```

Remove the stray character (most editors do it when the file is saved with one kind of line ends):

```flick
module example

function int32 One()
{
    return 1
}
```

## block-comment

Flick has no block comments `/* … */`: a comment starts with `//` and goes to the end of the line.

```flick
module example

/* The answer. */
function int32 Answer()
{
    return 42
}
```

Start every comment line with `//` (`///` documents the declaration below):

```flick
module example

/// The answer.
function int32 Answer()
{
    return 42
}
```

## malformed-number

A number literal is written wrongly: `0x` or `0b` without digits, a binary digit other than 0
and 1, `_` not between two digits, or letters right after the number.

```flick
module example

function uint32 Mask()
{
    return 0x
}
```

Write the digits; `_` only separates digits (`1_000_000`):

```flick
module example

function uint32 Mask()
{
    return 0xFF
}
```

## lone-closing-brace

A text with values has a `}` that closes nothing. In `$"…"` braces mark values.

```flick
module example

may_block function void Show(int32 score)
{
    Console.PrintLine($"score } {score}")
}
```

Write `}}` for the brace itself (and `{{` for `{`):

```flick
module example

may_block function void Show(int32 score)
{
    Console.PrintLine($"score }} {score}")
}
```

## unterminated-text

A text literal has no closing `"` on its line. A text cannot span lines; write `\n` for a line break.

```flick
module example

function Text Greeting()
{
    return "Hello
}
```

Close the text on the same line:

```flick
module example

function Text Greeting()
{
    return "Hello"
}
```

## unknown-escape

A text has an escape sequence that Flick does not know. Known ones: `\n` `\r` `\t` `\\` `\"` `\0`.

```flick
module example

function Text Path()
{
    return "C:\games"
}
```

Write `\\` for a backslash:

```flick
module example

function Text Path()
{
    return "C:\\games"
}
```

## semicolon

Flick does not use semicolons: a statement ends at the end of its line. The fix removes the `;`
when nothing else follows it on the line.

```flick
module example

function int32 Five()
{
    let five = 5;
    return five
}
```

Remove the `;`; put a second statement on its own line:

```flick
module example

function int32 Five()
{
    let five = 5
    return five
}
```

## unexpected-character

The code has a character that is not part of Flick, for example typographic quotes `“…”`.

```flick
module example

function Text Greeting()
{
    return “Hello”
}
```

Use plain ASCII quotes and operators:

```flick
module example

function Text Greeting()
{
    return "Hello"
}
```

## non-ascii-name

A name has a letter outside ASCII. Names are ASCII letters, digits and `_`; texts and comments
can hold any characters.

```flick
module example

function int32 Speed()
{
    let скорость = 5
    return скорость
}
```

Use an English name:

```flick
module example

function int32 Speed()
{
    let speed = 5
    return speed
}
```

## tab-character

The code has a tab. Flick indents with 4 spaces; the fix replaces each tab with 4 spaces.
In the example, `⇥` marks the tab.

```flick
module example

function int32 One()
{
⇥return 1
}
```

Indent with spaces (`flick format` does it for the whole program):

```flick
module example

function int32 One()
{
    return 1
}
```

## missing-module-declaration

A Flick file must begin with `module` and the module's name.

```flick
function int32 One()
{
    return 1
}
```

Add the `module` line; the name is lower case with dots (`game.simulation`):

```flick
module example

function int32 One()
{
    return 1
}
```

## duplicate-module-declaration

A file has a second `module` line. One file is part of exactly one module.

```flick
module example
module other

function int32 One()
{
    return 1
}
```

Keep one `module` line; put the other module in its own file:

```flick
module example

function int32 One()
{
    return 1
}
```

## expected-end-of-line

Something follows a complete statement on the same line. Every statement goes on its own line.

```flick
module example

function int32 Sum()
{
    let first = 1 let second = 2
    return first + second
}
```

Put each statement on its own line:

```flick
module example

function int32 Sum()
{
    let first = 1
    let second = 2
    return first + second
}
```

## trailing-comma

A list ends with a comma. Flick has no trailing commas; the fix removes it.

```flick
module example

function int32 Sum(int32 first, int32 second)
{
    return first + second
}

function int32 Three()
{
    return Sum(1, 2,)
}
```

Remove the comma after the last element:

```flick
module example

function int32 Sum(int32 first, int32 second)
{
    return first + second
}

function int32 Three()
{
    return Sum(1, 2)
}
```

## unexpected-token

The parser expected one thing and found another: the message says what was expected.

```flick
module example

function int32 Two()
{
    return 1 +
}
```

Complete the construct:

```flick
module example

function int32 Two()
{
    return 1 + 1
}
```

## needs-parentheses

The order of operators is not obvious, so Flick asks for parentheses: `&&` mixed with `||`,
bit operators mixed with comparisons, chained ranges and similar.

```flick
module example

function boolean Ready(boolean loaded, boolean paused, boolean forced)
{
    return loaded && paused || forced
}
```

Add parentheses to show the intended grouping:

```flick
module example

function boolean Ready(boolean loaded, boolean paused, boolean forced)
{
    return (loaded && paused) || forced
}
```

## misplaced-public

`public` stands before something that cannot be public, such as `import` or `extend`. Mark the
declarations inside `extend` instead.

```flick
module example

struct Point
{
    int32 x
}

public extend Point
{
    function int32 X(this)
    {
        return this.x
    }
}
```

Put `public` on the methods (and types) that other modules use:

```flick
module example

public struct Point
{
    public int32 x
}

extend Point
{
    public function int32 X(this)
    {
        return this.x
    }
}
```

## duplicate-effect

An effect (`realtime`, `may_block`, `touches_hardware`, `compile_time`…) is written twice.

```flick
module example

realtime realtime function int32 One()
{
    return 1
}
```

Write each effect once:

```flick
module example

realtime function int32 One()
{
    return 1
}
```

## misplaced-this

`this` is a parameter only of methods: functions inside `extend TypeName { … }`, and it comes
first.

```flick
module example

struct Point
{
    int32 x
}

function int32 X(shared this)
{
    return 1
}
```

Declare the method inside `extend`:

```flick
module example

struct Point
{
    int32 x
}

extend Point
{
    function int32 X(this)
    {
        return this.x
    }
}
```

## invalid-shader-setting

A shader has an unknown or repeated setting. A fragment shader has `blend: replace`,
`blend: alpha` or `blend: add` and `faces: both` or `faces: front`; a vertex shader has only
`instance: parameter`.

```flick
module example

struct Pixel
{
    vector4_float32 position
    vector4_float32 tint
}

fragment(blend: alfa) function vector4_float32 Glass(Pixel pixel)
{
    return pixel.tint
}
```

Use a known setting:

```flick
module example

struct Pixel
{
    vector4_float32 position
    vector4_float32 tint
}

fragment(blend: alpha) function vector4_float32 Glass(Pixel pixel)
{
    return pixel.tint
}
```

## invalid-kernel-group

The group of a kernel is wrong: it has 1, 2 or 3 dimensions of positive decimal numbers
(`kernel(64)`, `kernel(8, 8)`), at most 1024 threads in all.

```flick
module example

kernel(64, 64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = values[thread.index] * 2.0
}
```

Choose a group of at most 1024 threads:

```flick
module example

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = values[thread.index] * 2.0
}
```

## invalid-extend

`extend` is used wrongly: it holds only functions (methods), cannot be nested, extends a
struct, an enum or a distinct type of this module, and does not repeat the type parameters'
contracts.

```flick
module example

struct Point
{
    int32 x
}

extend Point
{
    struct Offset
    {
        int32 x
    }
}
```

Declare types outside `extend`; keep only methods inside:

```flick
module example

struct Point
{
    int32 x
}

struct Offset
{
    int32 x
}
```

## cannot-assign

Something that cannot change is assigned or changed: a `let` variable, a parameter that is not
`exclusive`, a constant, a temporary value or a slice.

```flick
module example

function int32 Next(int32 value)
{
    let result = value
    result = result + 1
    return result
}
```

Declare the variable `mutable` (or pass the parameter as `exclusive`):

```flick
module example

function int32 Next(int32 value)
{
    mutable int32 result = value
    result = result + 1
    return result
}
```

## invalid-type-parameters

A list of type parameters is wrong: it is empty (`<>`), or contracts are not followed by the
parameter's name (`<Comparable + Hashable T>`).

```flick
module example

struct Box<>
{
    int32 value
}
```

Remove `<>`, or name the parameters:

```flick
module example

struct Box<T>
{
    T value
}
```

## invalid-value-literal

A value in braces is written wrongly: fields are mixed named and positional, a field is given
twice or missing, or the type cannot be created with braces here.

```flick
module example

struct Point
{
    int32 x
    int32 y
}

function Point Corner()
{
    return Point{x: 1, 2}
}
```

Name every field (`Type{name: value}`), or give one positional value for a type with one field:

```flick
module example

struct Point
{
    int32 x
    int32 y
}

function Point Corner()
{
    return Point{x: 1, y: 2}
}
```

## duplicate-declaration

A name is declared twice in one place: two declarations in a module, two variants or methods
of a type, or a local name that would hide another. Flick does not let one name hide another.

```flick
module example

function int32 Twice(int32 value)
{
    let value = value * 2
    return value
}
```

Choose a different name:

```flick
module example

function int32 Twice(int32 value)
{
    let doubled = value * 2
    return doubled
}
```

## naming-style

A name breaks Flick's naming style: types, functions, methods, variants and constants are
`PascalCase`, variables, parameters and fields are `camelCase`, modules are `lower.case`.
The help says the right spelling.

```flick
module example

function int32 add_one(int32 value)
{
    return value + 1
}
```

Rename it:

```flick
module example

function int32 AddOne(int32 value)
{
    return value + 1
}
```

## unknown-name

A value name is not declared here: a typo, a variable of another block, or a declaration of
another module that is not imported.

```flick
module example

function int32 Total(int32 count)
{
    return cout * 2
}
```

Fix the name, declare it, or import it (`import module.Name`):

```flick
module example

function int32 Total(int32 count)
{
    return count * 2
}
```

## unknown-type

A type name is not declared here.

```flick
module example

function Vector2 Zero()
{
    return Vector2{x: 0.0, y: 0.0}
}
```

Declare the type or import it:

```flick
module example

struct Vector2
{
    float32 x
    float32 y
}

function Vector2 Zero()
{
    return Vector2{x: 0.0, y: 0.0}
}
```

## unknown-module

A module path names no module of the program or of the standard library.

```flick
module example

import geometri.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

Fix the module's name:

```flick
module example

import geometry.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

## unknown-module-member

A module has no declaration with this name.

```flick
module example

import geometry.Pont

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

Fix the declaration's name:

```flick
module example

import geometry.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

## unknown-variant

An enum has no variant with this name.

```flick
module example

enum Direction
{
    Left
    Right
}

function Direction Start()
{
    return Direction.Up
}
```

Use one of its variants (the help lists a similar one), or add the variant to the enum:

```flick
module example

enum Direction
{
    Left
    Right
}

function Direction Start()
{
    return Direction.Left
}
```

## unknown-contract

A contract name in type parameters (`<Comparable T>`) is not declared. Built-in contracts:
`Equatable`, `Comparable`, `Hashable`, `Number`, `Integer`, `Float`.

```flick
module example

function T Larger<Comparabel T>(T first, T second)
{
    if (first > second)
    {
        return first
    }
    return second
}
```

Fix the contract's name:

```flick
module example

function T Larger<Comparable T>(T first, T second)
{
    if (first > second)
    {
        return first
    }
    return second
}
```

## unknown-permission

`hardware_permissions` lists a permission that does not exist.

```flick
module example

hardware_permissions
{
    port_ios
}
```

Use a known permission (`port_io`, `dma_memory`, `interrupts`, `concurrency_primitives`…; see
`docs/hardware-access-v1.md`):

```flick
module example

hardware_permissions
{
    port_io
}
```

## invalid-import

`import` names something it cannot bring in: it brings in one declaration of another module
(`import geometry.Point`), not a whole module; declarations of the standard library are imported
the same way.

```flick
module example

import geometry

function int32 Origin()
{
    return 0
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

Import the declaration itself:

```flick
module example

import geometry.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

## unnecessary-import

An import brings in a declaration of the same module: it is visible without importing.

```flick
module example

import example.Point

struct Point
{
    int32 x
}

function Point Origin()
{
    return Point{x: 0}
}
```

Remove the import:

```flick
module example

struct Point
{
    int32 x
}

function Point Origin()
{
    return Point{x: 0}
}
```

## unused-import

An imported name is never used in the file.

```flick
module example

import geometry.Point

function int32 Zero()
{
    return 0
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

Remove the import (or use the name):

```flick
module example

function int32 Zero()
{
    return 0
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

## unused-name

A variable, parameter or pattern value is never used.

```flick
module example

function int32 Score(int32 hits, int32 misses)
{
    let bonus = 10
    return hits * 2 - misses
}
```

Remove it, use it, or write `_` for a pattern value you do not need:

```flick
module example

function int32 Score(int32 hits, int32 misses)
{
    return hits * 2 - misses
}
```

## not-public

A declaration, field or method of another module is used, but it is not `public`.

```flick
module example

import geometry.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

struct Point
{
    int32 x
}
```

Add `public` to the declaration (and to the fields that other modules use):

```flick
module example

import geometry.Point

function Point Origin()
{
    return Point{x: 0}
}
// file: geometry.flick
module geometry

public struct Point
{
    public int32 x
}
```

## wrong-kind-of-name

A name is used as something it is not: a function as a type, a type as a value, a module as a
declaration, a method as a field.

```flick
module example

function int32 Count()
{
    return 3
}

function Count Twice()
{
    return Count() * 2
}
```

Use the name for what it is:

```flick
module example

function int32 Count()
{
    return 3
}

function int32 Twice()
{
    return Count() * 2
}
```

## outside-loop

`break` or `continue` stands outside a loop.

```flick
module example

function int32 First(boolean ready)
{
    if (ready)
    {
        break
    }
    return 1
}
```

Leave a function with `return`; `break` and `continue` work only in `for`, `while` and `loop`:

```flick
module example

function int32 First(boolean ready)
{
    if (ready)
    {
        return 0
    }
    return 1
}
```

## invalid-contract

A contract is declared wrongly: every method of a contract takes `this`.

```flick
module example

contract Shape
{
    function float32 Area()
}
```

Add `this` (or `exclusive this`) to the method:

```flick
module example

contract Shape
{
    function float32 Area(this)
}
```

## invalid-pattern

A pattern of `match` is wrong: an alternative with `|` names values, the number of values does
not match, or a variant pattern is used on a value that is not an enum.

```flick
module example

function int32 Known(Option<int32> value)
{
    return match (value)
    {
        Some(number) | None => 1
    }
}
```

Use `_` in alternatives, or give each alternative its own arm:

```flick
module example

function int32 Known(Option<int32> value)
{
    return match (value)
    {
        Some(_) | None => 1
    }
}
```

## type-mismatch

A value has another type than the place needs. Flick converts numbers only where no value is
lost; otherwise convert explicitly (`int64.From(x)`, `uint8.FromChecked(x)`).

```flick
module example

function int32 Count(boolean ready)
{
    return ready
}
```

Give a value of the needed type:

```flick
module example

function int32 Count(boolean ready)
{
    if (ready)
    {
        return 1
    }
    return 0
}
```

## unknown-member

A type has no field, method or register with this name (the help suggests a similar one).

```flick
module example

struct Point
{
    int32 x
    int32 y
}

function int32 Depth(Point point)
{
    return point.z
}
```

Use a member the type has, or add it:

```flick
module example

struct Point
{
    int32 x
    int32 y
}

function int32 Depth(Point point)
{
    return point.y
}
```

## operator-not-supported

An operator is applied to a type that does not have it: `+` to `boolean`, `<` to a type
parameter without `Comparable`, `*` to a struct without `operator(*)`.

```flick
module example

function boolean Either(boolean first, boolean second)
{
    return first + second
}
```

Use the operator that the type has, or add a contract to the type parameter (`<Number T>`):

```flick
module example

function boolean Either(boolean first, boolean second)
{
    return first || second
}
```

## operand-types-differ

The two sides of an operator have number types that cannot be brought to one type without
losing values.

```flick
module example

function float32 Scaled(float32 ratio, int64 count)
{
    return ratio * count
}
```

Convert one side explicitly:

```flick
module example

function float32 Scaled(float32 ratio, int64 count)
{
    return ratio * float32.FromNearest(count)
}
```

## type-argument-count

A generic type gets a wrong number of type arguments: `Result<int32>` instead of
`Result<int32, LoadError>`, or `int32<float32>`.

```flick
module example

enum LoadError
{
    Missing
}

function Result<int32> Load()
{
    return ok(1)
}
```

Give as many type arguments as the type has parameters:

```flick
module example

enum LoadError
{
    Missing
}

function Result<int32, LoadError> Load()
{
    return ok(1)
}
```

## invalid-type-argument

A type argument does not suit the type: `Atomic` holds an integer or `boolean`, a resource can
be carried only by `Option`, `Result` and `Array`, `Columns` needs a struct of numbers.

```flick
module example

struct Mixer
{
    Atomic<float32> volume
}
```

Use a suitable type (for example, keep the volume in hundredths):

```flick
module example

struct Mixer
{
    Atomic<uint32> volumeInHundredths
}
```

## invalid-arguments

A call has wrong arguments: too many or too few, a named argument the function does not have,
an argument given twice, or a positional argument after a named one.

```flick
module example

function float32 Scale(float32 value, float32 factor)
{
    return value * factor
}

function float32 Half()
{
    return Scale(1.0)
}
```

Pass exactly the parameters of the function:

```flick
module example

function float32 Scale(float32 value, float32 factor)
{
    return value * factor
}

function float32 Half()
{
    return Scale(1.0, factor: 0.5)
}
```

## cannot-infer-type

The compiler cannot tell a type from the code: `Option.None` or `[]` without a declared type,
or a generic function whose type parameter appears in no argument.

```flick
module example

function boolean Empty()
{
    let nothing = Option.None
    return nothing.IsNone()
}
```

Declare the type:

```flick
module example

function boolean Empty()
{
    Option<int32> nothing = Option.None
    return nothing.IsNone()
}
```

## not-callable

Something that is not a function is called: a type, a variable, a field.

```flick
module example

struct Point
{
    int32 x
}

function Point Make()
{
    return Point(1)
}
```

Create values with braces; call only functions:

```flick
module example

struct Point
{
    int32 x
}

function Point Make()
{
    return Point{x: 1}
}
```

## builtin-call

A built-in function gets arguments it does not take. Built-in are `Console.Print`, `TextOf`,
`Hash.Of`, conversions like `int64.From`, `NewDynamic`, `Benchmark.Keep` and others.

```flick
module example

may_block function void Greet()
{
    Console.PrintLine("Hello", "world")
}
```

Pass what the function takes (here: one value):

```flick
module example

may_block function void Greet()
{
    Console.PrintLine("Hello world")
}
```

## lossy-conversion

`From` converts only where every value fits: `uint32.From(uint64)` could lose values.

```flick
module example

function uint32 Small(uint64 value)
{
    return uint32.From(value)
}
```

Choose what happens when the value does not fit: `FromChecked` gives `Option` (`None` when it
does not fit), `FromWrapping` keeps the low bits:

```flick
module example

function uint32 Small(uint64 value)
{
    return uint32.FromChecked(value).Or(0)
}
```

## contract-not-fulfilled

A type does not satisfy a contract: `extend T fulfills C` misses a method of `C` or writes it
differently, or a type argument lacks the contract that the type parameter requires.

```flick
module example

contract Shape
{
    function float32 Area(this)
}

struct Square
{
    float32 side
}

extend Square fulfills Shape
{
    function float32 Size(this)
    {
        return this.side * this.side
    }
}
```

Write every method of the contract with its exact signature:

```flick
module example

contract Shape
{
    function float32 Area(this)
}

struct Square
{
    float32 side
}

extend Square fulfills Shape
{
    function float32 Area(this)
    {
        return this.side * this.side
    }
}
```

## invalid-fulfills

`fulfills` names a built-in contract (`Equatable`, `Comparable`…: a type satisfies them by what
it is) or names one contract twice.

```flick
module example

struct Square
{
    float32 side
}

extend Square fulfills Equatable
{
}

function boolean Same(Square first, Square second)
{
    return first == second
}
```

Remove the built-in contract from `fulfills`; the type already has it:

```flick
module example

struct Square
{
    float32 side
}

function boolean Same(Square first, Square second)
{
    return first == second
}
```

## variant-data

A variant is used with the wrong data: a variant without data gets values, a variant with data
gets none, or the pattern has another number of values than the variant.

```flick
module example

enum Shape
{
    Circle(float32 radius)
    Empty
}

function float32 Size(Shape shape)
{
    return match (shape)
    {
        Circle(radius, extra) => radius + extra
        Empty => 0.0
    }
}
```

Give the variant exactly its values:

```flick
module example

enum Shape
{
    Circle(float32 radius)
    Empty
}

function float32 Size(Shape shape)
{
    return match (shape)
    {
        Circle(radius) => radius
        Empty => 0.0
    }
}
```

## method-receiver

A method is called the wrong way: a method with `this` is called through the type
(`Point.X()`), or a method without `this` through a value.

```flick
module example

struct Point
{
    int32 x
}

extend Point
{
    function int32 X(this)
    {
        return this.x
    }
}

function int32 Read(Point point)
{
    return Point.X()
}
```

Call a method with `this` on a value:

```flick
module example

struct Point
{
    int32 x
}

extend Point
{
    function int32 X(this)
    {
        return this.x
    }
}

function int32 Read(Point point)
{
    return point.X()
}
```

## invalid-function-value

A function cannot be used as this function value: its effects do not match the function type
(`realtime function int32(int32)`), or it is a method, a generic function, a kernel or an
interrupt handler.

```flick
module example

function int32 Double(int32 value)
{
    return value * 2
}

realtime function int32 Apply(realtime function int32(int32) step, int32 value)
{
    return step(value)
}

realtime function int32 Four()
{
    return Apply(Double, 2)
}
```

Give the function the effects the function type promises:

```flick
module example

realtime function int32 Double(int32 value)
{
    return value * 2
}

realtime function int32 Apply(realtime function int32(int32) step, int32 value)
{
    return step(value)
}

realtime function int32 Four()
{
    return Apply(Double, 2)
}
```

## invalid-dynamic

`dynamic Contract` is not possible for this contract: a method with type parameters cannot be
called through a `dynamic` value.

```flick
module example

contract Visitor
{
    function T Visit<T>(this, T value)
}

function int32 Run(dynamic Visitor visitor)
{
    return visitor.Visit(1)
}
```

Give the contract's methods concrete types:

```flick
module example

contract Visitor
{
    function int32 Visit(this, int32 value)
}

function int32 Run(dynamic Visitor visitor)
{
    return visitor.Visit(1)
}
```

## recursive-type

A type is defined through itself: a struct contains itself (its size would be infinite), or a
type alias or distinct type refers back to itself.

```flick
module example

struct Node
{
    int32 value
    Node next
}
```

Link values by number (an index into an array) instead of containing them:

```flick
module example

struct Node
{
    int32 value
    index next
}
```

## operator-declaration

An operator method (`operator(+)`, `-`, `*`, `/`) is declared wrongly: only math types (structs
of numbers and vectors) have operators, the method is `(this, other)` and returns the result,
and one operator has one method for each type of the right side.

```flick
module example

struct Flags
{
    boolean visible
}

extend Flags
{
    operator(+) function Flags Joined(this, Flags other)
    {
        return Flags{visible: this.visible || other.visible}
    }
}
```

Use a plain method for a type that is not a math type:

```flick
module example

struct Flags
{
    boolean visible
}

extend Flags
{
    function Flags Joined(this, Flags other)
    {
        return Flags{visible: this.visible || other.visible}
    }
}
```

## cleanup-declaration

A `cleanup` method is declared wrongly: only a resource has one, it is
`function void Name(owned this)`, and a type has at most one.

```flick
module example

struct Plain
{
    int32 handle
}

extend Plain
{
    cleanup function void Close(owned this)
    {
    }
}
```

Make the type a resource (or remove `cleanup`):

```flick
module example

resource struct Plain
{
    int32 handle
}

extend Plain
{
    cleanup function void Close(owned this)
    {
    }
}
```

## resource-ownership

A resource (a value with one owner, `resource struct`) is used against its ownership: used
after it was given away, given away where it is only lent, or held by a type that is not
declared a resource.

```flick
module example

resource struct File
{
    int32 number
}

extend File
{
    function void Close(owned this)
    {
    }
}

function int32 Finish(owned File file)
{
    file.Close()
    return file.number
}
```

Use the resource before giving it away:

```flick
module example

resource struct File
{
    int32 number
}

extend File
{
    function void Close(owned this)
    {
    }
}

function int32 Finish(owned File file)
{
    let number = file.number
    file.Close()
    return number
}
```

## number-out-of-range

A number literal does not fit its type.

```flick
module example

function uint8 Brightness()
{
    uint8 level = 300
    return level
}
```

Use a value the type holds (`uint8` holds 0 to 255) or a wider type:

```flick
module example

function uint16 Brightness()
{
    uint16 level = 300
    return level
}
```

## invalid-text-value

A text with values (`$"…{value}…"`) is used wrongly: it shows numbers, `boolean`, `Text` and
vectors (not structs), at most 17 digits after the point, and it is written only as an argument
(it has no memory of its own; `frame.TextOf($"…")` keeps one).

```flick
module example

struct Point
{
    int32 x
    int32 y
}

may_block function void Show(Point point)
{
    Console.PrintLine($"point {point}")
}
```

Show the fields one by one:

```flick
module example

struct Point
{
    int32 x
    int32 y
}

may_block function void Show(Point point)
{
    Console.PrintLine($"point {point.x}, {point.y}")
}
```

## invalid-index

`[…]` is used on something without elements, or a slice is taken where it is not possible.

```flick
module example

function int32 First(int32 count, Array<int32> values)
{
    return count[0]
}
```

Index arrays only:

```flick
module example

function int32 First(int32 count, Array<int32> values)
{
    return values[0] + count
}
```

## array-literal

An array literal `[…]` holds a value that is not known at compile time. Literal arrays are
constant data; arrays with computed values are made in a region (`frame.NewArray`).

```flick
module example

function int32 First(int32 seed)
{
    let pair = [seed, 1]
    return pair[0]
}
```

Write constants only, or make the array in a region:

```flick
module example

function int32 First(int32 seed)
{
    let pair = [2, 1]
    return pair[0] + seed
}
```

## value-lent

A region is used while it is lent to a nested region (`region scratch … in frame`): until the
nested block ends, allocate in the nested region.

```flick
module example

function uint64 First(shared Region frame)
{
    region scratch capacity 1024 in frame
    {
        uint64 zero = 0
        match (frame.NewArray(4, zero))
        {
            Ok(values) => return values[0]
            Error(_) => return 0
        }
    }
}
```

Allocate in the nested region:

```flick
module example

function uint64 First(shared Region frame)
{
    region scratch capacity 1024 in frame
    {
        uint64 zero = 0
        match (scratch.NewArray(4, zero))
        {
            Ok(values) => return values[0]
            Error(_) => return 0
        }
    }
}
```

## invalid-try

`try` is used wrongly: it takes a `Result`, it works only in a function that returns a
`Result`, and the error types must match.

```flick
module example

enum LoadError
{
    Missing
}

function Result<int32, LoadError> Load()
{
    return ok(1)
}

function int32 Twice()
{
    let value = try Load()
    return value * 2
}
```

Return a `Result` from the function (or handle the error with `match`):

```flick
module example

enum LoadError
{
    Missing
}

function Result<int32, LoadError> Load()
{
    return ok(1)
}

function Result<int32, LoadError> Twice()
{
    let value = try Load()
    return ok(value * 2)
}
```

## missing-return

A function that returns a value can reach its end without `return`.

```flick
module example

function int32 Sign(int32 value)
{
    if (value < 0)
    {
        return -1
    }
}
```

End every path with `return`:

```flick
module example

function int32 Sign(int32 value)
{
    if (value < 0)
    {
        return -1
    }
    return 1
}
```

## invalid-return

`return` does not match the function: a value is missing, or a `void` function (or an
interrupt handler) returns a value; `ok()` needs a value when the `Result` carries one.

```flick
module example

function int32 Answer()
{
    return
}
```

Return a value of the function's type:

```flick
module example

function int32 Answer()
{
    return 42
}
```

## void-value

A call of a `void` function is used as a value.

```flick
module example

function void Tick()
{
}

function int32 Run()
{
    let result = Tick()
    return 0
}
```

Call it as a statement:

```flick
module example

function void Tick()
{
}

function int32 Run()
{
    Tick()
    return 0
}
```

## ignored-result

A `Result` is dropped: the error would go unnoticed.

```flick
module example

enum SaveError
{
    Full
}

function Result<void, SaveError> Save()
{
    return ok()
}

function Result<void, SaveError> Finish()
{
    Save()
    return ok()
}
```

Handle the error with `try` or `match`:

```flick
module example

enum SaveError
{
    Full
}

function Result<void, SaveError> Save()
{
    return ok()
}

function Result<void, SaveError> Finish()
{
    try Save()
    return ok()
}
```

## unused-value

An expression's value is computed and not used.

```flick
module example

function int32 Next(int32 count)
{
    count + 1
    return count
}
```

Use the value (or remove the expression):

```flick
module example

function int32 Next(int32 count)
{
    return count + 1
}
```

## unreachable-code

Code after `return`, `break` or `continue` never runs.

```flick
module example

function int32 One()
{
    return 1
    return 2
}
```

Remove it, or move it before the exit:

```flick
module example

function int32 One()
{
    return 1
}
```

## invalid-loop

A `for` loop goes over something it cannot: `for` takes an `Array`, a range `first..last`,
`text.Characters()` or a cursor; the declared type of the loop variable must match the elements.

```flick
module example

function int32 Sum(int32 limit)
{
    mutable int32 total = 0
    for (let step in limit)
    {
        total = total + step
    }
    return total
}
```

Go over a range:

```flick
module example

function int32 Sum(int32 limit)
{
    mutable int32 total = 0
    for (let step in 0..limit)
    {
        total = total + step
    }
    return total
}
```

## invalid-match

An arm of a `match` that gives a value is a block that does not end with `return`, `break` or
`continue`: a value arm is an expression.

```flick
module example

function int32 Pick(boolean flag)
{
    let value = match (flag)
    {
        true =>
        {
            let two = 2
        }
        false => 1
    }
    return value
}
```

Write the value itself in the arm:

```flick
module example

function int32 Pick(boolean flag)
{
    let value = match (flag)
    {
        true => 2
        false => 1
    }
    return value
}
```

## non-exhaustive-match

A `match` does not handle every value; the message names one that is missing.

```flick
module example

enum Key
{
    Jump
    Fire
}

function int32 Points(Key key)
{
    return match (key)
    {
        Jump => 1
    }
}
```

Handle the missing values (or add `_ =>` for all the rest):

```flick
module example

enum Key
{
    Jump
    Fire
}

function int32 Points(Key key)
{
    return match (key)
    {
        Jump => 1
        Fire => 2
    }
}
```

## unreachable-arm

An arm of a `match` is never reached: the arms above already handle all its values.

```flick
module example

enum Key
{
    Jump
    Fire
}

function int32 Points(Key key)
{
    return match (key)
    {
        Jump => 1
        _ => 0
        Fire => 2
    }
}
```

Remove the arm, or move it above the arm that takes its values:

```flick
module example

enum Key
{
    Jump
    Fire
}

function int32 Points(Key key)
{
    return match (key)
    {
        Jump => 1
        Fire => 2
    }
}
```

## invalid-parallel

A `parallel` block is wrong: it holds only calls of tasks (`task void Name(...)`), a task
returns nothing, `split` divides arrays, and pieces of a split task cannot all change one value
or allocate in one region.

```flick
module example

function void Fill(exclusive Array<float32> values)
{
    values[0] = 1.0
}

function void Run(exclusive Array<float32> values)
{
    parallel
    {
        Fill(values)
    }
}
```

Declare the function a `task`:

```flick
module example

task void Fill(exclusive Array<float32> values)
{
    values[0] = 1.0
}

function void Run(exclusive Array<float32> values)
{
    parallel
    {
        Fill(values)
    }
}
```

## hardware-access

Ports, device registers and device memory are used wrongly: only inside a `hardware` block of
a `touches_hardware` function, with the width written (`Port.Read<uint8>`), and with the
operations the register allows.

```flick
module example

hardware_permissions
{
    port_io
}

touches_hardware function uint8 Status()
{
    return Port.Read<uint8>(0x64)
}
```

Read the port inside `hardware`:

```flick
module example

hardware_permissions
{
    port_io
}

touches_hardware function uint8 Status()
{
    mutable uint8 status = 0
    hardware
    {
        status = Port.Read<uint8>(0x64)
    }
    return status
}
```

## register-declaration

A `registers` block is declared wrongly: a register has an unsigned integer type, a bit range
goes from low to high and stays inside the register.

```flick
module example

registers Timer
{
    uint32 control at 0x0
    {
        bits mode at 3..1
    }
}
```

Write the bit range from the lower bit:

```flick
module example

registers Timer
{
    uint32 control at 0x0
    {
        bits mode at 1..3
    }
}
```

## assembly

An `assembly` block is wrong: a command cannot be assembled, or it reads or changes a register
that the block does not declare (`in`, `out`, `clobber`).

```flick
module example

hardware_permissions
{
    inline_assembly
}

touches_hardware function uint64 Identify(uint32 leaf)
{
    mutable uint64 vendor = 0
    hardware
    {
        assembly (in rax = leaf, out rbx = vendor, clobber rcx)
        {
            "xor ecx, ecx"
            "cpuid"
        }
    }
    return vendor
}
```

Declare every register the commands change (`cpuid` also writes `rdx`):

```flick
module example

hardware_permissions
{
    inline_assembly
}

touches_hardware function uint64 Identify(uint32 leaf)
{
    mutable uint64 vendor = 0
    hardware
    {
        assembly (in rax = leaf, out rbx = vendor, clobber rcx, clobber rdx)
        {
            "xor ecx, ecx"
            "cpuid"
        }
    }
    return vendor
}
```

## interrupt-handler

An interrupt handler is used wrongly: only the processor calls it; it takes
`InterruptFrame frame` (and `uint64 errorCode` for some exceptions) and returns nothing; its
entry is taken with `Processor.InterruptEntryAddress` inside `hardware`.

```flick
module example

interrupt_handler function void OnTimer(InterruptFrame frame)
{
}

function void Tick(InterruptFrame frame)
{
    OnTimer(frame)
}
```

Do not call the handler; install its entry for the processor:

```flick
module example

hardware_permissions
{
    cpu_special_registers
}

interrupt_handler function void OnTimer(InterruptFrame frame)
{
}

touches_hardware function uint64 TimerEntry()
{
    mutable uint64 entry = 0
    hardware
    {
        entry = Processor.InterruptEntryAddress(OnTimer)
    }
    return entry
}
```

## kernel-declaration

A kernel (`kernel(64) function`) is declared wrongly: it is a plain `function void` without type
parameters, its first parameter is `GpuThread thread`, and the others are GPU arrays or
`shared` values.

```flick
module example

kernel(64) function void Double(exclusive GpuArray<float32> values)
{
    values[0] = values[0] * 2.0
}
```

Start with `GpuThread thread`; each thread takes its own element:

```flick
module example

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = values[thread.index] * 2.0
}
```

## shader-declaration

A shader is declared wrongly: a vertex shader returns a struct with `vector4_float32 position`,
a fragment shader returns the color `vector4_float32`, and their inputs are structs of 32-bit
numbers and vectors.

```flick
module example

struct Pixel
{
    vector4_float32 position
    vector4_float32 tint
}

fragment function float32 Shade(Pixel pixel)
{
    return pixel.tint.x
}
```

Return the color:

```flick
module example

struct Pixel
{
    vector4_float32 position
    vector4_float32 tint
}

fragment function vector4_float32 Shade(Pixel pixel)
{
    return pixel.tint
}
```

## gpu-call

The video card is used wrongly: `Gpu.Run` starts a kernel and `Gpu.Draw` draws with a vertex and
a fragment shader; an array that the kernel writes is passed once; GPU arrays are indexed only
inside GPU code.

```flick
module example

kernel(64) function void Copy(GpuThread thread, exclusive GpuArray<float32> target, shared GpuArray<float32> source)
{
    target[thread.index] = source[thread.index]
}

may_block function Result<void, GpuError> Start()
{
    var target = try Gpu.NewArray(64, 0.0)
    try Gpu.Run(Copy, 64, target, target)
    return ok()
}
```

Pass a separate array for each parameter that the kernel writes:

```flick
module example

kernel(64) function void Copy(GpuThread thread, exclusive GpuArray<float32> target, shared GpuArray<float32> source)
{
    target[thread.index] = source[thread.index]
}

may_block function Result<void, GpuError> Start()
{
    var target = try Gpu.NewArray(64, 0.0)
    let source = try Gpu.NewArray(64, 1.0)
    try Gpu.Run(Copy, 64, target, source)
    return ok()
}
```

## group-sharing

`thread.ShareWithGroup` is used where not every thread of the group reaches it: the whole group
waits there, so it stands at the top of the kernel or inside `if`, `for`, `while` whose
condition is the same for the whole group.

```flick
module example

kernel(16) function void Sum(GpuThread thread, shared GpuArray<float32> values, exclusive GpuArray<float32> sums)
{
    if (thread.localIndex < 8)
    {
        let all = thread.ShareWithGroup(values[thread.index])
        sums[thread.index] = all[0]
    }
}
```

Share at a place every thread reaches:

```flick
module example

kernel(16) function void Sum(GpuThread thread, shared GpuArray<float32> values, exclusive GpuArray<float32> sums)
{
    let all = thread.ShareWithGroup(values[thread.index])
    sums[thread.index] = all[0]
}
```

## missing-effect

A function does what its declaration does not show: it calls a function that may block or
touches hardware, so it must be marked `may_block` or `touches_hardware` too. The effect goes up
the chain of callers.

```flick
module example

function void Greet()
{
    Console.PrintLine("Hello")
}
```

Mark the function with the effect:

```flick
module example

may_block function void Greet()
{
    Console.PrintLine("Hello")
}
```

## conflicting-effects

A function has effects that exclude each other: `realtime` code never blocks, and
`compile_time` code does not touch hardware.

```flick
module example

realtime may_block function int32 Wait()
{
    return 0
}
```

Keep the effect that is true:

```flick
module example

realtime function int32 Wait()
{
    return 0
}
```

## contract-effects

A method breaks the effects its contract promises. For example, the contract's method is
`realtime`, and the type's method is not, or it may block.

```flick
module example

contract Sound
{
    realtime function float32 Sample(this)
}

struct Tone
{
    float32 level
}

extend Tone fulfills Sound
{
    function float32 Sample(this)
    {
        return this.level
    }
}
```

Give the method the contract's effects:

```flick
module example

contract Sound
{
    realtime function float32 Sample(this)
}

struct Tone
{
    float32 level
}

extend Tone fulfills Sound
{
    realtime function float32 Sample(this)
    {
        return this.level
    }
}
```

## realtime-violation

`realtime` code (and interrupt handlers) does only what has a known bounded time: it calls only
`realtime` functions, does not block and does not create regions.

```flick
module example

function int32 Slow(int32 value)
{
    return value * 2
}

realtime function int32 Frame(int32 value)
{
    return Slow(value)
}
```

Make the callee `realtime` too (or move the call out of `realtime` code):

```flick
module example

realtime function int32 Slow(int32 value)
{
    return value * 2
}

realtime function int32 Frame(int32 value)
{
    return Slow(value)
}
```

## unbounded-loop

A loop in `realtime` code (or an interrupt handler) has no bound: `while` and loops over a
cursor need `maximum_iterations`, and an endless `loop` is not allowed.

```flick
module example

realtime function int32 Halve(int32 value)
{
    mutable int32 current = value
    while (current > 1)
    {
        current = current / 2
    }
    return current
}
```

Give the loop its largest number of steps:

```flick
module example

realtime function int32 Halve(int32 value)
{
    mutable int32 current = value
    while (current > 1) maximum_iterations 32
    {
        current = current / 2
    }
    return current
}
```

## unbounded-recursion

`realtime` code calls itself (directly or in a cycle), so its depth and time are not bounded.

```flick
module example

realtime function int32 Countdown(int32 value)
{
    if (value <= 0)
    {
        return 0
    }
    return Countdown(value - 1)
}
```

Rewrite the recursion as a loop:

```flick
module example

realtime function int32 Countdown(int32 value)
{
    mutable int32 current = value
    while (current > 0) maximum_iterations 1000
    {
        current = current - 1
    }
    return current
}
```

## compile-time-violation

Compile-time code calls a function that is not `compile_time` or touches hardware. Compile-time
code is the value of a `constant` and `compile_time` functions.

```flick
module example

function int32 Square(int32 value)
{
    return value * value
}

constant int32 Area = Square(4)
```

Mark the function `compile_time`:

```flick
module example

compile_time function int32 Square(int32 value)
{
    return value * value
}

constant int32 Area = Square(4)
```

## gpu-function-called

A kernel or a shader is called like a function. The video card runs them: a kernel is started
with `Gpu.Run`, shaders draw with `Gpu.Draw`.

```flick
module example

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = values[thread.index] * 2.0
}

function void Start(GpuThread thread, exclusive GpuArray<float32> values)
{
    Double(thread, values)
}
```

Start the kernel on the video card:

```flick
module example

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = values[thread.index] * 2.0
}

may_block function Result<void, GpuError> Start()
{
    var values = try Gpu.NewArray(64, 1.0)
    try Gpu.Run(Double, 64, values)
    return ok()
}
```

## gpu-restriction

GPU code uses what the video card does not have. GPU code is a kernel, a shader and the
functions they call; it has no regions, `parallel`, `hardware`, function values or 64-bit
numbers, and it does not pass GPU arrays on to other functions.

```flick
module example

realtime function void DoubleAt(exclusive GpuArray<float32> values, index position)
{
    values[position] = values[position] * 2.0
}

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    DoubleAt(values, thread.index)
}
```

Pass the elements, not the GPU array:

```flick
module example

realtime function float32 Doubled(float32 value)
{
    return value * 2.0
}

kernel(64) function void Double(GpuThread thread, exclusive GpuArray<float32> values)
{
    values[thread.index] = Doubled(values[thread.index])
}
```

## missing-permission

A module uses hardware or hand-set memory order without listing the permission in
`hardware_permissions`.

```flick
module example

realtime function uint64 Publish(Atomic<uint64> counter)
{
    counter.StoreRelease(5)
    return counter.Load()
}
```

List the permission in the module:

```flick
module example

hardware_permissions
{
    concurrency_primitives
}

realtime function uint64 Publish(Atomic<uint64> counter)
{
    counter.StoreRelease(5)
    return counter.Load()
}
```

## region-escape

Data of a region would outlive the region: it is returned from the region's block, or stored
where it lives longer. Data may point only to data that lives at least as long.

```flick
module example

function Result<Array<uint8>, MemoryError> Make()
{
    region scratch capacity 1024
    {
        uint8 zero = 0
        let bytes = try scratch.NewArray(16, zero)
        return ok(bytes)
    }
}
```

Allocate in a region that lives long enough — usually the caller's:

```flick
module example

function Result<Array<uint8>, MemoryError> Make(shared Region frame)
{
    uint8 zero = 0
    return frame.NewArray(16, zero)
}
```

## region-misuse

A region is used as a value: it is not copied, stored or returned; it allocates
(`frame.NewArray`) or is passed to a `Region` parameter by its name.

```flick
module example

function index Count(shared Region memory)
{
    uint8 zero = 0
    return match (memory.NewArray(4, zero))
    {
        Ok(bytes) => bytes.count
        Error(_) => 0
    }
}

function index Run()
{
    region frame capacity 64
    {
        let copy = frame
        return Count(copy)
    }
}
```

Pass the region itself:

```flick
module example

function index Count(shared Region memory)
{
    uint8 zero = 0
    return match (memory.NewArray(4, zero))
    {
        Ok(bytes) => bytes.count
        Error(_) => 0
    }
}

function index Run()
{
    region frame capacity 64
    {
        return Count(frame)
    }
}
```

## read-only-data

Read-only data (a constant table, the bytes of a text) is changed or passed to be changed.

```flick
module example

constant Array<int32> Primes = [2, 3, 5]

function int32 First()
{
    var table = Primes
    table[0] = 1
    return table[0]
}
```

Copy it into a region and change the copy:

```flick
module example

constant Array<int32> Primes = [2, 3, 5]

function Result<int32, MemoryError> First(shared Region frame)
{
    var table = try frame.CopyOf(Primes)
    table[0] = 1
    return ok(table[0])
}
```

## parallel-conflict

Tasks of one `parallel` block would race: one task changes data that another uses, or two tasks
get the same region.

```flick
module example

task void Increase(exclusive int32 total)
{
    total = total + 1
}

task void Read(shared int32 total, exclusive int32 copy)
{
    copy = total
}

function int32 Run()
{
    var total = 0
    var copy = 0
    parallel
    {
        Increase(total)
        Read(total, copy)
    }
    return copy
}
```

Give each task its own data:

```flick
module example

task void Increase(exclusive int32 total)
{
    total = total + 1
}

task void Read(shared int32 total, exclusive int32 copy)
{
    copy = total
}

function int32 Run()
{
    var total = 0
    var other = 5
    var copy = 0
    parallel
    {
        Increase(total)
        Read(other, copy)
    }
    return total + copy
}
```

## exclusive-alias

A value passed as `exclusive` (to be changed) is also passed or used another way at the same
time: the change would be seen through the other name.

```flick
module example

function void CopyFirst(exclusive Array<int32> target, shared Array<int32> source)
{
    target[0] = source[1]
}

function void Run(exclusive Array<int32> values)
{
    CopyFirst(values, values)
}
```

Pass separate data:

```flick
module example

function void CopyFirst(exclusive Array<int32> target, shared Array<int32> source)
{
    target[0] = source[1]
}

function void Run(exclusive Array<int32> values, shared Array<int32> source)
{
    CopyFirst(values, source)
}
```

## not-supported-yet

The program is correct, but the compiler cannot translate this construct to the intermediate
representation yet. Please report it with the smallest program that shows it; meanwhile write
the code another way. There is no example: the code checks show no such program today.

## constant-evaluation

The value of a `constant` cannot be computed at compile time: the computation stops, for
example on an overflow or a division by zero.

```flick
module example

compile_time function int32 Grow(int32 value)
{
    return value * 1000000
}

constant int32 Huge = Grow(5000)

function int32 Use()
{
    return Huge
}
```

Fix the value (or the `compile_time` function it calls):

```flick
module example

compile_time function int32 Grow(int32 value)
{
    return value * 1000
}

constant int32 Large = Grow(5000)

function int32 Use()
{
    return Large
}
```

## let-else-must-leave

The `else` block of `let … else` must leave the block on every path: `return`, `break` or
`continue`. The names of the pattern are only bound when the pattern matches, so when it
does not, the `else` block must not fall through to the code that uses them.

```flick
module example

function Option<int32> Find(boolean flag)
{
    return flag ? Option.Some(1) : Option.None
}

function int32 First(boolean flag)
{
    let Some(value) = Find(flag) else { }
    return value
}
```

Make the `else` block leave:

```flick
module example

function Option<int32> Find(boolean flag)
{
    return flag ? Option.Some(1) : Option.None
}

function int32 First(boolean flag)
{
    let Some(value) = Find(flag) else { return 0 }
    return value
}
```

## c-style-increment

Flick does not use `x++` or `x--`. The familiar form is accepted as a statement and means
`x += 1` or `x -= 1`; write it as a compound assignment.

```flick
module example

function int32 Count()
{
    var total = 0
    total++
    return total
}
```

Write a compound assignment:

```flick
module example

function int32 Count()
{
    var total = 0
    total += 1
    return total
}
```
