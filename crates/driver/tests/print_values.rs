//! Печать любого значения (пакет 3.3): `Console.PrintLine` показывает структуры, перечисления,
//! `Option` и массивы видом литерала Flick; свой генератор и интерпретатор печатают одинаково.

use std::path::PathBuf;
use std::process::Command;

const PROGRAM: &str = "module show\n\nstruct Point\n{\n    int32 x\n    int32 y\n}\n\nenum Shape\n{\n    Circle(float32)\n    Rect(Point, Point)\n    Empty\n}\n\npublic may_block function void Main()\n{\n    region frame capacity 4096\n    {\n        var values = match (frame.NewArray(3, 0))\n        {\n            Ok(created) => created\n            Error(_) => return\n        }\n        values[0] = 1\n        values[1] = 2\n        values[2] = 3\n        Console.PrintLine(Point{x: 4, y: 5})\n        Console.PrintLine(values)\n        Console.PrintLine(Option.Some(42))\n        Option<int32> none = Option.None\n        Console.PrintLine(none)\n        Console.PrintLine(Shape.Circle(2.5))\n        Console.PrintLine(Shape.Rect(Point{x: 1, y: 2}, Point{x: 3, y: 4}))\n        Console.PrintLine(Shape.Empty)\n        var names = match (frame.NewArray(2, \"\"))\n        {\n            Ok(created) => created\n            Error(_) => return\n        }\n        names[0] = \"alpha\"\n        names[1] = \"beta\"\n        Console.PrintLine(names)\n        Console.Print(Point{x: 9, y: 8})\n        Console.PrintLine()\n    }\n}\n";

const EXPECTED: &str = "Point{x: 4, y: 5}\n[1, 2, 3]\nOption.Some(42)\nOption.None\nShape.Circle(2.5)\nShape.Rect(Point{x: 1, y: 2}, Point{x: 3, y: 4})\nShape.Empty\n[\"alpha\", \"beta\"]\nPoint{x: 9, y: 8}\n";

fn run(extra: &[&str]) -> String {
    let folder = std::env::temp_dir().join(format!("flick-print-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    std::fs::write(folder.join("main.flick"), PROGRAM).expect("файл пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .args(extra)
        .arg(&folder)
        .arg("show.Main")
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0), "{shown}");
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn composite_values_print_as_flick_literals() {
    assert_eq!(run(&[]), EXPECTED);
    assert_eq!(run(&["--interpreter"]), EXPECTED);
}

#[test]
fn empty_array_and_nested_option_print() {
    let folder: PathBuf =
        std::env::temp_dir().join(format!("flick-print-nested-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("временная папка создаётся");
    let program = "module nested\n\npublic may_block function void Main()\n{\n    region frame capacity 4096\n    {\n        var empty = match (frame.NewArray(0, 0))\n        {\n            Ok(created) => created\n            Error(_) => return\n        }\n        Console.PrintLine(empty)\n        Console.PrintLine(Option.Some(Option.Some(7)))\n        var points = match (frame.NewArray(2, Point{x: 0, y: 0}))\n        {\n            Ok(created) => created\n            Error(_) => return\n        }\n        points[1] = Point{x: 5, y: 6}\n        Console.PrintLine(points)\n    }\n}\n\nstruct Point\n{\n    int32 x\n    int32 y\n}\n";
    std::fs::write(folder.join("main.flick"), program).expect("файл пишется");
    let output = Command::new(env!("CARGO_BIN_EXE_flick"))
        .arg("run")
        .arg(&folder)
        .arg("nested.Main")
        .output()
        .expect("flick запускается");
    let _ = std::fs::remove_dir_all(&folder);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.status.code(), Some(0), "{shown}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "[]\nOption.Some(Option.Some(7))\n[Point{x: 0, y: 0}, Point{x: 5, y: 6}]\n"
    );
}
