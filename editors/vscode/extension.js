// Расширение VS Code для Flick: запускает `flick lsp` и показывает то, что он отвечает.
// Свой маленький клиент протокола (без сторонних пакетов): папку расширения достаточно
// положить в `~/.vscode/extensions` — `npm install` не нужен.

"use strict";

const vscode = require("vscode");
const childProcess = require("child_process");

let server = null;

/** Соединение с `flick lsp`: запросы с номерами и уведомления в обе стороны. */
class Connection {
  constructor(command, onNotification) {
    this.process = childProcess.spawn(command, ["lsp"], { stdio: ["pipe", "pipe", "pipe"] });
    this.onNotification = onNotification;
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = Buffer.alloc(0);
    this.process.stdout.on("data", (chunk) => this.receive(chunk));
    this.process.stderr.on("data", (chunk) => console.error(`flick lsp: ${chunk}`));
    this.process.on("error", (error) => {
      vscode.window.showErrorMessage(
        `Flick: cannot start \`${command} lsp\` (${error.message}). Set "flick.compilerPath" in the settings.`
      );
    });
    this.process.on("exit", () => {
      for (const { reject } of this.pending.values()) {
        reject(new Error("flick lsp has stopped"));
      }
      this.pending.clear();
    });
  }

  send(message) {
    const body = Buffer.from(JSON.stringify(message), "utf8");
    this.process.stdin.write(`Content-Length: ${body.length}\r\n\r\n`);
    this.process.stdin.write(body);
  }

  request(method, params) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.send({ jsonrpc: "2.0", id, method, params });
    });
  }

  notify(method, params) {
    this.send({ jsonrpc: "2.0", method, params });
  }

  receive(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    for (;;) {
      const headerEnd = this.buffer.indexOf("\r\n\r\n");
      if (headerEnd < 0) {
        return;
      }
      const header = this.buffer.subarray(0, headerEnd).toString("ascii");
      const match = /Content-Length:\s*(\d+)/i.exec(header);
      if (!match) {
        this.buffer = this.buffer.subarray(headerEnd + 4);
        continue;
      }
      const length = Number(match[1]);
      const start = headerEnd + 4;
      if (this.buffer.length < start + length) {
        return;
      }
      const message = JSON.parse(this.buffer.subarray(start, start + length).toString("utf8"));
      this.buffer = this.buffer.subarray(start + length);
      if (message.id !== undefined && this.pending.has(message.id)) {
        const { resolve, reject } = this.pending.get(message.id);
        this.pending.delete(message.id);
        if (message.error) {
          reject(new Error(message.error.message));
        } else {
          resolve(message.result);
        }
      } else if (message.method) {
        this.onNotification(message.method, message.params);
      }
    }
  }

  stop() {
    this.request("shutdown", null)
      .catch(() => {})
      .finally(() => {
        this.notify("exit", null);
        this.process.kill();
      });
  }
}

const toRange = (range) =>
  new vscode.Range(range.start.line, range.start.character, range.end.line, range.end.character);

const isFlick = (document) => document.languageId === "flick" && document.uri.scheme === "file";

function activate(context) {
  const command = vscode.workspace.getConfiguration("flick").get("compilerPath") || "flick";
  const diagnostics = vscode.languages.createDiagnosticCollection("flick");
  context.subscriptions.push(diagnostics);

  server = new Connection(command, (method, params) => {
    if (method !== "textDocument/publishDiagnostics") {
      return;
    }
    const uri = vscode.Uri.parse(params.uri);
    diagnostics.set(
      uri,
      params.diagnostics.map((item) => {
        const severity =
          item.severity === 1 ? vscode.DiagnosticSeverity.Error : vscode.DiagnosticSeverity.Warning;
        const diagnostic = new vscode.Diagnostic(toRange(item.range), item.message, severity);
        diagnostic.source = "flick";
        return diagnostic;
      })
    );
  });

  const ready = server.request("initialize", {
    processId: process.pid,
    rootUri: null,
    capabilities: {},
  });
  ready.then(() => {
    server.notify("initialized", {});
    for (const document of vscode.workspace.textDocuments) {
      opened(document);
    }
  });

  const versions = new Map();
  const opened = (document) => {
    if (!isFlick(document)) {
      return;
    }
    versions.set(document.uri.toString(), document.version);
    server.notify("textDocument/didOpen", {
      textDocument: {
        uri: document.uri.toString(),
        languageId: "flick",
        version: document.version,
        text: document.getText(),
      },
    });
  };

  // Правки приходят часто: проверка — после паузы в наборе. Перед запросом о файле
  // (тип, переход, форматирование) отложенная правка уходит сразу.
  const timers = new Map();
  const sendChange = (document) => {
    const key = document.uri.toString();
    clearTimeout(timers.get(key));
    timers.delete(key);
    if (versions.get(key) === document.version) {
      return;
    }
    versions.set(key, document.version);
    server.notify("textDocument/didChange", {
      textDocument: { uri: key, version: document.version },
      contentChanges: [{ text: document.getText() }],
    });
  };
  context.subscriptions.push(
    vscode.workspace.onDidOpenTextDocument((document) => ready.then(() => opened(document))),
    vscode.workspace.onDidChangeTextDocument((event) => {
      const document = event.document;
      if (!isFlick(document)) {
        return;
      }
      const key = document.uri.toString();
      clearTimeout(timers.get(key));
      timers.set(
        key,
        setTimeout(() => sendChange(document), 300)
      );
    }),
    vscode.workspace.onDidSaveTextDocument((document) => {
      if (isFlick(document)) {
        server.notify("textDocument/didSave", { textDocument: { uri: document.uri.toString() } });
      }
    }),
    vscode.workspace.onDidCloseTextDocument((document) => {
      if (isFlick(document)) {
        server.notify("textDocument/didClose", { textDocument: { uri: document.uri.toString() } });
      }
    }),
    vscode.languages.registerHoverProvider("flick", {
      async provideHover(document, position) {
        sendChange(document);
        const result = await server.request("textDocument/hover", {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        if (!result) {
          return null;
        }
        return new vscode.Hover(
          new vscode.MarkdownString(result.contents.value),
          result.range ? toRange(result.range) : undefined
        );
      },
    }),
    vscode.languages.registerDefinitionProvider("flick", {
      async provideDefinition(document, position) {
        sendChange(document);
        const result = await server.request("textDocument/definition", {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        if (!result) {
          return null;
        }
        return new vscode.Location(vscode.Uri.parse(result.uri), toRange(result.range));
      },
    }),
    vscode.languages.registerCompletionItemProvider(
      "flick",
      {
        async provideCompletionItems(document, position) {
          sendChange(document);
          const items = await server.request("textDocument/completion", {
            textDocument: { uri: document.uri.toString() },
            position: { line: position.line, character: position.character },
          });
          // Номера видов у VS Code на единицу меньше, чем в протоколе.
          return (items || []).map((item) => {
            const completion = new vscode.CompletionItem(item.label, item.kind - 1);
            if (item.detail) {
              completion.detail = item.detail;
            }
            return completion;
          });
        },
      },
      "."
    ),
    vscode.languages.registerSignatureHelpProvider(
      "flick",
      {
        async provideSignatureHelp(document, position) {
          sendChange(document);
          const result = await server.request("textDocument/signatureHelp", {
            textDocument: { uri: document.uri.toString() },
            position: { line: position.line, character: position.character },
          });
          if (!result) {
            return null;
          }
          const help = new vscode.SignatureHelp();
          help.signatures = result.signatures.map((signature) => {
            const information = new vscode.SignatureInformation(signature.label);
            information.parameters = signature.parameters.map(
              (parameter) => new vscode.ParameterInformation(parameter.label)
            );
            return information;
          });
          help.activeSignature = result.activeSignature;
          help.activeParameter = result.activeParameter;
          return help;
        },
      },
      "(",
      ","
    ),
    vscode.languages.registerReferenceProvider("flick", {
      async provideReferences(document, position) {
        sendChange(document);
        const places = await server.request("textDocument/references", {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
        });
        return (places || []).map(
          (place) => new vscode.Location(vscode.Uri.parse(place.uri), toRange(place.range))
        );
      },
    }),
    vscode.languages.registerRenameProvider("flick", {
      async provideRenameEdits(document, position, newName) {
        sendChange(document);
        const result = await server.request("textDocument/rename", {
          textDocument: { uri: document.uri.toString() },
          position: { line: position.line, character: position.character },
          newName,
        });
        const edit = new vscode.WorkspaceEdit();
        for (const [uri, edits] of Object.entries(result.changes || {})) {
          for (const item of edits) {
            edit.replace(vscode.Uri.parse(uri), toRange(item.range), item.newText);
          }
        }
        return edit;
      },
    }),
    vscode.languages.registerCodeActionsProvider("flick", {
      async provideCodeActions(document, range) {
        sendChange(document);
        const actions = await server.request("textDocument/codeAction", {
          textDocument: { uri: document.uri.toString() },
          range: {
            start: { line: range.start.line, character: range.start.character },
            end: { line: range.end.line, character: range.end.character },
          },
          context: { diagnostics: [] },
        });
        // Быстрые исправления: те же готовые правки, что применяет `flick fix`.
        return (actions || []).map((action) => {
          const item = new vscode.CodeAction(action.title, vscode.CodeActionKind.QuickFix);
          const edit = new vscode.WorkspaceEdit();
          for (const [uri, edits] of Object.entries(action.edit.changes || {})) {
            for (const change of edits) {
              edit.replace(vscode.Uri.parse(uri), toRange(change.range), change.newText);
            }
          }
          item.edit = edit;
          return item;
        });
      },
    }),
    vscode.languages.registerDocumentFormattingEditProvider("flick", {
      async provideDocumentFormattingEdits(document) {
        sendChange(document);
        const edits = await server.request("textDocument/formatting", {
          textDocument: { uri: document.uri.toString() },
          options: { tabSize: 4, insertSpaces: true },
        });
        return (edits || []).map((edit) => vscode.TextEdit.replace(toRange(edit.range), edit.newText));
      },
    })
  );
}

function deactivate() {
  if (server) {
    server.stop();
    server = null;
  }
}

module.exports = { activate, deactivate };
