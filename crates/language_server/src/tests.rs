//! Разговор с сервером, как его ведёт редактор.

use super::*;

fn frame(message: &str) -> String {
    format!("Content-Length: {}\r\n\r\n{message}", message.len())
}

/// Ответы сервера на сообщения по порядку.
fn talk(messages: &[String]) -> Vec<Json> {
    let input: String = messages.iter().map(|message| frame(message)).collect();
    let mut reader = io::BufReader::new(input.as_bytes());
    let mut output = Vec::new();
    serve(&mut reader, &mut output).unwrap();
    let mut replies = Vec::new();
    let mut rest = io::BufReader::new(output.as_slice());
    while let Some(text) = read_message(&mut rest).unwrap() {
        replies.push(json::parse(&text).unwrap());
    }
    replies
}

fn quoted(text: &str) -> String {
    Json::text(text).render()
}

#[test]
fn quick_fixes_offer_the_ready_repairs_of_the_messages() {
    let folder = std::env::temp_dir().join(format!("flick-lsp-fix-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nfunction int32 tick(int32 value)\n{\n    return value + 1\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        // Выделена строка объявления `tick`: под курсором — ошибка стиля имени.
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/codeAction","params":{{"textDocument":{{"uri":{}}},"range":{{"start":{{"line":0,"character":0}},"end":{{"line":5,"character":0}}}},"context":{{"diagnostics":[]}}}}}}"#,
            quoted(&uri)
        ),
        r#"{"jsonrpc":"2.0","id":3,"method":"shutdown"}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap_or_else(|| panic!("no reply {id}"))
    };
    assert_eq!(
        reply(1).at(&["result", "capabilities", "codeActionProvider"]),
        Some(&Json::Boolean(true))
    );
    let Some(Json::Array(actions)) = reply(2).get("result") else {
        panic!("список быстрых исправлений: {:?}", reply(2));
    };
    let titles: Vec<&str> = actions
        .iter()
        .filter_map(|action| action.get("title").and_then(Json::as_text))
        .collect();
    assert!(titles.contains(&"rename `tick` to `Tick`"), "{titles:?}");
    let rename = actions
        .iter()
        .find(|action| {
            action.get("title").and_then(Json::as_text) == Some("rename `tick` to `Tick`")
        })
        .unwrap();
    assert_eq!(rename.get("kind").and_then(Json::as_text), Some("quickfix"));
    let Some(Json::Array(edits)) = rename.at(&["edit", "changes", &uri]) else {
        panic!("замены в файле: {rename:?}");
    };
    let edit = &edits[0];
    assert_eq!(edit.get("newText").and_then(Json::as_text), Some("Tick"));
    assert_eq!(
        edit.at(&["range", "start", "line"])
            .and_then(Json::as_index),
        Some(2)
    );
}

#[test]
fn the_server_checks_explains_and_formats() {
    let folder = std::env::temp_dir().join(format!("flick-lsp-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nfunction int32 Twice(int32 value)\n{\n    return value * 2\n}\n\nfunction int32 Use()\n{\n    let good = Twice(4)\n    let bad = Twice(true)\n    return good + bad\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        // Курсор на `Twice` в строке `let good = Twice(4)` (строка 9, знак 16).
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/hover","params":{{"textDocument":{{"uri":{}}},"position":{{"line":9,"character":16}}}}}}"#,
            quoted(&uri)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"textDocument/definition","params":{{"textDocument":{{"uri":{}}},"position":{{"line":9,"character":16}}}}}}"#,
            quoted(&uri)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"textDocument/didChange","params":{{"textDocument":{{"uri":{},"version":2}},"contentChanges":[{{"text":{}}}]}}}}"#,
            quoted(&uri),
            quoted(
                &text
                    .replace("Twice(true)", "Twice(5)")
                    .replace("    return value", "  return value")
            )
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"textDocument/formatting","params":{{"textDocument":{{"uri":{}}},"options":{{"tabSize":4,"insertSpaces":true}}}}}}"#,
            quoted(&uri)
        ),
        r#"{"jsonrpc":"2.0","id":6,"method":"textDocument/unknown","params":{}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":7,"method":"shutdown"}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();

    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap_or_else(|| panic!("no reply {id}"))
    };
    assert_eq!(
        reply(1).at(&["result", "capabilities", "hoverProvider"]),
        Some(&Json::Boolean(true))
    );
    // Первая проверка: одна ошибка в строке 10.
    let published: Vec<&Json> = replies
        .iter()
        .filter(|reply| {
            reply.get("method").and_then(Json::as_text) == Some("textDocument/publishDiagnostics")
        })
        .collect();
    assert_eq!(published.len(), 2);
    let Some(Json::Array(first)) = published[0].at(&["params", "diagnostics"]) else {
        panic!("no diagnostics");
    };
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(
        first[0]
            .at(&["range", "start", "line"])
            .and_then(Json::as_index),
        Some(10)
    );
    assert!(
        first[0]
            .get("message")
            .and_then(Json::as_text)
            .unwrap()
            .contains("int32")
    );
    // После правки ошибок нет.
    assert_eq!(
        published[1].at(&["params", "diagnostics"]),
        Some(&Json::Array(Vec::new()))
    );

    let hover = reply(2)
        .at(&["result", "contents", "value"])
        .and_then(Json::as_text)
        .unwrap();
    assert!(hover.contains("Twice"), "{hover}");
    let definition = reply(3).get("result").unwrap();
    assert_eq!(
        definition.get("uri").and_then(Json::as_text),
        Some(uri.as_str())
    );
    assert_eq!(
        definition
            .at(&["range", "start", "line"])
            .and_then(Json::as_index),
        Some(2)
    );

    let Some(Json::Array(edits)) = reply(5).get("result") else {
        panic!("no edits");
    };
    assert_eq!(edits.len(), 1);
    assert!(
        edits[0]
            .get("newText")
            .and_then(Json::as_text)
            .unwrap()
            .contains("    return value * 2")
    );
    assert_eq!(
        reply(6).at(&["error", "code"]),
        Some(&Json::Number(-32601.0))
    );
    assert_eq!(reply(7).get("result"), Some(&Json::Null));
}

#[test]
fn paths_and_uris_convert_both_ways() {
    let path = PathBuf::from("/home/me/my game/главная.flick");
    let uri = uri_of_path(&path);
    assert!(uri.starts_with("file:///home/me/my%20game/"));
    assert_eq!(path_of_uri(&uri), Some(path));
    assert_eq!(
        path_of_uri("file:///C:/game/main.flick"),
        Some(PathBuf::from("C:/game/main.flick"))
    );
}

/// В Windows имя файла из адреса редактора совпадает текстом с именем из папки: файлы
/// программы сверяются по имени.
#[cfg(windows)]
#[test]
fn windows_paths_from_the_editor_match_the_folder() {
    let path = path_of_uri("file:///c%3A/Users/me/game/main.flick").unwrap();
    assert_eq!(path.display().to_string(), r"C:\Users\me\game\main.flick");
    let folder = std::env::temp_dir().join("game").join("main.flick");
    assert_eq!(
        path_of_uri(&uri_of_path(&folder))
            .unwrap()
            .display()
            .to_string(),
        folder.display().to_string()
    );
}

#[test]
fn completion_offers_members_and_names() {
    let folder = std::env::temp_dir().join(format!("flick-completion-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nstruct Particle\n{\n    public vector3_float32 position\n    public float32 mass\n}\n\nextend Particle\n{\n    public function float32 Weight(this)\n    {\n        return this.mass * 9.8\n    }\n\n    public function Particle Still()\n    {\n        return Particle{position: vector3_float32{x: 0.0, y: 0.0, z: 0.0}, mass: 1.0}\n    }\n}\n\nfunction float32 Use(Particle particle)\n{\n    let heavy = particle.mass\n    return heavy\n}\n\nfunction Particle Make()\n{\n    return Particle.Still()\n}\n\nfunction float32 Total(Array<Particle> particles)\n{\n    return particles[0].mass\n}\n\nfunction float32 Heavy(Columns<Particle> bodies)\n{\n    return bodies[0].mass\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    // Правка: недописанная строка — текст не разбирается, подсказки — по прошлой проверке.
    let edited = text.replace(
        "    return heavy\n",
        "    let extra = particle.\n    let far = particle.position.\n    let made = Particle.\n    return he\n",
    )
    .replace(
        "    return particles[0].mass\n",
        "    let item = particles[0].\n    let spot = Make().position.\n    let still = Particle.Still( ).\n    return 0.0\n",
    )
    .replace(
        "    return bodies[0].mass\n",
        "    let column = bodies.\n    let part = bodies[0].\n    return 0.0\n",
    );
    let lines: Vec<&str> = edited.lines().collect();
    let line_of = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
    let request = |id: usize, line: usize, character: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/completion","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}}}}}"#,
            quoted(&uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didChange","params":{{"textDocument":{{"uri":{},"version":2}},"contentChanges":[{{"text":{}}}]}}}}"#,
            quoted(&uri),
            quoted(&edited)
        ),
        request(2, line_of("let extra"), "    let extra = particle.".len()),
        request(
            3,
            line_of("let far"),
            "    let far = particle.position.".len(),
        ),
        request(4, line_of("let made"), "    let made = Particle.".len()),
        request(5, line_of("return he"), "    return he".len()),
        request(6, line_of("let item"), "    let item = particles[0].".len()),
        request(
            7,
            line_of("let spot"),
            "    let spot = Make().position.".len(),
        ),
        request(
            8,
            line_of("let still"),
            "    let still = Particle.Still( ).".len(),
        ),
        request(9, line_of("let column"), "    let column = bodies.".len()),
        request(10, line_of("let part"), "    let part = bodies[0].".len()),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let labels = |id: usize| -> Vec<String> {
        let reply = replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap();
        let Some(Json::Array(items)) = reply.get("result") else {
            panic!("no items for {id}");
        };
        items
            .iter()
            .filter_map(|item| {
                item.get("label")
                    .and_then(Json::as_text)
                    .map(str::to_string)
            })
            .collect()
    };
    assert_eq!(labels(2), ["Weight", "mass", "position"]);
    let far = labels(3);
    assert!(
        ["x", "y", "z", "Length"]
            .iter()
            .all(|name| far.iter().any(|label| label == name)),
        "{far:?}"
    );
    assert_eq!(labels(4), ["Still"]);
    let names = labels(5);
    for expected in ["heavy", "particle", "Particle", "Use", "return", "float32"] {
        assert!(
            names.iter().any(|label| label == expected),
            "{expected} in {names:?}"
        );
    }
    // После номера и вызова — члены того, что они дают.
    assert_eq!(labels(6), ["Weight", "mass", "position"]);
    let spot = labels(7);
    assert!(spot.iter().any(|label| label == "Length"), "{spot:?}");
    assert_eq!(labels(8), ["Weight", "mass", "position"]);
    // `Columns<T>`: у самого — длина и столбцы полей, у элемента — члены `T`.
    assert_eq!(labels(9), ["count", "mass", "position"]);
    assert_eq!(labels(10), ["Weight", "mass", "position"]);
}

#[test]
fn references_and_rename_cover_the_whole_program() {
    let folder = std::env::temp_dir().join(format!("flick-rename-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let main = folder.join("main.flick");
    let other = folder.join("other.flick");
    let main_text = "module game\n\nfunction float32 Use(Particle particle)\n{\n    let weight = particle.Weight()\n    return weight + particle.Weight()\n}\n";
    let other_text = "module game\n\nstruct Particle\n{\n    public float32 mass\n}\n\nextend Particle\n{\n    public function float32 Weight(this)\n    {\n        return this.mass * 9.8\n    }\n}\n";
    std::fs::write(&main, main_text).unwrap();
    std::fs::write(&other, other_text).unwrap();
    let main_uri = uri_of_path(&main);
    let other_uri = uri_of_path(&other);
    let at = |id: usize, method: &str, line: usize, character: usize, extra: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/{method}","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}{extra}}}}}"#,
            quoted(&main_uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&main_uri),
            quoted(main_text)
        ),
        // `Weight` в `particle.Weight()` (строка 4).
        at(2, "references", 4, 28, ""),
        at(3, "definition", 4, 28, ""),
        at(4, "rename", 4, 28, r#","newName":"Heaviness""#),
        // `weight` — переменная (строка 4, знак 9).
        at(5, "rename", 4, 9, r#","newName":"total""#),
        at(6, "rename", 4, 28, r#","newName":"if""#),
        // `float32` — встроенный тип.
        at(7, "rename", 2, 10, r#","newName":"Real""#),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap_or_else(|| panic!("no reply {id}"))
    };
    let Some(Json::Array(places)) = reply(2).get("result") else {
        panic!("no references");
    };
    // Объявление метода и два вызова.
    assert_eq!(places.len(), 3, "{places:?}");
    assert_eq!(
        reply(3).at(&["result", "uri"]).and_then(Json::as_text),
        Some(other_uri.as_str())
    );
    let Some(Json::Object(files)) = reply(4).at(&["result", "changes"]) else {
        panic!("no changes");
    };
    let edits = |uri: &str| match files.iter().find(|(known, _)| known == uri) {
        Some((_, Json::Array(edits))) => edits.len(),
        _ => 0,
    };
    assert_eq!((edits(&main_uri), edits(&other_uri)), (2, 1));
    let Some(Json::Object(files)) = reply(5).at(&["result", "changes"]) else {
        panic!("no changes");
    };
    assert_eq!(files.len(), 1);
    assert!(reply(6).get("error").is_some());
    assert!(reply(7).get("error").is_some());
}

#[test]
fn signature_help_shows_the_parameter_being_written() {
    let folder = std::env::temp_dir().join(format!("flick-signature-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nstruct Particle\n{\n    public float32 mass\n}\n\nextend Particle\n{\n    public function float32 Pushed(this, float32 force, float32 seconds)\n    {\n        return this.mass * force * seconds\n    }\n}\n\nfunction float32 Mix(float32 first, float32 second)\n{\n    return first + second\n}\n\nfunction float32 Use(Particle particle)\n{\n    return Mix(1.0, 2.0)\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let edited = text.replace(
        "    return Mix(1.0, 2.0)\n",
        "    let first = Mix(1.0, \n    let second = particle.Pushed(2.0, Mix(3.0, 4.0), \n    return first\n",
    );
    let lines: Vec<&str> = edited.lines().collect();
    let line_of = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
    let request = |id: usize, line: usize, character: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/signatureHelp","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}}}}}"#,
            quoted(&uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didChange","params":{{"textDocument":{{"uri":{},"version":2}},"contentChanges":[{{"text":{}}}]}}}}"#,
            quoted(&uri),
            quoted(&edited)
        ),
        request(2, line_of("let first"), "    let first = Mix(1.0, ".len()),
        request(
            3,
            line_of("let second"),
            "    let second = particle.Pushed(2.0, Mix(3.0, 4.0), ".len(),
        ),
        request(4, line_of("return first"), "    return first".len()),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap()
            .get("result")
            .unwrap()
            .clone()
    };
    let label = |result: &Json| {
        let Some(Json::Array(signatures)) = result.get("signatures") else {
            panic!("no signatures in {result:?}");
        };
        signatures[0]
            .get("label")
            .and_then(Json::as_text)
            .unwrap()
            .to_string()
    };
    let mix = reply(2);
    assert_eq!(
        label(&mix),
        "function float32 Mix(float32 first, float32 second)"
    );
    assert_eq!(mix.get("activeParameter").and_then(Json::as_index), Some(1));
    let pushed = reply(3);
    assert_eq!(
        label(&pushed),
        "function float32 Pushed(float32 force, float32 seconds)"
    );
    assert_eq!(
        pushed.get("activeParameter").and_then(Json::as_index),
        Some(2)
    );
    assert_eq!(reply(4), Json::Null);
}

#[test]
fn fields_are_found_and_renamed() {
    let folder = std::env::temp_dir().join(format!("flick-fields-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let main = folder.join("main.flick");
    let text = "module game\n\nstruct Particle\n{\n    public float32 mass\n    public float32 speed\n}\n\nfunction float32 Use()\n{\n    let particle = Particle{mass: 2.0, speed: 3.0}\n    return particle.mass * particle.speed + particle.mass\n}\n";
    std::fs::write(&main, text).unwrap();
    let uri = uri_of_path(&main);
    let at = |id: usize, method: &str, line: usize, character: usize, extra: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/{method}","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}{extra}}}}}"#,
            quoted(&uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        // `mass` в `return particle.mass` (строка 11, знак 22).
        at(2, "references", 11, 22, ""),
        at(3, "definition", 11, 22, ""),
        at(4, "rename", 11, 22, r#","newName":"weight""#),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap()
            .get("result")
            .unwrap()
            .clone()
    };
    let Json::Array(places) = reply(2) else {
        panic!("no references");
    };
    // Объявление, поле литерала и два обращения; `speed` — не то поле.
    let lines: Vec<usize> = places
        .iter()
        .filter_map(|place| {
            place
                .at(&["range", "start", "line"])
                .and_then(Json::as_index)
        })
        .collect();
    assert_eq!(lines, [4, 10, 11, 11]);
    assert_eq!(
        reply(3)
            .at(&["range", "start", "line"])
            .and_then(Json::as_index),
        Some(4)
    );
    let Some(Json::Object(files)) = reply(4).get("changes").cloned() else {
        panic!("no changes");
    };
    let Json::Array(edits) = &files[0].1 else {
        panic!("no edits");
    };
    assert_eq!(edits.len(), 4);
}

#[test]
fn edited_places_map_back_to_the_last_checked_text() {
    let old = "a\nfirst line\nb\nc\nsecond line\nd\n";
    // Две правки в разных местах и строка, вставленная выше.
    let new = "a\ninserted\nfirst li\nb\nc\nsecond line.\nd\n";
    let place = |text: &str, needle: &str| text.find(needle).unwrap();
    // Неизменённая строка между правками — то же место.
    assert_eq!(map_offset(old, new, place(new, "c\n")), place(old, "c\n"));
    // Изменённая строка: её старое начало плюс общее начало.
    assert_eq!(
        map_offset(old, new, place(new, "second line.") + "second line.".len()),
        place(old, "second line") + "second line".len()
    );
    assert_eq!(
        map_offset(old, new, place(new, "first li") + "first li".len()),
        place(old, "first line") + "first li".len()
    );
    // Конец файла — конец старого.
    assert_eq!(map_offset(old, new, new.len()), old.len());
}

#[test]
fn definitions_lead_into_the_standard_library() {
    let folder = std::env::temp_dir().join(format!("flick-library-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let main = folder.join("main.flick");
    let text = "module game\n\nimport standard.collections.FixedList\n\nfunction void Use(shared Region frame)\n{\n    let made = FixedList.Create(frame, 4, 0)\n}\n";
    std::fs::write(&main, text).unwrap();
    let main_uri = uri_of_path(&main);
    let library_name = "<standard>/collections/fixed_list.flick";
    let library_text = standard_library::FILES
        .iter()
        .find(|file| file.name == library_name)
        .unwrap()
        .text;
    let library_path = default_library_folder().join("collections/fixed_list.flick");
    let library_uri = uri_of_path(&library_path);
    // В тексте библиотеки: `FixedList` в `return ok(FixedList<T>{...})`.
    let (line, line_text) = library_text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains("return ok(FixedList<T>"))
        .unwrap();
    let character = line_text.find("FixedList").unwrap() + 2;
    let request = |id: usize,
                   method: &str,
                   uri: &str,
                   line: usize,
                   character: usize,
                   extra: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/{method}","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}{extra}}}}}"#,
            quoted(uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&main_uri),
            quoted(text)
        ),
        // `FixedList` в `FixedList.Create` (строка 6, знак 18).
        request(2, "definition", &main_uri, 6, 18, ""),
        request(3, "rename", &main_uri, 6, 18, r#","newName":"List""#),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&library_uri),
            quoted(library_text)
        ),
        request(4, "definition", &library_uri, line, character, ""),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = |id: usize| {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap_or_else(|| panic!("no reply {id}"))
    };
    // Объявление — в копии файла библиотеки, и копия совпадает со встроенным текстом.
    let definition = reply(2).get("result").unwrap();
    assert_eq!(
        definition.get("uri").and_then(Json::as_text),
        Some(library_uri.as_str())
    );
    assert_eq!(
        std::fs::read_to_string(&library_path).unwrap(),
        library_text
    );
    // Имя библиотеки не переименовывается.
    assert!(reply(3).get("error").is_some());
    // Внутри открытой копии переходы тоже работают: `FixedList` объявлен в ней же, без
    // сообщений об ошибках в библиотеке.
    let inner = reply(4).get("result").unwrap();
    assert_eq!(
        inner.get("uri").and_then(Json::as_text),
        Some(library_uri.as_str())
    );
    assert!(!replies.iter().any(|reply| {
        reply.get("method").and_then(Json::as_text) == Some("textDocument/publishDiagnostics")
            && reply
                .at(&["params", "uri"])
                .and_then(Json::as_text)
                .is_some_and(|uri| uri == library_uri)
    }));
}

#[test]
fn outline_and_type_hints() {
    let folder = std::env::temp_dir().join(format!("flick-outline-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nstruct Particle\n{\n    public float32 mass\n}\n\nextend Particle\n{\n    public function float32 Weight(this)\n    {\n        return this.mass * 9.8\n    }\n}\n\nfunction float32 Total(Array<Particle> particles, Option<int32> limit)\n{\n    mutable float32 sum = 0.0\n    let first = particles[0]\n    for (let i in 0..particles.count)\n    {\n        sum = sum + particles[i].Weight()\n    }\n    match (limit)\n    {\n        Some(count) => sum = sum + float32.From(count)\n        None => sum = sum + first.mass\n    }\n    return sum\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/documentSymbol","params":{{"textDocument":{{"uri":{}}}}}}}"#,
            quoted(&uri)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"textDocument/inlayHint","params":{{"textDocument":{{"uri":{}}},"range":{{"start":{{"line":0,"character":0}},"end":{{"line":100,"character":0}}}}}}}}"#,
            quoted(&uri)
        ),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let items = |id: usize| -> Vec<Json> {
        let reply = replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .unwrap();
        let Some(Json::Array(items)) = reply.get("result") else {
            panic!("no items for {id}");
        };
        items.clone()
    };
    let symbols: Vec<(String, usize, Option<String>)> = items(2)
        .iter()
        .map(|item| {
            (
                item.get("name")
                    .and_then(Json::as_text)
                    .unwrap()
                    .to_string(),
                item.get("kind").and_then(Json::as_index).unwrap(),
                item.get("containerName")
                    .and_then(Json::as_text)
                    .map(str::to_string),
            )
        })
        .collect();
    assert_eq!(
        symbols,
        [
            ("Particle".to_string(), 23, None),
            ("Weight".to_string(), 6, Some("Particle".to_string())),
            ("Total".to_string(), 12, None),
        ]
    );
    // У `sum` тип записан, у `first`, `i` и `count` — подсказан.
    let hints: Vec<(usize, String)> = items(3)
        .iter()
        .map(|item| {
            (
                item.at(&["position", "line"])
                    .and_then(Json::as_index)
                    .unwrap(),
                item.get("label")
                    .and_then(Json::as_text)
                    .unwrap()
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(
        hints,
        [
            (18, "Particle".to_string()),
            (19, "index".to_string()),
            (25, "int32".to_string()),
        ]
    );
}

#[test]
fn hover_shows_signatures_and_documentation() {
    let folder = std::env::temp_dir().join(format!("flick-hover-docs-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nimport standard.math.Exponential\n\nstruct Particle\n{\n    /// Масса в килограммах.\n    public float32 mass\n}\n\n/// Вес частицы на Земле.\n///\n/// Сила тяжести — 9,8.\nfunction float32 Weight(\n    Particle particle,\n    float32 scale\n)\n{\n    return particle.mass * 9.8 * scale\n}\n\nfunction float32 Use(Particle particle)\n{\n    let heavy = Weight(particle, 1.0)\n    return heavy + Exponential(particle.mass)\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let lines: Vec<&str> = text.lines().collect();
    let line_of = |needle: &str| lines.iter().position(|line| line.contains(needle)).unwrap();
    let column = |needle: &str, word: &str| lines[line_of(needle)].find(word).unwrap() + 1;
    let request = |id: usize, line: usize, character: usize| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"textDocument/hover","params":{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}}}}}"#,
            quoted(&uri)
        )
    };
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        request(2, line_of("let heavy"), column("let heavy", "Weight")),
        request(
            3,
            line_of("Exponential(particle"),
            column("Exponential(particle", "Exponential"),
        ),
        request(
            4,
            line_of("return particle.mass"),
            column("return particle.mass", "mass"),
        ),
        request(5, line_of("return heavy"), column("return heavy", "heavy")),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let shown = |id: usize| -> String {
        replies
            .iter()
            .find(|reply| reply.get("id").and_then(Json::as_index) == Some(id))
            .and_then(|reply| reply.at(&["result", "contents", "value"]))
            .and_then(Json::as_text)
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        shown(2),
        "```flick\nfunction float32 Weight(Particle particle, float32 scale)\n```\n\nВес частицы на Земле.\n\nСила тяжести — 9,8."
    );
    let exponential = shown(3);
    assert!(
        exponential.contains("function float32 Exponential(float32 power)")
            && exponential.contains("eˣ."),
        "{exponential}"
    );
    assert_eq!(
        shown(4),
        "```flick\npublic float32 mass\n```\n\nМасса в килограммах."
    );
    // Переменная — по-прежнему тип выражения.
    assert!(shown(5).contains("heavy : float32"), "{}", shown(5));
}

#[test]
fn regions_show_how_much_memory_they_need() {
    let folder = std::env::temp_dir().join(format!("flick-regions-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("main.flick");
    let text = "module game\n\nmay_block function int32 Main()\n{\n    region frame capacity 1024\n    {\n        int32 zero = 0\n        let numbers = frame.NewArray(100, zero)\n    }\n    region small capacity 16\n    {\n        let more = small.NewArray(100, 0)\n    }\n    return 0\n}\n";
    std::fs::write(&path, text).unwrap();
    let uri = uri_of_path(&path);
    let replies = talk(&[
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{},"languageId":"flick","version":1,"text":{}}}}}}}"#,
            quoted(&uri),
            quoted(text)
        ),
        format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"textDocument/inlayHint","params":{{"textDocument":{{"uri":{}}},"range":{{"start":{{"line":0,"character":0}},"end":{{"line":100,"character":0}}}}}}}}"#,
            quoted(&uri)
        ),
        r#"{"jsonrpc":"2.0","method":"exit"}"#.to_string(),
    ]);
    std::fs::remove_dir_all(&folder).ok();
    let reply = replies
        .iter()
        .find(|reply| reply.get("id").and_then(Json::as_index) == Some(2))
        .unwrap();
    let Some(Json::Array(hints)) = reply.get("result") else {
        panic!("no hints");
    };
    let regions: Vec<(usize, usize, String)> = hints
        .iter()
        .filter(|hint| hint.get("kind").is_none())
        .map(|hint| {
            (
                hint.at(&["position", "line"])
                    .and_then(Json::as_index)
                    .unwrap(),
                hint.at(&["position", "character"])
                    .and_then(Json::as_index)
                    .unwrap(),
                hint.get("label")
                    .and_then(Json::as_text)
                    .unwrap()
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(
        regions,
        [
            (4, 30, "at most 403 bytes".to_string()),
            (
                9,
                28,
                "needs up to 403 bytes — more than the capacity".to_string()
            ),
        ]
    );
}
