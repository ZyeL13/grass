// Tests for LSP-lite (v3.17, lsp.go). The session test
// speaks framed JSON-RPC to the real built `grass lsp`
// binary with the real grassc behind it; the protocol
// edge tests run runLSP in-process with a fake diagnose
// so malformed/oversize/bounds cases stay fast and
// exact. Diagnostics themselves are grassc's — the
// Rust diagnose tests pin the compiler side.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"testing"
	"time"
)

// lspFrame frames one JSON-RPC value the way an editor
// would: Content-Length header, blank line, body.
func lspFrame(t *testing.T, v any) []byte {
	t.Helper()
	body, err := json.Marshal(v)
	if err != nil {
		t.Fatalf("marshal frame: %v", err)
	}
	return []byte(fmt.Sprintf("Content-Length: %d\r\n\r\n%s", len(body), body))
}

func lspFrameRaw(body string) []byte {
	return []byte(fmt.Sprintf("Content-Length: %d\r\n\r\n%s", len(body), body))
}

// parseLSPFrames decodes every framed message in out,
// failing on any unframed byte (stdout is protocol-only).
func parseLSPFrames(t *testing.T, out []byte) []map[string]any {
	t.Helper()
	var msgs []map[string]any
	for len(out) > 0 {
		head, rest, ok := bytes.Cut(out, []byte("\r\n\r\n"))
		if !ok {
			t.Fatalf("unframed output: %q", out)
		}
		var length int
		if _, err := fmt.Sscanf(string(head), "Content-Length: %d", &length); err != nil {
			t.Fatalf("bad frame header %q: %v", head, err)
		}
		if length < 0 || length > len(rest) {
			t.Fatalf("frame length %d past output %d", length, len(rest))
		}
		var msg map[string]any
		if err := json.Unmarshal(rest[:length], &msg); err != nil {
			t.Fatalf("frame body not JSON: %v (%q)", err, rest[:length])
		}
		msgs = append(msgs, msg)
		out = rest[length:]
	}
	return msgs
}

// runLSPBytes feeds input to an in-process server with
// the given diagnose and returns exit code + messages.
func runLSPBytes(t *testing.T, input []byte, diagnose diagnoseFunc) (int, []map[string]any) {
	t.Helper()
	var out bytes.Buffer
	code := runLSP(bytes.NewReader(input), &out, diagnose)
	return code, parseLSPFrames(t, out.Bytes())
}

// errWriter fails every write, like a broken pipe.
type errWriter struct{}

func (errWriter) Write([]byte) (int, error) {
	return 0, fmt.Errorf("write: broken pipe")
}

func lspRequest(id int, method string, params any) map[string]any {
	m := map[string]any{"jsonrpc": "2.0", "id": id, "method": method}
	if params != nil {
		m["params"] = params
	}
	return m
}

func lspNotify(method string, params any) map[string]any {
	m := map[string]any{"jsonrpc": "2.0", "method": method}
	if params != nil {
		m["params"] = params
	}
	return m
}

func lspInit(t *testing.T) []byte {
	t.Helper()
	input := lspFrame(t, lspRequest(1, "initialize", map[string]any{"capabilities": map[string]any{}}))
	input = append(input, lspFrame(t, lspNotify("initialized", map[string]any{}))...)
	return input
}

func lspByID(msgs []map[string]any, id float64) map[string]any {
	for _, m := range msgs {
		if m["id"] == id {
			return m
		}
	}
	return nil
}

func lspPublishes(msgs []map[string]any) []map[string]any {
	var out []map[string]any
	for _, m := range msgs {
		if m["method"] == "textDocument/publishDiagnostics" {
			out = append(out, m["params"].(map[string]any))
		}
	}
	return out
}

func lspErrorCode(t *testing.T, msg map[string]any) float64 {
	t.Helper()
	if msg == nil {
		t.Fatalf("missing response message")
	}
	errObj, ok := msg["error"].(map[string]any)
	if !ok {
		t.Fatalf("message has no error object: %v", msg)
	}
	return errObj["code"].(float64)
}

// TestLSPSessionDiagnosticsHoverCompletion — the real
// binary, real grassc: initialize capabilities, an
// unsaved buffer diagnosed against a relative import
// (error appears, then clears on didChange), hover for
// a declared function and a builtin, deterministic
// sorted completion, shutdown/exit code 0, and no file
// written anywhere (saved entry byte-identical, no
// temp/binary litter in the project dir).
func TestLSPSessionDiagnosticsHoverCompletion(t *testing.T) {
	dir := t.TempDir()
	grass := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 2\n")
	saved := "fn main() { print(saved_broken) }\n"
	mainPath := writeFile(t, dir, "main.grass", saved)
	uri := pathToFileURI(mainPath)

	var input []byte
	input = append(input, lspInit(t)...)
	open := func(version int, text string) {
		input = append(input, lspFrame(t, lspNotify("textDocument/didOpen", map[string]any{
			"textDocument": map[string]any{
				"uri": uri, "languageId": "grass", "version": version, "text": text,
			},
		}))...)
	}
	change := func(version int, text string) {
		input = append(input, lspFrame(t, lspNotify("textDocument/didChange", map[string]any{
			"textDocument":   map[string]any{"uri": uri, "version": version},
			"contentChanges": []any{map[string]any{"text": text}},
		}))...)
	}
	// Unsaved buffer: imports lib.grass relative to the
	// document and misuses it. The saved file's own
	// error (saved_broken) must not appear — the buffer
	// is what is diagnosed.
	open(1, "import \"lib.grass\"\nfn main() { print(double(\"x\")) }\n")
	// Fixed buffer: diagnostics clear.
	change(2, "import \"lib.grass\"\nfn helper(y) => double(y) + 1\nfn main() { print(helper(21)) }\n")
	// Hover the declared helper call (line 2, inside
	// "helper") and the print builtin.
	input = append(input, lspFrame(t, lspRequest(2, "textDocument/hover", map[string]any{
		"textDocument": map[string]any{"uri": uri},
		"position":     map[string]any{"line": 2, "character": 20},
	}))...)
	input = append(input, lspFrame(t, lspRequest(3, "textDocument/hover", map[string]any{
		"textDocument": map[string]any{"uri": uri},
		"position":     map[string]any{"line": 2, "character": 13},
	}))...)
	// Completion with prefix "hel" (cursor after it on
	// line 2) and with no prefix (line 0 start).
	input = append(input, lspFrame(t, lspRequest(4, "textDocument/completion", map[string]any{
		"textDocument": map[string]any{"uri": uri},
		"position":     map[string]any{"line": 2, "character": 21},
	}))...)
	input = append(input, lspFrame(t, lspRequest(5, "textDocument/completion", map[string]any{
		"textDocument": map[string]any{"uri": uri},
		"position":     map[string]any{"line": 0, "character": 0},
	}))...)
	input = append(input, lspFrame(t, lspNotify("textDocument/didClose", map[string]any{
		"textDocument": map[string]any{"uri": uri},
	}))...)
	input = append(input, lspFrame(t, lspRequest(6, "shutdown", nil))...)
	input = append(input, lspFrame(t, lspNotify("exit", nil))...)

	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, grass, "lsp")
	cmd.Env = append(os.Environ(), "GRASS_GRASSC="+grassc)
	cmd.Stdin = bytes.NewReader(input)
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		t.Fatalf("grass lsp exit: %v (stderr %q)", err, stderr.String())
	}
	if stderr.Len() != 0 {
		t.Fatalf("grass lsp wrote to stderr: %q", stderr.String())
	}
	msgs := parseLSPFrames(t, stdout.Bytes())

	init := lspByID(msgs, 1)
	if init == nil {
		t.Fatalf("no initialize response in %v", msgs)
	}
	caps := init["result"].(map[string]any)["capabilities"].(map[string]any)
	sync := caps["textDocumentSync"].(map[string]any)
	if sync["openClose"] != true || sync["change"] != float64(1) ||
		caps["hoverProvider"] != true || caps["positionEncoding"] != "utf-16" {
		t.Fatalf("capabilities wrong: %v", caps)
	}
	if _, ok := caps["completionProvider"]; !ok {
		t.Fatalf("completionProvider missing: %v", caps)
	}
	info := init["result"].(map[string]any)["serverInfo"].(map[string]any)
	if info["version"] != version {
		t.Fatalf("serverInfo version %v, want %s", info["version"], version)
	}

	pubs := lspPublishes(msgs)
	if len(pubs) != 3 {
		t.Fatalf("want 3 publishDiagnostics (error, clear, close-clear), got %d: %v", len(pubs), pubs)
	}
	diags := pubs[0]["diagnostics"].([]any)
	if len(diags) != 1 {
		t.Fatalf("want 1 diagnostic for the broken buffer, got %v", diags)
	}
	d := diags[0].(map[string]any)
	if pubs[0]["uri"] != uri || pubs[0]["version"] != float64(1) ||
		d["severity"] != float64(1) || d["source"] != "grassc" ||
		strings.Contains(d["message"].(string), "saved_broken") {
		t.Fatalf("diagnostic wrong (buffer, not saved file, must be diagnosed): %v", pubs[0])
	}
	rng := d["range"].(map[string]any)
	if rng["start"].(map[string]any)["line"] != float64(1) {
		t.Fatalf("diagnostic line wrong: %v", rng)
	}
	if len(pubs[1]["diagnostics"].([]any)) != 0 || pubs[1]["version"] != float64(2) {
		t.Fatalf("diagnostics did not clear on fix: %v", pubs[1])
	}
	if len(pubs[2]["diagnostics"].([]any)) != 0 {
		t.Fatalf("diagnostics did not clear on close: %v", pubs[2])
	}

	hoverFn := lspByID(msgs, 2)["result"].(map[string]any)
	if !strings.Contains(hoverFn["contents"].(map[string]any)["value"].(string), "fn helper(y)") {
		t.Fatalf("hover for declared fn wrong: %v", hoverFn)
	}
	hoverBuiltin := lspByID(msgs, 3)["result"].(map[string]any)
	if !strings.Contains(hoverBuiltin["contents"].(map[string]any)["value"].(string), "print(x)") {
		t.Fatalf("hover for builtin wrong: %v", hoverBuiltin)
	}

	comp := lspByID(msgs, 4)["result"].(map[string]any)
	items := comp["items"].([]any)
	if len(items) != 1 || items[0].(map[string]any)["label"] != "helper" {
		t.Fatalf("prefix completion wrong: %v", comp)
	}
	all := lspByID(msgs, 5)["result"].(map[string]any)
	allItems := all["items"].([]any)
	labels := make([]string, 0, len(allItems))
	for _, it := range allItems {
		labels = append(labels, it.(map[string]any)["label"].(string))
	}
	if !sort.IsSorted(sort.StringSlice(labels)) {
		t.Fatalf("completion not sorted: %v", labels)
	}
	// 101 keywords + declared helper/main/y/double? No:
	// double lives in the import, not this document, so
	// symbols are helper, main, y.
	if len(labels) != 101+3 || all["isIncomplete"] != false {
		t.Fatalf("full completion count %d incomplete %v, want 100/false: %v",
			len(labels), all["isIncomplete"], labels)
	}
	for _, want := range []string{"clone", "json_del", "fn", "helper", "main", "y"} {
		found := false
		for _, label := range labels {
			if label == want {
				found = true
			}
		}
		if !found {
			t.Fatalf("completion missing %q: %v", want, labels)
		}
	}
	if shut := lspByID(msgs, 6); shut == nil || shut["result"] != nil {
		t.Fatalf("shutdown response wrong: %v", shut)
	}

	// Nothing written: saved entry identical, project
	// dir holds exactly the two source files (+ the
	// built grass binary buildGrass put there).
	after, err := os.ReadFile(mainPath)
	if err != nil || string(after) != saved {
		t.Fatalf("saved file changed: %q err %v", after, err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read dir: %v", err)
	}
	var names []string
	for _, e := range entries {
		names = append(names, e.Name())
	}
	sort.Strings(names)
	if strings.Join(names, ",") != "grass,lib.grass,main.grass" {
		t.Fatalf("lsp left files behind: %v", names)
	}
}

// TestLSPMalformedOversizeAndLifecycle — protocol
// edges in-process: request before initialize,
// malformed JSON, batch array, unknown method, an
// oversize message discarded with the server still
// serving, second initialize, request after shutdown,
// and the exit-code lifecycle (exit/EOF without
// shutdown = 1, after shutdown = 0). Fatal framing
// (bad/missing Content-Length) answers once and exits.
func TestLSPMalformedOversizeAndLifecycle(t *testing.T) {
	diagnose := func(path, text string) []diagnostic { return nil }

	var input []byte
	// Request before initialize.
	input = append(input, lspFrame(t, lspRequest(9, "textDocument/hover", map[string]any{}))...)
	// Malformed JSON body, then a batch array: both
	// answered, stream stays in sync.
	input = append(input, lspFrameRaw("{not json")...)
	input = append(input, lspFrameRaw(`[{"jsonrpc":"2.0","id":1,"method":"initialize"}]`)...)
	input = append(input, lspInit(t)...)
	// Unknown request + unknown notification (dropped).
	input = append(input, lspFrame(t, lspRequest(10, "textDocument/definition", map[string]any{}))...)
	input = append(input, lspFrame(t, lspNotify("workspace/didChangeWatchedFiles", map[string]any{}))...)
	// Oversize message: discarded, error answered, and
	// the next request still works.
	big := strings.Repeat("x", lspMaxMessageBytes+10)
	input = append(input, lspFrameRaw(big)...)
	// Second initialize is an error, not a reset.
	input = append(input, lspFrame(t, lspRequest(11, "initialize", map[string]any{}))...)
	input = append(input, lspFrame(t, lspRequest(12, "shutdown", nil))...)
	// Request after shutdown.
	input = append(input, lspFrame(t, lspRequest(13, "textDocument/hover", map[string]any{}))...)
	input = append(input, lspFrame(t, lspNotify("exit", nil))...)

	code, msgs := runLSPBytes(t, input, diagnose)
	if code != 0 {
		t.Fatalf("exit code %d, want 0 after shutdown", code)
	}
	if got := lspErrorCode(t, lspByID(msgs, 9)); got != lspErrNotInitialized {
		t.Fatalf("before-initialize code %v, want %d", got, lspErrNotInitialized)
	}
	var parseErrs, invalidErrs int
	for _, m := range msgs {
		if m["id"] == nil {
			switch lspErrorCode(t, m) {
			case lspErrParse:
				parseErrs++
			case lspErrInvalidRequest:
				invalidErrs++
			}
		}
	}
	// Malformed JSON = parse; batch + oversize = invalid.
	if parseErrs != 1 || invalidErrs != 2 {
		t.Fatalf("id-null errors parse=%d invalid=%d, want 1/2: %v", parseErrs, invalidErrs, msgs)
	}
	if got := lspErrorCode(t, lspByID(msgs, 10)); got != lspErrMethodNotFound {
		t.Fatalf("unknown method code %v, want %d", got, lspErrMethodNotFound)
	}
	if got := lspErrorCode(t, lspByID(msgs, 11)); got != lspErrInvalidRequest {
		t.Fatalf("second initialize code %v, want %d", got, lspErrInvalidRequest)
	}
	if got := lspErrorCode(t, lspByID(msgs, 13)); got != lspErrInvalidRequest {
		t.Fatalf("after-shutdown code %v, want %d", got, lspErrInvalidRequest)
	}

	// Lifecycle exit codes.
	exitNoShutdown := append(lspInit(t), lspFrame(t, lspNotify("exit", nil))...)
	if code, _ := runLSPBytes(t, exitNoShutdown, diagnose); code != 1 {
		t.Fatalf("exit without shutdown code %d, want 1", code)
	}
	if code, _ := runLSPBytes(t, lspInit(t), diagnose); code != 1 {
		t.Fatalf("EOF without shutdown code %d, want 1", code)
	}
	shutdownEOF := append(lspInit(t), lspFrame(t, lspRequest(2, "shutdown", nil))...)
	if code, _ := runLSPBytes(t, shutdownEOF, diagnose); code != 0 {
		t.Fatalf("EOF after shutdown code %d, want 0", code)
	}
	if code, msgs := runLSPBytes(t, nil, diagnose); code != 1 || len(msgs) != 0 {
		t.Fatalf("immediate EOF code %d msgs %v, want 1/none", code, msgs)
	}

	// Strict initialize: missing params, missing or
	// mistyped capabilities, mistyped known fields and
	// a null id are all rejected, and none of them
	// initializes the server — a corrected initialize
	// afterwards still works.
	var strict []byte
	strict = append(strict, lspFrame(t, lspRequest(21, "initialize", nil))...)
	strict = append(strict, lspFrame(t, lspRequest(22, "initialize", map[string]any{}))...)
	strict = append(strict, lspFrame(t, lspRequest(23, "initialize",
		map[string]any{"capabilities": "yes"}))...)
	strict = append(strict, lspFrame(t, lspRequest(24, "initialize",
		map[string]any{"capabilities": map[string]any{}, "processId": "me"}))...)
	strict = append(strict, lspFrameRaw(
		`{"jsonrpc":"2.0","id":null,"method":"initialize","params":{"capabilities":{}}}`)...)
	// Residual leniency (v3.29.3): fractional/negative
	// processId, malformed workspaceFolders/clientInfo/
	// locale/workDoneToken, a non-object capability
	// group and a non-URI rootUri are all rejected.
	for id, params := range map[int]map[string]any{
		26: {"capabilities": map[string]any{}, "processId": 1.5},
		27: {"capabilities": map[string]any{}, "processId": -3},
		28: {"capabilities": map[string]any{}, "workspaceFolders": []any{123}},
		29: {"capabilities": map[string]any{}, "workspaceFolders": []any{
			map[string]any{"uri": "file:///x"}}},
		30: {"capabilities": map[string]any{}, "clientInfo": map[string]any{"version": 1}},
		31: {"capabilities": map[string]any{}, "locale": 5},
		32: {"capabilities": map[string]any{}, "workDoneToken": 1.5},
		33: {"capabilities": map[string]any{"textDocument": 5}},
		34: {"capabilities": map[string]any{}, "rootUri": "not a uri"},
		// Cap-depth (v3.29.4): known capability
		// subfields carry their declared shapes.
		38: {"capabilities": map[string]any{"textDocument": map[string]any{"hover": 5}}},
		39: {"capabilities": map[string]any{"workspace": map[string]any{"applyEdit": "yes"}}},
		40: {"capabilities": map[string]any{"general": map[string]any{"positionEncodings": []any{5}}}},
		41: {"capabilities": map[string]any{"window": map[string]any{"showMessage": true}}},
		// Notebook cap (v3.29.5): the notebookDocument
		// group and its synchronization subfield carry
		// their declared shapes like every other group.
		43: {"capabilities": map[string]any{"notebookDocument": 5}},
		44: {"capabilities": map[string]any{"notebookDocument": map[string]any{"synchronization": true}}},
		// Depth-2 (v1.3.1): known subfields of known
		// capability objects carry their shapes too.
		45: {"capabilities": map[string]any{"notebookDocument": map[string]any{"synchronization": map[string]any{"dynamicRegistration": "yes"}}}},
		46: {"capabilities": map[string]any{"notebookDocument": map[string]any{"synchronization": map[string]any{"executionSummarySupport": 1}}}},
		47: {"capabilities": map[string]any{"textDocument": map[string]any{"synchronization": map[string]any{"willSave": "yes"}}}},
		48: {"capabilities": map[string]any{"general": map[string]any{"markdown": map[string]any{"parser": 5}}}},
	} {
		strict = append(strict, lspFrame(t, lspRequest(id, "initialize", params))...)
	}
	// A fractional id and a missing jsonrpc field are
	// invalid requests; invalid UTF-8 is a parse error
	// and is never echoed back as U+FFFD.
	strict = append(strict, lspFrameRaw(
		`{"jsonrpc":"2.0","id":35.5,"method":"initialize","params":{"capabilities":{}}}`)...)
	strict = append(strict, lspFrameRaw(
		`{"id":36,"method":"initialize","params":{"capabilities":{}}}`)...)
	badUTF8 := []byte("{\"jsonrpc\":\"2.0\",\"id\":37,\"method\":\"init\xffialize\"}")
	strict = append(strict, []byte(fmt.Sprintf("Content-Length: %d\r\n\r\n", len(badUTF8)))...)
	strict = append(strict, badUTF8...)
	// Nesting past the JSON scan depth cap is a parse
	// error, never a stack grown without limit, and
	// the server keeps serving afterwards.
	deep := `{"jsonrpc":"2.0","id":42,"method":"initialize","params":` +
		strings.Repeat("[", 600) + strings.Repeat("]", 600) + `}`
	strict = append(strict, lspFrameRaw(deep)...)
	strict = append(strict, lspInit(t)...)
	strict = append(strict, lspFrame(t, lspRequest(25, "shutdown", nil))...)
	strict = append(strict, lspFrame(t, lspNotify("exit", nil))...)
	code, msgs = runLSPBytes(t, strict, diagnose)
	if code != 0 {
		t.Fatalf("strict initialize exit code %d, want 0", code)
	}
	for _, id := range []float64{21, 22, 23, 24, 26, 27, 28, 29, 30, 31, 32, 33, 34, 38, 39, 40, 41, 43, 44, 45, 46, 47, 48} {
		if got := lspErrorCode(t, lspByID(msgs, id)); got != lspErrInvalidParams {
			t.Fatalf("initialize id %v code %v, want %d", id, got, lspErrInvalidParams)
		}
	}
	if got := lspErrorCode(t, lspByID(msgs, 36)); got != lspErrInvalidRequest {
		t.Fatalf("missing jsonrpc code %v, want %d", got, lspErrInvalidRequest)
	}
	for _, m := range msgs {
		if errObj, ok := m["error"].(map[string]any); ok {
			if msg, _ := errObj["message"].(string); strings.ContainsRune(msg, '\uFFFD') {
				t.Fatalf("invalid UTF-8 echoed back: %q", msg)
			}
		}
	}
	if m := lspByID(msgs, 1); m == nil || m["result"] == nil {
		t.Fatalf("corrected initialize after rejections failed: %v", msgs)
	}

	// Broken pipe: a writer that always fails ends the
	// server with code 1, promptly, instead of serving
	// a dead peer (cmdLSP also ignores SIGPIPE so the
	// real stdout path returns EPIPE the same way).
	if code := runLSP(bytes.NewReader(lspInit(t)), errWriter{}, diagnose); code != 1 {
		t.Fatalf("broken pipe exit code %d, want 1", code)
	}

	// Fatal framing: one error, exit 1, no hang.
	for name, raw := range map[string]string{
		"bad length":     "Content-Length: nope\r\n\r\n{}",
		"missing length": "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\n\r\n{}",
		"huge length":    fmt.Sprintf("Content-Length: %d\r\n\r\n", lspMaxDiscardBytes+1),
		"truncated body": "Content-Length: 10\r\n\r\n{}",
	} {
		code, msgs := runLSPBytes(t, []byte(raw), diagnose)
		if code != 1 || len(msgs) != 1 {
			t.Fatalf("%s: code %d msgs %v, want 1/one error", name, code, msgs)
		}
		_ = lspErrorCode(t, msgs[0])
	}
}

// TestLSPBoundsAndDocumentRules — document bounds and
// sync rules with a counting fake diagnose: non-file
// URI ignored, oversize document gets a limit
// diagnostic and no hover, the open-document cap,
// ranged (incremental) changes dropped without
// corrupting the buffer, import diagnostics published
// under the import URI and cleared when fixed, invalid
// hover params, and the completion cap.
func TestLSPBoundsAndDocumentRules(t *testing.T) {
	calls := 0
	diagnose := func(path, text string) []diagnostic {
		calls++
		if strings.Contains(text, "IMPORT_ERROR") {
			return []diagnostic{{
				File: filepath.Join(filepath.Dir(path), "lib.grass"),
				Line: 1, Column: 4, Severity: "error", Message: "in the import",
			}}
		}
		return nil
	}

	var input []byte
	input = append(input, lspInit(t)...)
	openDoc := func(uri, text string) {
		input = append(input, lspFrame(t, lspNotify("textDocument/didOpen", map[string]any{
			"textDocument": map[string]any{"uri": uri, "languageId": "grass", "version": 1, "text": text},
		}))...)
	}
	hover := func(id int, uri string, line, char int) {
		input = append(input, lspFrame(t, lspRequest(id, "textDocument/hover", map[string]any{
			"textDocument": map[string]any{"uri": uri},
			"position":     map[string]any{"line": line, "character": char},
		}))...)
	}

	// Non-file URI: ignored entirely.
	openDoc("untitled:Untitled-1", "fn main() { print(nope) }\n")
	// Oversize document: limit diagnostic, not held.
	bigURI := "file:///tmp/lsp-bounds/big.grass"
	openDoc(bigURI, strings.Repeat("x", lspMaxDocumentBytes+1))
	hover(20, bigURI, 0, 0)
	// Import diagnostic grouping + clear.
	mainURI := "file:///tmp/lsp-bounds/main.grass"
	openDoc(mainURI, "IMPORT_ERROR\nfn main() { print(1) }\n")
	input = append(input, lspFrame(t, lspNotify("textDocument/didChange", map[string]any{
		"textDocument":   map[string]any{"uri": mainURI, "version": 2},
		"contentChanges": []any{map[string]any{"text": "fn main() { print(1) }\n"}},
	}))...)
	// Ranged change is dropped: buffer and diagnose
	// count unchanged, hover still sees print.
	input = append(input, lspFrame(t, lspNotify("textDocument/didChange", map[string]any{
		"textDocument": map[string]any{"uri": mainURI, "version": 3},
		"contentChanges": []any{map[string]any{
			"range": map[string]any{
				"start": map[string]any{"line": 0, "character": 0},
				"end":   map[string]any{"line": 0, "character": 2},
			},
			"text": "xx",
		}},
	}))...)
	hover(21, mainURI, 0, 13)
	// Invalid hover params.
	input = append(input, lspFrame(t, lspRequest(22, "textDocument/hover", map[string]any{
		"textDocument": map[string]any{"uri": mainURI},
		"position":     map[string]any{"line": -1, "character": 0},
	}))...)
	// Fill to the open-document cap (main is 1), then
	// one more is refused with a limit diagnostic.
	for i := 0; i < lspMaxOpenDocuments-1; i++ {
		openDoc(fmt.Sprintf("file:///tmp/lsp-bounds/d%d.grass", i), "fn main() { print(1) }\n")
	}
	extraURI := "file:///tmp/lsp-bounds/extra.grass"
	openDoc(extraURI, "fn main() { print(1) }\n")
	hover(23, extraURI, 0, 13)
	// Completion cap: a fresh server would be needed to
	// open another doc, so reuse main via didChange to
	// a symbol-heavy buffer, then complete with no
	// prefix.
	var many strings.Builder
	for i := 0; i < 200; i++ {
		fmt.Fprintf(&many, "fn f%d() => %d\n", i, i)
	}
	many.WriteString("fn main() { print(1) }\n")
	input = append(input, lspFrame(t, lspNotify("textDocument/didChange", map[string]any{
		"textDocument":   map[string]any{"uri": mainURI, "version": 4},
		"contentChanges": []any{map[string]any{"text": many.String()}},
	}))...)
	input = append(input, lspFrame(t, lspRequest(24, "textDocument/completion", map[string]any{
		"textDocument": map[string]any{"uri": mainURI},
		"position":     map[string]any{"line": 200, "character": 0},
	}))...)
	input = append(input, lspFrame(t, lspRequest(25, "shutdown", nil))...)
	input = append(input, lspFrame(t, lspNotify("exit", nil))...)

	code, msgs := runLSPBytes(t, input, diagnose)
	if code != 0 {
		t.Fatalf("exit code %d, want 0", code)
	}
	pubs := lspPublishes(msgs)
	// No publish for the untitled buffer, ever.
	for _, p := range pubs {
		if strings.HasPrefix(p["uri"].(string), "untitled:") {
			t.Fatalf("non-file URI was served: %v", p)
		}
	}
	// First publish: oversize limit diagnostic.
	first := pubs[0]
	if first["uri"] != bigURI || len(first["diagnostics"].([]any)) != 1 ||
		!strings.Contains(first["diagnostics"].([]any)[0].(map[string]any)["message"].(string), "too large") {
		t.Fatalf("oversize publish wrong: %v", first)
	}
	if got := lspByID(msgs, 20); got == nil || got["result"] != nil {
		t.Fatalf("hover on oversize doc = %v, want null result", got)
	}
	// Import grouping: main (empty) + lib (1 diag),
	// then main (empty) + lib cleared (empty).
	libURI := "file:///tmp/lsp-bounds/lib.grass"
	var libPubs []map[string]any
	for _, p := range pubs {
		if p["uri"] == libURI {
			libPubs = append(libPubs, p)
		}
	}
	if len(libPubs) != 2 || len(libPubs[0]["diagnostics"].([]any)) != 1 ||
		len(libPubs[1]["diagnostics"].([]any)) != 0 {
		t.Fatalf("import publish/clear wrong: %v", libPubs)
	}
	// Ranged change dropped: hover still finds print.
	hoverPrint := lspByID(msgs, 21)
	if hoverPrint == nil || hoverPrint["result"] == nil ||
		!strings.Contains(hoverPrint["result"].(map[string]any)["contents"].(map[string]any)["value"].(string), "print(x)") {
		t.Fatalf("hover after ranged change wrong: %v", hoverPrint)
	}
	if got := lspErrorCode(t, lspByID(msgs, 22)); got != lspErrInvalidParams {
		t.Fatalf("invalid hover params code %v, want %d", got, lspErrInvalidParams)
	}
	// Cap: extra doc refused with a limit diagnostic,
	// hover null.
	var extraPubs []map[string]any
	for _, p := range pubs {
		if p["uri"] == extraURI {
			extraPubs = append(extraPubs, p)
		}
	}
	if len(extraPubs) != 1 || len(extraPubs[0]["diagnostics"].([]any)) != 1 ||
		!strings.Contains(extraPubs[0]["diagnostics"].([]any)[0].(map[string]any)["message"].(string), "too many open documents") {
		t.Fatalf("open-cap publish wrong: %v", extraPubs)
	}
	if got := lspByID(msgs, 23); got == nil || got["result"] != nil {
		t.Fatalf("hover on refused doc = %v, want null result", got)
	}
	// Completion capped, sorted, isIncomplete.
	comp := lspByID(msgs, 24)["result"].(map[string]any)
	items := comp["items"].([]any)
	if len(items) != lspMaxCompletionItems || comp["isIncomplete"] != true {
		t.Fatalf("completion cap wrong: %d items incomplete %v", len(items), comp["isIncomplete"])
	}
	labels := make([]string, 0, len(items))
	for _, it := range items {
		labels = append(labels, it.(map[string]any)["label"].(string))
	}
	if !sort.IsSorted(sort.StringSlice(labels)) {
		t.Fatalf("capped completion not sorted: %v", labels)
	}
	// Diagnose ran only for held documents: main open +
	// fix + symbol change, and the 31 filler opens.
	// Not for untitled, oversize, ranged change, extra.
	if want := 3 + (lspMaxOpenDocuments - 1); calls != want {
		t.Fatalf("diagnose calls %d, want %d", calls, want)
	}
}

// TestLSPUTF16Positions — grassc columns are Unicode
// scalar columns; LSP positions are UTF-16 units. An
// astral character before the target shifts UTF-16 by
// one extra unit, in both directions (diagnostic range
// out, hover position in), and a position inside a
// surrogate pair clamps to that scalar.
func TestLSPUTF16Positions(t *testing.T) {
	// Direct conversion checks.
	if got, _ := runeIndexFromUTF16("🌱x", 1); got != 0 {
		t.Fatalf("inside surrogate pair: index %d, want 0 (clamp)", got)
	}
	if got, _ := runeIndexFromUTF16("🌱x", 2); got != 1 {
		t.Fatalf("after astral: index %d, want 1", got)
	}
	if got := utf16FromRuneIndex("🌱x", 1); got != 2 {
		t.Fatalf("scalar 1 to UTF-16: %d, want 2", got)
	}

	diagnose := func(path, text string) []diagnostic {
		// The Rust-pinned shape: nope at scalar column
		// 25 of `fn main() { print("🌱" + nope) }`.
		return []diagnostic{{File: path, Line: 1, Column: 25,
			Severity: "error", Message: "variable 'nope' is not declared"}}
	}
	uri := "file:///tmp/lsp-utf16/main.grass"
	var input []byte
	input = append(input, lspInit(t)...)
	input = append(input, lspFrame(t, lspNotify("textDocument/didOpen", map[string]any{
		"textDocument": map[string]any{
			"uri": uri, "languageId": "grass", "version": 1,
			"text": "fn main() { print(\"🌱\" + nope) }\n",
		},
	}))...)
	// Hover len in `fn main() { s := "🌱"; print(len(s)) }`:
	// len spans scalar columns 29-31 (1-based), i.e.
	// UTF-16 characters 29-32 (0-based, +1 for the
	// astral sprout before it).
	input = append(input, lspFrame(t, lspNotify("textDocument/didChange", map[string]any{
		"textDocument":   map[string]any{"uri": uri, "version": 2},
		"contentChanges": []any{map[string]any{"text": "fn main() { s := \"🌱\"; print(len(s)) }\n"}},
	}))...)
	input = append(input, lspFrame(t, lspRequest(30, "textDocument/hover", map[string]any{
		"textDocument": map[string]any{"uri": uri},
		"position":     map[string]any{"line": 0, "character": 30},
	}))...)
	input = append(input, lspFrame(t, lspRequest(31, "shutdown", nil))...)
	input = append(input, lspFrame(t, lspNotify("exit", nil))...)

	code, msgs := runLSPBytes(t, input, diagnose)
	if code != 0 {
		t.Fatalf("exit code %d, want 0", code)
	}
	pubs := lspPublishes(msgs)
	diags := pubs[0]["diagnostics"].([]any)
	rng := diags[0].(map[string]any)["range"].(map[string]any)
	start := rng["start"].(map[string]any)["character"]
	end := rng["end"].(map[string]any)["character"]
	// Scalar column 25 = scalar index 24; 24 scalars
	// before it include one astral, so UTF-16 start is
	// 25, end 26.
	if start != float64(25) || end != float64(26) {
		t.Fatalf("diagnostic UTF-16 range %v-%v, want 25-26", start, end)
	}
	hover := lspByID(msgs, 30)["result"].(map[string]any)
	if !strings.Contains(hover["contents"].(map[string]any)["value"].(string), "len(x)") {
		t.Fatalf("hover after astral wrong: %v", hover)
	}
	hrng := hover["range"].(map[string]any)
	if hrng["start"].(map[string]any)["character"] != float64(29) ||
		hrng["end"].(map[string]any)["character"] != float64(32) {
		t.Fatalf("hover UTF-16 range wrong: %v, want 29-32", hrng)
	}
}

// TestLSPKeywordTableCoversLexer — the hover/completion
// keyword table must equal the lexer keyword set
// exactly, both ways (the editor-highlighting gate,
// applied to the LSP table).
func TestLSPKeywordTableCoversLexer(t *testing.T) {
	lexer, err := os.ReadFile("../../compiler/src/lexer.rs")
	if err != nil {
		t.Fatalf("read lexer: %v", err)
	}
	re := regexp.MustCompile(`"([a-zA-Z0-9_]+)" => TokenKind::`)
	matches := re.FindAllStringSubmatch(string(lexer), -1)
	if len(matches) < 70 {
		t.Fatalf("only %d lexer keywords found; regex stale?", len(matches))
	}
	lexerWords := map[string]bool{}
	for _, m := range matches {
		lexerWords[m[1]] = true
	}
	for word := range lexerWords {
		kw, ok := lspKeywords[word]
		if !ok {
			t.Errorf("lspKeywords missing lexer keyword %q", word)
		} else if kw.detail == "" || kw.doc == "" {
			t.Errorf("lspKeywords[%q] has empty detail/doc", word)
		}
	}
	for word := range lspKeywords {
		if !lexerWords[word] {
			t.Errorf("lspKeywords has stale keyword %q (not in lexer.rs)", word)
		}
	}
	if len(lspKeywords) != len(lexerWords) {
		t.Errorf("lspKeywords %d entries, lexer %d keywords", len(lspKeywords), len(lexerWords))
	}
}

// TestLSPModuleAliasSymbol (v3.24): an `import ... as lib`
// alias is a declared symbol for hover/completion, `as`
// used as an ordinary variable is not mistaken for one,
// and the import keyword doc names the namespace form.
// The keyword count does not move: `as` is contextual.
func TestLSPModuleAliasSymbol(t *testing.T) {
	symbols := declaredSymbols("import \"lib.grass\" as lib\n" +
		"fn main() {\n    print(lib.double(21))\n}\n")
	sym, ok := symbols["lib"]
	if !ok || sym.kind != "module alias" || sym.line != 1 ||
		!strings.Contains(sym.detail, "lib.fn(...)") {
		t.Fatalf("alias symbol: %+v ok=%v", sym, ok)
	}
	symbols = declaredSymbols("fn main() {\n    as := 1\n    print(as)\n}\n")
	if sym, ok := symbols["as"]; ok && sym.kind == "module alias" {
		t.Fatalf("variable named as became an alias symbol: %+v", sym)
	}
	if !strings.Contains(lspKeywords["import"].detail, "as lib") {
		t.Fatalf("import detail missing namespace form: %q", lspKeywords["import"].detail)
	}
	if _, isKeyword := lspKeywords["as"]; isKeyword {
		t.Fatal("as must stay contextual, not a keyword")
	}
}
