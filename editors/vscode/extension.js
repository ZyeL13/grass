// Grass VS Code extension entry point (v3.28.0).
//
// Wires the bundled `grass lsp` server (diagnostics,
// hover, completion over stdio) into VS Code with a
// small hand-rolled JSON-RPC client. No dependencies:
// vscode-languageclient would be the usual choice, but
// it is an npm tree the phone cannot audit or rebuild
// offline, and the server only speaks three features.
// Plain CommonJS, no build step, so what ships is
// exactly what a reader sees here.
//
// Trust boundary: the server command comes from
// settings (grass.lsp.command/args), so the client
// only spawns it in a trusted workspace, and those
// two settings are declared restrictedConfigurations
// in package.json. Highlighting/snippets are
// declarative and work either way. The child is
// spawned without a shell; arguments are an array.
"use strict";

const { spawn } = require("child_process");

// Bounds, mirroring the server's own discipline: a
// runaway or hostile server must not grow the editor
// without limit. Diagnostics for one file are far
// below these caps in practice.
const MAX_HEADER_BYTES = 8192;
const MAX_MESSAGE_BYTES = 16 * 1024 * 1024;
const REQUEST_TIMEOUT_MS = 30000;

let vscode = null;
try {
  vscode = require("vscode");
} catch (_) {
  // Outside VS Code (the node test for the framing
  // helpers): activate() is never called there.
  vscode = null;
}

// ---- JSON-RPC framing (pure, node-testable) ----

function encodeMessage(obj) {
  const body = Buffer.from(JSON.stringify(obj), "utf8");
  const head = Buffer.from(
    "Content-Length: " + body.length + "\r\n\r\n",
    "ascii"
  );
  return Buffer.concat([head, body]);
}

// Incremental parser for Content-Length framed
// messages. onMessage(obj) per complete message;
// onError(err) once, after which the parser is dead.
function createParser(onMessage, onError) {
  let buf = Buffer.alloc(0);
  let dead = false;
  return function feed(chunk) {
    if (dead) return;
    buf = Buffer.concat([buf, chunk]);
    for (;;) {
      const split = buf.indexOf("\r\n\r\n");
      if (split === -1) {
        if (buf.length > MAX_HEADER_BYTES) {
          dead = true;
          onError(new Error("LSP header exceeds " + MAX_HEADER_BYTES + " bytes"));
        }
        return;
      }
      const header = buf.slice(0, split).toString("ascii");
      const match = /(?:^|\r\n)Content-Length:[ \t]*(\d+)[ \t]*(?:\r\n|$)/i.exec(header);
      if (!match) {
        dead = true;
        onError(new Error("LSP message without Content-Length"));
        return;
      }
      const len = Number(match[1]);
      if (!Number.isSafeInteger(len) || len > MAX_MESSAGE_BYTES) {
        dead = true;
        onError(new Error("LSP message exceeds " + MAX_MESSAGE_BYTES + " bytes"));
        return;
      }
      if (buf.length < split + 4 + len) return;
      const body = buf.slice(split + 4, split + 4 + len);
      buf = buf.slice(split + 4 + len);
      let obj;
      try {
        obj = JSON.parse(body.toString("utf8"));
      } catch (err) {
        dead = true;
        onError(err);
        return;
      }
      onMessage(obj);
    }
  };
}

// ---- client ----

class LspClient {
  constructor(output, diagnostics) {
    this.output = output;
    this.diagnostics = diagnostics;
    this.child = null;
    this.nextId = 1;
    this.pending = new Map();
    this.openUris = new Set();
    this.starting = null;
    this.stopped = true;
    this.errorShown = false;
  }

  config() {
    const cfg = vscode.workspace.getConfiguration("grass.lsp");
    const command = cfg.get("command", "grass");
    const args = cfg.get("args", ["lsp"]);
    return {
      enabled: cfg.get("enabled", true) !== false,
      command: typeof command === "string" && command !== "" ? command : "grass",
      args: Array.isArray(args) && args.every((a) => typeof a === "string")
        ? args.slice()
        : ["lsp"],
    };
  }

  async start() {
    if (this.child) return true;
    if (this.starting) return this.starting;
    const cfg = this.config();
    if (!cfg.enabled) return false;
    if (!vscode.workspace.isTrusted) {
      this.output.appendLine(
        "grass lsp not started: workspace is not trusted " +
          "(the server command comes from settings)."
      );
      return false;
    }
    this.stopped = false;
    this.starting = this.spawnAndInitialize(cfg)
      .then(() => true)
      .catch((err) => {
        this.fail("could not start grass lsp: " + err.message);
        return false;
      })
      .finally(() => {
        this.starting = null;
      });
    return this.starting;
  }

  async spawnAndInitialize(cfg) {
    const child = spawn(cfg.command, cfg.args, {
      shell: false,
      stdio: ["pipe", "pipe", "pipe"],
    });
    this.child = child;
    child.stderr.on("data", (d) => {
      this.output.append("[grass lsp] " + d.toString("utf8"));
    });
    child.stdout.on(
      "data",
      createParser(
        (msg) => this.onMessage(msg),
        (err) => this.fail("grass lsp protocol error: " + err.message)
      )
    );
    child.on("error", (err) => {
      this.fail("grass lsp failed to run: " + err.message);
    });
    // A dead server turns the next stdin write into an
    // EPIPE 'error' event; unhandled, it would take the
    // extension host down with it. Report it through
    // the same failure path as a crash (stop() clears
    // this.child first, so a deliberate stop stays
    // silent).
    child.stdin.on("error", (err) => {
      if (this.child === child && !this.stopped) {
        this.fail("grass lsp pipe broke: " + err.message);
      }
    });
    child.stdout.on("error", () => {});
    child.stderr.on("error", () => {});
    child.on("exit", (code, signal) => {
      const wasRunning = this.child === child;
      if (wasRunning) this.child = null;
      this.rejectAll(new Error("grass lsp exited"));
      if (wasRunning && !this.stopped) {
        this.fail(
          "grass lsp exited (code " + code + ", signal " + signal +
            "); run 'Grass: Restart Language Server' to retry."
        );
      }
    });
    const folders = vscode.workspace.workspaceFolders;
    await this.request("initialize", {
      processId: process.pid,
      rootUri: folders && folders.length ? folders[0].uri.toString() : null,
      capabilities: {},
      workspaceFolders: folders
        ? folders.map((f) => ({ uri: f.uri.toString(), name: f.name }))
        : null,
    });
    this.notify("initialized", {});
    for (const doc of vscode.workspace.textDocuments) {
      this.didOpen(doc);
    }
  }

  onMessage(msg) {
    if (msg && typeof msg === "object" && "id" in msg &&
        (("result" in msg) || ("error" in msg))) {
      const entry = this.pending.get(msg.id);
      if (!entry) return;
      this.pending.delete(msg.id);
      clearTimeout(entry.timer);
      if (msg.error) {
        entry.reject(new Error(msg.error.message || "LSP error"));
      } else {
        entry.resolve(msg.result);
      }
      return;
    }
    if (msg && msg.method === "textDocument/publishDiagnostics") {
      this.applyDiagnostics(msg.params);
    }
    // Server requests/notifications beyond diagnostics
    // are not part of grass lsp's advertised surface;
    // anything else is ignored, never acted on.
  }

  applyDiagnostics(params) {
    if (!params || typeof params.uri !== "string" ||
        !Array.isArray(params.diagnostics)) {
      return;
    }
    let uri;
    try {
      uri = vscode.Uri.parse(params.uri);
    } catch (_) {
      return;
    }
    const severities = {
      1: vscode.DiagnosticSeverity.Error,
      2: vscode.DiagnosticSeverity.Warning,
      3: vscode.DiagnosticSeverity.Information,
      4: vscode.DiagnosticSeverity.Hint,
    };
    const diags = params.diagnostics.slice(0, 1000).map((d) => {
      const r = (d && d.range) || {};
      const s = r.start || {};
      const e = r.end || s;
      const range = new vscode.Range(
        s.line | 0, s.character | 0, e.line | 0, e.character | 0
      );
      const diag = new vscode.Diagnostic(
        range,
        String((d && d.message) || ""),
        severities[d && d.severity] || vscode.DiagnosticSeverity.Error
      );
      diag.source = "grass";
      return diag;
    });
    this.diagnostics.set(uri, diags);
  }

  send(obj) {
    if (!this.child || !this.child.stdin.writable) {
      throw new Error("grass lsp is not running");
    }
    this.child.stdin.write(encodeMessage(obj));
  }

  request(method, params) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error("grass lsp request timed out: " + method));
      }, REQUEST_TIMEOUT_MS);
      this.pending.set(id, { resolve, reject, timer });
      try {
        this.send({ jsonrpc: "2.0", id, method, params });
      } catch (err) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(err);
      }
    });
  }

  notify(method, params) {
    try {
      this.send({ jsonrpc: "2.0", method, params });
    } catch (_) {
      // Notifications to a dead server are dropped;
      // the exit handler already reported the failure.
    }
  }

  rejectAll(err) {
    for (const entry of this.pending.values()) {
      clearTimeout(entry.timer);
      entry.reject(err);
    }
    this.pending.clear();
  }

  fail(message) {
    this.output.appendLine(message);
    if (!this.errorShown) {
      this.errorShown = true;
      vscode.window.showErrorMessage("Grass: " + message);
    }
    if (this.child) {
      const child = this.child;
      this.child = null;
      child.kill();
    }
    this.openUris.clear();
  }

  isGrassFile(doc) {
    return doc && doc.languageId === "grass" && doc.uri.scheme === "file";
  }

  didOpen(doc) {
    if (!this.child || !this.isGrassFile(doc)) return;
    const uri = doc.uri.toString();
    if (this.openUris.has(uri)) return;
    this.openUris.add(uri);
    this.notify("textDocument/didOpen", {
      textDocument: {
        uri,
        languageId: "grass",
        version: doc.version,
        text: doc.getText(),
      },
    });
  }

  didChange(doc) {
    if (!this.child || !this.isGrassFile(doc)) return;
    const uri = doc.uri.toString();
    if (!this.openUris.has(uri)) {
      this.didOpen(doc);
      return;
    }
    // Full sync (the server advertises change: 1).
    this.notify("textDocument/didChange", {
      textDocument: { uri, version: doc.version },
      contentChanges: [{ text: doc.getText() }],
    });
  }

  didClose(doc) {
    if (!this.isGrassFile(doc)) return;
    const uri = doc.uri.toString();
    this.diagnostics.delete(doc.uri);
    if (!this.child || !this.openUris.delete(uri)) return;
    this.notify("textDocument/didClose", {
      textDocument: { uri },
    });
  }

  async stop() {
    this.stopped = true;
    const child = this.child;
    this.child = null;
    this.openUris.clear();
    this.diagnostics.clear();
    if (!child) return;
    try {
      // Best-effort clean shutdown, bounded: a hung
      // server must not hang deactivation.
      const id = this.nextId++;
      child.stdin.write(encodeMessage({
        jsonrpc: "2.0", id, method: "shutdown", params: null,
      }));
      child.stdin.write(encodeMessage({
        jsonrpc: "2.0", method: "exit", params: null,
      }));
    } catch (_) {
      // Fall through to kill.
    }
    setTimeout(() => {
      if (!child.killed) child.kill();
    }, 2000).unref();
  }

  async restart() {
    await this.stop();
    this.errorShown = false;
    this.stopped = false;
    await this.start();
  }
}

let activeClient = null;

function activate(context) {
  const output = vscode.window.createOutputChannel("Grass");
  const diagnostics = vscode.languages.createDiagnosticCollection("grass");
  const client = new LspClient(output, diagnostics);
  activeClient = client;
  context.subscriptions.push(output, diagnostics);

  const selector = { language: "grass", scheme: "file" };

  context.subscriptions.push(
    vscode.languages.registerHoverProvider(selector, {
      async provideHover(doc, position) {
        if (!(await client.start())) return null;
        client.didOpen(doc);
        let result;
        try {
          result = await client.request("textDocument/hover", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: position.line, character: position.character },
          });
        } catch (_) {
          return null;
        }
        if (!result || !result.contents) return null;
        const value = typeof result.contents === "string"
          ? result.contents
          : result.contents.value;
        if (typeof value !== "string" || value === "") return null;
        const md = new vscode.MarkdownString(value);
        let range;
        if (result.range) {
          range = new vscode.Range(
            result.range.start.line, result.range.start.character,
            result.range.end.line, result.range.end.character
          );
        }
        return new vscode.Hover(md, range);
      },
    }),
    vscode.languages.registerCompletionItemProvider(selector, {
      async provideCompletionItems(doc, position) {
        if (!(await client.start())) return [];
        client.didOpen(doc);
        let result;
        try {
          result = await client.request("textDocument/completion", {
            textDocument: { uri: doc.uri.toString() },
            position: { line: position.line, character: position.character },
          });
        } catch (_) {
          return [];
        }
        const items = Array.isArray(result)
          ? result
          : (result && result.items) || [];
        return items.map((item) => {
          const completion = new vscode.CompletionItem(
            String(item.label),
            item.kind
          );
          if (item.detail) completion.detail = String(item.detail);
          if (item.documentation) {
            completion.documentation = new vscode.MarkdownString(
              typeof item.documentation === "string"
                ? item.documentation
                : String(item.documentation.value || "")
            );
          }
          return completion;
        });
      },
    }),
    vscode.commands.registerCommand("grass.restartLsp", () => client.restart()),
    vscode.workspace.onDidOpenTextDocument((doc) => {
      if (client.isGrassFile(doc)) {
        client.start().then(() => client.didOpen(doc));
      }
    }),
    vscode.workspace.onDidChangeTextDocument((event) => {
      client.didChange(event.document);
    }),
    vscode.workspace.onDidCloseTextDocument((doc) => client.didClose(doc)),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("grass.lsp")) client.restart();
    }),
    vscode.workspace.onDidGrantWorkspaceTrust(() => client.start())
  );

  if (vscode.workspace.textDocuments.some((d) => client.isGrassFile(d))) {
    client.start();
  }
  return { client };
}

async function deactivate() {
  if (activeClient) {
    await activeClient.stop();
    activeClient = null;
  }
}

module.exports = {
  activate,
  deactivate,
  _test: { encodeMessage, createParser, MAX_MESSAGE_BYTES },
};
