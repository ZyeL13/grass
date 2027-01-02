// LSP-lite (v3.17): `grass lsp` speaks a minimal but
// real Language Server Protocol over stdio —
// Content-Length framed JSON-RPC, initialize/shutdown/
// exit, full-sync open/change/close, publishDiagnostics,
// hover and completion. Nothing else is advertised, and
// unknown requests get MethodNotFound, never a guess.
//
// The split is the house rule: Go is the shell, Rust is
// the brain. Diagnostics come from `grassc diagnose`
// (lex/parse/import-merge/typecheck of the unsaved
// buffer, imports resolved relative to the document
// path, JSON diagnostics out) — there is no Go parser
// deciding what is an error. The only language-shaped
// knowledge here is the keyword/builtin table below
// (gated against compiler/src/lexer.rs by test, both
// ways, like the editor highlighting lists) and a
// bounded declaration scan for hover/completion symbols
// in the open document. Neither can produce or suppress
// a diagnostic.
//
// Safety bounds, stated: the server never executes a
// Grass program, never touches the network, and never
// writes a user file (no temp file either: the buffer
// goes to grassc on stdin). It reads imported files
// only through grassc's own bounded loader, plus a
// bounded read of an imported file's text to convert a
// diagnostic column for display. Messages, documents,
// open-document count, diagnostics, symbols and
// completions are all capped (constants below);
// malformed framing or JSON is a clean JSON-RPC error,
// never a panic and never an unbounded allocation.
//
// Positions are UTF-16 code units (the LSP default,
// advertised as positionEncoding). grassc columns are
// 1-based Unicode scalar (char) columns — verified in
// the lexer, which advances one char at a time, and
// pinned by a Rust test — so every range crossing the
// boundary is converted through the actual line text.
package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

// LSP-lite bounds. A phone editor buffer is small; the
// caps exist so a hostile or broken client cannot make
// the server allocate or spawn without limit.
const (
	// One framed JSON-RPC message body.
	lspMaxMessageBytes = 4 * 1024 * 1024
	// An oversize body up to this size is discarded in
	// bounded chunks so the stream resynchronises and
	// the server keeps serving; past it the server
	// answers with an error and exits rather than
	// reading an unbounded stream on trust.
	lspMaxDiscardBytes = 64 * 1024 * 1024
	// Header block (all header lines together).
	lspMaxHeaderBytes = 8 * 1024
	// One open document's text.
	lspMaxDocumentBytes = 1 * 1024 * 1024
	// Simultaneously open documents.
	lspMaxOpenDocuments = 32
	// Diagnostics published per diagnose round.
	lspMaxDiagnostics = 100
	// Declared symbols collected per document.
	lspMaxSymbols = 512
	// Completion items per response.
	lspMaxCompletionItems = 128
	// One grassc diagnose run. Typechecking a 1 MiB
	// buffer is normally far under this; the deadline
	// exists so a pathological buffer cannot wedge the
	// server (the child is killed, a diagnostic says so).
	lspDiagnoseTimeout = 15 * time.Second
	// grassc diagnose stdout/stderr capture caps.
	lspMaxDiagnoseOutput = 1 * 1024 * 1024
	// Imported-file text read for column conversion.
	lspMaxImportTextBytes = 2 * 1024 * 1024
	// Diagnostic message length published (runes).
	lspMaxDiagnosticRunes = 2000
)

// JSON-RPC / LSP error codes used here.
const (
	lspErrParse          = -32700
	lspErrInvalidRequest = -32600
	lspErrMethodNotFound = -32601
	lspErrInvalidParams  = -32602
	lspErrNotInitialized = -32002
)

// cmdLSP is `grass lsp`: stdio only, no arguments. Any
// argument (including style flags) is a usage error on
// stderr — stdout is the protocol channel and must
// carry nothing but framed messages.
func cmdLSP(args []string) int {
	// Ignore SIGPIPE before even the usage write: a
	// closed stderr pipe must yield exit 2, not death
	// by signal (audit LOW).
	ignoreBrokenPipe()
	if len(args) != 0 {
		fmt.Fprint(os.Stderr, "usage: grass lsp  (Language Server Protocol over stdio; no arguments)\n")
		return 2
	}
	return runLSP(os.Stdin, os.Stdout, diagnoseWithGrassc)
}

// diagnoseFunc returns grassc diagnostics for one
// document buffer. Injected so protocol tests can run
// in-process; production is diagnoseWithGrassc.
type diagnoseFunc func(path, text string) []diagnostic

// diagnoseWithGrassc runs `grassc diagnose <path>` with
// the buffer on stdin. The document path names the
// buffer (imports resolve relative to it); the file on
// disk is never read for the entry and never written.
// Output capture is capped; a timeout or an unparseable
// answer becomes one plain diagnostic, never a hang or
// a silent clean bill.
func diagnoseWithGrassc(path, text string) []diagnostic {
	grassc, err := findGrassc()
	if err != nil {
		return []diagnostic{{File: path, Message: err.Error()}}
	}
	ctx, cancel := context.WithTimeout(context.Background(), lspDiagnoseTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, grassc, "diagnose", path)
	setProcessGroupKill(cmd)
	cmd.Stdin = strings.NewReader(text)
	var stdout, stderr strings.Builder
	cmd.Stdout = &limitedWriter{w: &stdout, left: lspMaxDiagnoseOutput}
	cmd.Stderr = &limitedWriter{w: &stderr, left: 64 * 1024}
	runErr := runGroupCommand(cmd)
	if ctx.Err() == context.DeadlineExceeded {
		return []diagnostic{{File: path, Message: fmt.Sprintf(
			"diagnostics timed out after %s (grassc diagnose killed); the buffer may be pathological — grass check on the saved file gives the same front-end answer without the LSP deadline",
			lspDiagnoseTimeout)}}
	}
	var doc diagnosticsDoc
	if jerr := json.Unmarshal([]byte(stdout.String()), &doc); jerr == nil {
		if doc.Diagnostics == nil {
			return []diagnostic{}
		}
		return doc.Diagnostics
	}
	msg := strings.TrimSpace(stderr.String())
	if msg == "" {
		msg = strings.TrimSpace(stdout.String())
	}
	if msg == "" {
		msg = fmt.Sprintf("grassc diagnose failed with no message (exit: %v)", runErr)
	}
	if r := []rune(msg); len(r) > lspMaxDiagnosticRunes {
		msg = string(r[:lspMaxDiagnosticRunes])
	}
	return []diagnostic{{File: path, Message: msg}}
}

type lspDocument struct {
	uri     string
	path    string
	version *int
	text    string
	// Import URIs diagnostics were last published for,
	// so a later round (or close) can clear the ones
	// that no longer have diagnostics.
	publishedImports map[string]bool
}

type lspServer struct {
	in          *bufio.Reader
	out         *bufio.Writer
	diagnose    diagnoseFunc
	docs        map[string]*lspDocument
	initialized bool
	shutdown    bool
	// First stdout write failure (broken pipe: the
	// client is gone). Once set, sends are no-ops and
	// runLSP exits 1 instead of serving a dead peer or
	// dying by SIGPIPE.
	writeErr error
}

// runLSP serves until exit/EOF and returns the process
// exit code: 0 only when shutdown was received before
// exit (or a clean EOF after shutdown), 1 otherwise —
// the LSP lifecycle rule, so an editor can tell a clean
// stop from a crash.
func runLSP(in io.Reader, out io.Writer, diagnose diagnoseFunc) int {
	s := &lspServer{
		in:       bufio.NewReader(in),
		out:      bufio.NewWriter(out),
		diagnose: diagnose,
		docs:     map[string]*lspDocument{},
	}
	for {
		body, readErr := s.readMessage()
		if readErr != nil {
			if readErr.eof {
				if s.shutdown && s.writeErr == nil {
					return 0
				}
				return 1
			}
			s.sendError(nil, readErr.code, readErr.message)
			if readErr.fatal || s.writeErr != nil {
				return 1
			}
			continue
		}
		if code, done := s.handle(body); done {
			return code
		}
		if s.writeErr != nil {
			return 1
		}
	}
}

type lspReadError struct {
	code    int
	message string
	fatal   bool // stream cannot be resynchronised; exit after answering
	eof     bool // clean EOF at a message boundary
}

// readMessage reads one Content-Length framed body.
// Header bytes are read one at a time under a hard cap
// (a header with no terminator cannot allocate without
// bound); the body is allocated only after its length
// passes the message cap.
func (s *lspServer) readMessage() ([]byte, *lspReadError) {
	var header []byte
	for {
		b, err := s.in.ReadByte()
		if err != nil {
			if len(header) == 0 {
				return nil, &lspReadError{eof: true}
			}
			return nil, &lspReadError{code: lspErrParse, fatal: true,
				message: "truncated LSP header (EOF before the blank line)"}
		}
		header = append(header, b)
		if len(header) > lspMaxHeaderBytes {
			return nil, &lspReadError{code: lspErrInvalidRequest, fatal: true,
				message: fmt.Sprintf("LSP header too large (limit %d bytes)", lspMaxHeaderBytes)}
		}
		if strings.HasSuffix(string(header), "\r\n\r\n") ||
			strings.HasSuffix(string(header), "\n\n") {
			break
		}
	}
	if !utf8.Valid(header) {
		return nil, &lspReadError{code: lspErrParse, fatal: true,
			message: "LSP header is not valid UTF-8"}
	}
	length := -1
	for _, line := range strings.Split(string(header), "\n") {
		line = strings.TrimRight(line, "\r")
		if line == "" {
			continue
		}
		name, value, ok := strings.Cut(line, ":")
		if !ok {
			return nil, &lspReadError{code: lspErrParse, fatal: true,
				message: "malformed LSP header line (want Name: value)"}
		}
		if strings.EqualFold(strings.TrimSpace(name), "Content-Length") {
			if length >= 0 {
				return nil, &lspReadError{code: lspErrInvalidRequest, fatal: true,
					message: "duplicate Content-Length header"}
			}
			value = strings.TrimSpace(value)
			n, err := parseContentLength(value)
			if err != nil {
				return nil, &lspReadError{code: lspErrInvalidRequest, fatal: true,
					message: "malformed Content-Length header: " + strconv.Quote(value)}
			}
			length = n
		}
		// Other headers (Content-Type) are accepted and
		// ignored, per the base protocol.
	}
	if length < 0 {
		return nil, &lspReadError{code: lspErrInvalidRequest, fatal: true,
			message: "missing Content-Length header"}
	}
	if length > lspMaxMessageBytes {
		if length > lspMaxDiscardBytes {
			return nil, &lspReadError{code: lspErrInvalidRequest, fatal: true,
				message: fmt.Sprintf("LSP message too large: %d bytes (limit %d bytes); closing rather than discarding an unbounded stream", length, lspMaxMessageBytes)}
		}
		// Discard in bounded chunks (io.Copy's buffer),
		// answer, and keep serving: one oversize message
		// from a confused client is not a reason to die.
		if _, err := io.CopyN(io.Discard, s.in, int64(length)); err != nil {
			return nil, &lspReadError{code: lspErrParse, fatal: true,
				message: "truncated oversize LSP message (EOF while discarding)"}
		}
		return nil, &lspReadError{code: lspErrInvalidRequest,
			message: fmt.Sprintf("LSP message too large: %d bytes (limit %d bytes)", length, lspMaxMessageBytes)}
	}
	body := make([]byte, length)
	if _, err := io.ReadFull(s.in, body); err != nil {
		return nil, &lspReadError{code: lspErrParse, fatal: true,
			message: "truncated LSP message body (EOF before Content-Length bytes)"}
	}
	return body, nil
}

// parseContentLength accepts canonical decimal only:
// digits, no sign, no spaces, no overflow games. The
// digit-count check runs before any arithmetic, the
// same shape as test.sh's env bounds.
func parseContentLength(value string) (int, error) {
	if value == "" {
		return 0, fmt.Errorf("not a length")
	}
	for _, c := range value {
		if c < '0' || c > '9' {
			return 0, fmt.Errorf("not a length")
		}
	}
	if len(value) > 10 {
		// All digits, absurd magnitude: too large, not
		// malformed — the caller's fatal branch names
		// the limit.
		return lspMaxDiscardBytes + 1, nil
	}
	n, err := strconv.ParseInt(value, 10, 64)
	if err != nil || n > lspMaxDiscardBytes {
		// Still report the declared size class honestly:
		// anything past the discard cap is "too large",
		// handled by the caller's fatal branch. Return a
		// value past that cap instead of an error so the
		// message names the limit, not the syntax.
		if err == nil {
			return int(n), nil
		}
		return lspMaxDiscardBytes + 1, nil
	}
	return int(n), nil
}

// send frames one JSON value. The first write failure
// is recorded (the peer is gone: broken pipe) and
// later sends are no-ops; runLSP then exits 1 cleanly
// rather than dying by SIGPIPE or serving a dead peer.
func (s *lspServer) send(v any) {
	if s.writeErr != nil {
		return
	}
	body, err := json.Marshal(v)
	if err != nil {
		return
	}
	if _, err := fmt.Fprintf(s.out, "Content-Length: %d\r\n\r\n", len(body)); err != nil {
		s.writeErr = err
		return
	}
	if _, err := s.out.Write(body); err != nil {
		s.writeErr = err
		return
	}
	if err := s.out.Flush(); err != nil {
		s.writeErr = err
	}
}

func (s *lspServer) sendResult(id json.RawMessage, result any) {
	if id == nil {
		id = json.RawMessage("null")
	}
	raw, err := json.Marshal(result)
	if err != nil {
		raw = json.RawMessage("null")
	}
	s.send(map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"result":  json.RawMessage(raw),
	})
}

func (s *lspServer) sendError(id json.RawMessage, code int, message string) {
	if id == nil {
		id = json.RawMessage("null")
	}
	s.send(map[string]any{
		"jsonrpc": "2.0",
		"id":      id,
		"error":   map[string]any{"code": code, "message": message},
	})
}

func (s *lspServer) sendNotification(method string, params any) {
	s.send(map[string]any{
		"jsonrpc": "2.0",
		"method":  method,
		"params":  params,
	})
}

// handle dispatches one message body. done=true ends
// the server with the returned exit code (exit
// notification). Every malformed shape is answered or
// dropped per JSON-RPC, never a panic.
func (s *lspServer) handle(body []byte) (int, bool) {
	// Invalid UTF-8 is a parse error, never silently
	// replaced and echoed back in a method/id/uri
	// (audit LOW): Go's json decoder would substitute
	// U+FFFD and the server would answer about a
	// string the client never sent.
	if !utf8.Valid(body) {
		s.sendError(nil, lspErrParse, "parse error: body is not valid UTF-8")
		return 0, false
	}
	// Duplicate keys are a parse error, never last-wins
	// (v3.25.1): two "method"/"id" keys must not be read
	// as whichever came second.
	if err := checkDuplicateJSONKeys(body); err != nil {
		s.sendError(nil, lspErrParse, "parse error: body is not valid JSON")
		return 0, false
	}
	var value any
	if err := json.Unmarshal(body, &value); err != nil {
		s.sendError(nil, lspErrParse, "parse error: body is not valid JSON")
		return 0, false
	}
	obj, ok := value.(map[string]any)
	if !ok {
		s.sendError(nil, lspErrInvalidRequest,
			"invalid request: a JSON-RPC message is an object (batch arrays are not supported)")
		return 0, false
	}
	var raw map[string]json.RawMessage
	if err := json.Unmarshal(body, &raw); err != nil {
		s.sendError(nil, lspErrParse, "parse error: body is not valid JSON")
		return 0, false
	}
	id, hasID, idOK := raw["id"], false, true
	if rawID, present := raw["id"]; present {
		hasID = true
		id = rawID
		idOK = validLSPID(rawID)
	}
	if !idOK {
		s.sendError(nil, lspErrInvalidRequest,
			"invalid request: id must be a string, integer or null")
		return 0, false
	}
	if v, present := obj["jsonrpc"]; !present || v != "2.0" {
		if hasID {
			s.sendError(id, lspErrInvalidRequest,
				`invalid request: jsonrpc must be "2.0"`)
		}
		return 0, false
	}
	method, _ := obj["method"].(string)
	if method == "" {
		// No method: a response to a request we never
		// sent (dropped), or a malformed request.
		if hasID {
			s.sendError(id, lspErrInvalidRequest,
				"invalid request: method must be a non-empty string")
		}
		return 0, false
	}
	params := raw["params"]

	// exit is honoured in every state; its code is the
	// lifecycle verdict (0 only after shutdown).
	if method == "exit" && !hasID {
		if s.shutdown {
			return 0, true
		}
		return 1, true
	}
	if !s.initialized {
		if method == "initialize" && hasID {
			s.handleInitialize(id, params)
			return 0, false
		}
		if hasID {
			s.sendError(id, lspErrNotInitialized,
				"server not initialized: send initialize first")
		}
		// Notifications before initialize are dropped.
		return 0, false
	}
	if s.shutdown {
		if hasID {
			s.sendError(id, lspErrInvalidRequest,
				"invalid request: server is shut down; send exit")
		}
		return 0, false
	}

	switch method {
	case "initialize":
		if hasID {
			s.sendError(id, lspErrInvalidRequest,
				"invalid request: initialize was already sent")
		}
	case "initialized":
		// No-op: capabilities were already returned.
	case "shutdown":
		if hasID {
			s.shutdown = true
			s.sendResult(id, nil)
		}
	case "textDocument/didOpen":
		if !hasID {
			s.didOpen(params)
		}
	case "textDocument/didChange":
		if !hasID {
			s.didChange(params)
		}
	case "textDocument/didClose":
		if !hasID {
			s.didClose(params)
		}
	case "textDocument/hover":
		if hasID {
			s.hover(id, params)
		}
	case "textDocument/completion":
		if hasID {
			s.completion(id, params)
		}
	default:
		// Unknown notifications (didSave, $/cancelRequest,
		// workspace/didChangeConfiguration, ...) are
		// dropped; unknown requests are answered.
		if hasID {
			s.sendError(id, lspErrMethodNotFound,
				"method not found: "+method+" (grass lsp is LSP-lite: diagnostics, hover, completion)")
		}
	}
	return 0, false
}

// validLSPID: string, integer or null (LSP RequestId).
func validLSPID(raw json.RawMessage) bool {
	s := strings.TrimSpace(string(raw))
	if s == "null" {
		return true
	}
	if strings.HasPrefix(s, `"`) {
		var str string
		return json.Unmarshal(raw, &str) == nil
	}
	var num json.Number
	dec := json.NewDecoder(strings.NewReader(s))
	dec.UseNumber()
	if dec.Decode(&num) != nil {
		return false
	}
	// LSP request ids are integers or strings; a
	// fractional or out-of-range number id is invalid,
	// not echoed back as a float the client cannot
	// match exactly.
	_, err := num.Int64()
	return err == nil
}

func (s *lspServer) handleInitialize(id json.RawMessage, params json.RawMessage) {
	// Strict initialize (audit LOW): params and the
	// capabilities object are required by the protocol,
	// known fields must carry their declared types, and
	// the request id must be a string or number. A
	// lenient accept here would let a broken client
	// believe it negotiated a session it never described.
	// A rejected initialize leaves the server
	// uninitialized, so a corrected one still works.
	if strings.TrimSpace(string(id)) == "null" {
		s.sendError(id, lspErrInvalidRequest,
			"invalid request: initialize id must be a string or number")
		return
	}
	var obj map[string]any
	if len(params) == 0 || json.Unmarshal(params, &obj) != nil || obj == nil {
		s.sendError(id, lspErrInvalidParams,
			"invalid params: initialize params must be an object with a capabilities object")
		return
	}
	if caps, ok := obj["capabilities"].(map[string]any); !ok || caps == nil {
		s.sendError(id, lspErrInvalidParams,
			"invalid params: initialize params.capabilities must be an object")
		return
	}
	// Known InitializeParams fields must carry their
	// declared types, in a fixed order so the error is
	// deterministic. Unknown fields are extensions and
	// pass; a known field with a wrong shape does not
	// (residual leniency, audit LOW: a fractional or
	// negative processId, a workspace folder without
	// uri/name, a mistyped clientInfo/locale/token, a
	// non-object capability group and a rootUri that is
	// not a URI were all accepted before).
	isInt := func(v any) bool {
		f, ok := v.(float64)
		return ok && f == float64(int64(f))
	}
	isURI := func(v any) bool {
		s, ok := v.(string)
		if !ok || s == "" {
			return false
		}
		u, err := url.Parse(s)
		return err == nil && u.Scheme != ""
	}
	for _, field := range []struct {
		name  string
		check func(any) bool
	}{
		{"processId", func(v any) bool {
			return v == nil || (isInt(v) && v.(float64) > 0 && v.(float64) <= 2147483647)
		}},
		{"rootUri", func(v any) bool { return v == nil || isURI(v) }},
		{"rootPath", func(v any) bool {
			_, isStr := v.(string)
			return v == nil || isStr
		}},
		{"workspaceFolders", func(v any) bool {
			if v == nil {
				return true
			}
			folders, isArr := v.([]any)
			if !isArr {
				return false
			}
			for _, folder := range folders {
				obj, isObj := folder.(map[string]any)
				if !isObj || !isURI(obj["uri"]) {
					return false
				}
				if _, isStr := obj["name"].(string); !isStr {
					return false
				}
			}
			return true
		}},
		{"clientInfo", func(v any) bool {
			obj, isObj := v.(map[string]any)
			if !isObj {
				return false
			}
			if _, isStr := obj["name"].(string); !isStr {
				return false
			}
			if version, present := obj["version"]; present {
				_, isStr := version.(string)
				return isStr
			}
			return true
		}},
		{"locale", func(v any) bool {
			_, isStr := v.(string)
			return isStr
		}},
		{"workDoneToken", func(v any) bool {
			_, isStr := v.(string)
			return isStr || isInt(v)
		}},
		{"trace", func(v any) bool {
			s, isStr := v.(string)
			return isStr && (s == "off" || s == "messages" || s == "verbose")
		}},
	} {
		if v, present := obj[field.name]; present && !field.check(v) {
			s.sendError(id, lspErrInvalidParams,
				"invalid params: initialize params."+field.name+" has the wrong type")
			return
		}
	}
	// Capability groups, when present, are objects
	// (experimental is explicitly any-shaped), and
	// their known subfields carry their declared
	// shapes one level down (audit LOW cap-depth:
	// textDocument.hover as a number was accepted
	// because only the group itself was checked).
	// Unknown subfields are extensions and pass.
	caps := obj["capabilities"].(map[string]any)
	type capField struct {
		name string
		kind byte // 'o' object, 'b' bool, 'a' string array, 's' string
		// Known subfields of an object field, checked
		// one level deeper (audit LOW notebook
		// depth-2: synchronization.dynamicRegistration
		// as a string was accepted). Unknown subfields
		// remain extensions and pass at every level.
		children []capField
	}
	dynamic := []capField{{"dynamicRegistration", 'b', nil}}
	capGroups := []struct {
		group  string
		fields []capField
	}{
		{"workspace", []capField{
			{"applyEdit", 'b', nil}, {"workspaceEdit", 'o', []capField{{"documentChanges", 'b', nil}, {"resourceOperations", 'a', nil}, {"failureHandling", 's', nil}, {"normalizesLineEndings", 'b', nil}, {"changeAnnotationSupport", 'o', nil}}},
			{"didChangeConfiguration", 'o', dynamic}, {"didChangeWatchedFiles", 'o', []capField{{"dynamicRegistration", 'b', nil}, {"relativePatternSupport", 'b', nil}}},
			{"symbol", 'o', nil}, {"executeCommand", 'o', nil},
			{"workspaceFolders", 'b', nil}, {"configuration", 'b', nil},
			{"semanticTokens", 'o', nil}, {"codeLens", 'o', nil},
			{"fileOperations", 'o', nil}, {"inlineValue", 'o', nil},
			{"inlayHint", 'o', nil}, {"diagnostics", 'o', nil},
			{"textDocumentContent", 'o', nil},
		}},
		{"textDocument", []capField{
			{"synchronization", 'o', []capField{{"dynamicRegistration", 'b', nil}, {"willSave", 'b', nil}, {"willSaveWaitUntil", 'b', nil}, {"didSave", 'b', nil}}}, {"completion", 'o', []capField{{"dynamicRegistration", 'b', nil}, {"contextSupport", 'b', nil}, {"completionItem", 'o', nil}, {"completionItemKind", 'o', nil}}},
			{"hover", 'o', []capField{{"dynamicRegistration", 'b', nil}, {"contentFormat", 'a', nil}}}, {"signatureHelp", 'o', nil},
			{"references", 'o', nil}, {"documentHighlight", 'o', nil},
			{"documentSymbol", 'o', nil}, {"formatting", 'o', nil},
			{"rangeFormatting", 'o', nil}, {"onTypeFormatting", 'o', nil},
			{"declaration", 'o', nil}, {"definition", 'o', nil},
			{"typeDefinition", 'o', nil}, {"implementation", 'o', nil},
			{"codeAction", 'o', nil}, {"codeLens", 'o', nil},
			{"documentLink", 'o', nil}, {"colorProvider", 'o', nil},
			{"rename", 'o', []capField{{"dynamicRegistration", 'b', nil}, {"prepareSupport", 'b', nil}, {"honorsChangeAnnotations", 'b', nil}}}, {"publishDiagnostics", 'o', []capField{{"relatedInformation", 'b', nil}, {"versionSupport", 'b', nil}, {"tagSupport", 'o', nil}, {"codeDescriptionSupport", 'b', nil}, {"dataSupport", 'b', nil}}},
			{"foldingRange", 'o', nil}, {"selectionRange", 'o', nil},
			{"prepareCallHierarchy", 'o', nil}, {"semanticTokens", 'o', nil},
			{"linkedEditingRange", 'o', nil}, {"willSaveWaitUntil", 'o', nil},
			{"moniker", 'o', nil}, {"typeHierarchy", 'o', nil},
			{"inlineValue", 'o', nil}, {"inlayHint", 'o', nil},
			{"diagnostic", 'o', nil}, {"inlineCompletion", 'o', nil},
		}},
		// Notebook documents are a known group too
		// (audit LOW): it was absent here, so a
		// mistyped notebookDocument capability was
		// accepted as an extension.
		{"notebookDocument", []capField{
			{"synchronization", 'o', []capField{
				{"dynamicRegistration", 'b', nil},
				{"executionSummarySupport", 'b', nil},
			}},
		}},
		{"window", []capField{
			{"workDoneProgress", 'b', nil}, {"showMessage", 'o', []capField{{"messageActionItem", 'o', nil}}},
			{"showDocument", 'o', []capField{{"support", 'b', nil}}},
		}},
		{"general", []capField{
			{"staleRequestSupport", 'o', []capField{{"cancel", 'b', nil}, {"retryOnContentModified", 'a', nil}}}, {"regularExpressions", 'o', []capField{{"engine", 's', nil}, {"version", 's', nil}}},
			{"markdown", 'o', []capField{{"parser", 's', nil}, {"version", 's', nil}, {"allowedTags", 'a', nil}}}, {"positionEncodings", 'a', nil},
		}},
	}
	for _, group := range capGroups {
		v, present := caps[group.group]
		if !present {
			continue
		}
		groupObj, isObj := v.(map[string]any)
		if !isObj {
			s.sendError(id, lspErrInvalidParams,
				"invalid params: initialize params.capabilities."+group.group+" must be an object")
			return
		}
		for _, field := range group.fields {
			fv, present := groupObj[field.name]
			if !present {
				continue
			}
			ok := false
			switch field.kind {
			case 'o':
				_, ok = fv.(map[string]any)
			case 'b':
				_, ok = fv.(bool)
			case 's':
				_, ok = fv.(string)
			case 'a':
				if arr, isArr := fv.([]any); isArr {
					ok = true
					for _, item := range arr {
						if _, isStr := item.(string); !isStr {
							ok = false
						}
					}
				}
			}
			if !ok {
				s.sendError(id, lspErrInvalidParams,
					"invalid params: initialize params.capabilities."+group.group+"."+field.name+" has the wrong type")
				return
			}
			if field.kind == 'o' && len(field.children) > 0 {
				childObj := fv.(map[string]any)
				for _, child := range field.children {
					cv, present := childObj[child.name]
					if !present {
						continue
					}
					childOK := false
					switch child.kind {
					case 'o':
						_, childOK = cv.(map[string]any)
					case 'b':
						_, childOK = cv.(bool)
					case 's':
						_, childOK = cv.(string)
					case 'a':
						if arr, isArr := cv.([]any); isArr {
							childOK = true
							for _, item := range arr {
								if _, isStr := item.(string); !isStr {
									childOK = false
								}
							}
						}
					}
					if !childOK {
						s.sendError(id, lspErrInvalidParams,
							"invalid params: initialize params.capabilities."+group.group+"."+field.name+"."+child.name+" has the wrong type")
						return
					}
				}
			}
		}
	}
	s.initialized = true
	s.sendResult(id, map[string]any{
		"capabilities": map[string]any{
			"positionEncoding": "utf-16",
			"textDocumentSync": map[string]any{
				"openClose": true,
				"change":    1, // Full
			},
			"hoverProvider": true,
			"completionProvider": map[string]any{
				"resolveProvider": false,
			},
		},
		"serverInfo": map[string]any{
			"name":    "grass lsp",
			"version": version,
		},
	})
}

// ---- documents ----

type lspTextDocumentItem struct {
	URI        *string `json:"uri"`
	LanguageID *string `json:"languageId"`
	Version    *int    `json:"version"`
	Text       *string `json:"text"`
}

type lspVersionedTextDocument struct {
	URI     *string `json:"uri"`
	Version *int    `json:"version"`
}

func (s *lspServer) didOpen(params json.RawMessage) {
	var p struct {
		TextDocument *lspTextDocumentItem `json:"textDocument"`
	}
	if err := json.Unmarshal(params, &p); err != nil || p.TextDocument == nil ||
		p.TextDocument.URI == nil || p.TextDocument.Text == nil {
		return // malformed notification: dropped, no state change
	}
	uri, text := *p.TextDocument.URI, *p.TextDocument.Text
	path, ok := fileURIToPath(uri)
	if !ok {
		return // file:// only; other schemes are not ours to serve
	}
	if old, exists := s.docs[uri]; exists {
		s.clearPublished(old)
		delete(s.docs, uri)
	}
	if len(text) > lspMaxDocumentBytes {
		s.publishLimitDiagnostic(uri, fmt.Sprintf(
			"document too large for grass lsp: %d bytes (limit %d bytes); diagnostics, hover and completion are unavailable for it — grass check on the saved file has no such limit",
			len(text), lspMaxDocumentBytes))
		return
	}
	if len(s.docs) >= lspMaxOpenDocuments {
		s.publishLimitDiagnostic(uri, fmt.Sprintf(
			"too many open documents for grass lsp (limit %d); close one to get diagnostics, hover and completion for this file",
			lspMaxOpenDocuments))
		return
	}
	doc := &lspDocument{
		uri: uri, path: path, version: p.TextDocument.Version,
		text: text, publishedImports: map[string]bool{},
	}
	s.docs[uri] = doc
	s.publishDiagnostics(doc)
}

func (s *lspServer) didChange(params json.RawMessage) {
	var p struct {
		TextDocument   *lspVersionedTextDocument `json:"textDocument"`
		ContentChanges []struct {
			Range json.RawMessage `json:"range"`
			Text  *string         `json:"text"`
		} `json:"contentChanges"`
	}
	if err := json.Unmarshal(params, &p); err != nil || p.TextDocument == nil ||
		p.TextDocument.URI == nil || len(p.ContentChanges) == 0 {
		return
	}
	doc, ok := s.docs[*p.TextDocument.URI]
	if !ok {
		return // change for a document we do not hold (rejected or never opened)
	}
	// Full sync was advertised: every change carries the
	// whole text and no range. A ranged change means the
	// client ignored the capability; applying it as a
	// full replace would corrupt the buffer, so the
	// whole notification is dropped instead.
	text := ""
	for _, change := range p.ContentChanges {
		if change.Text == nil || len(change.Range) > 0 {
			return
		}
		text = *change.Text
	}
	if len(text) > lspMaxDocumentBytes {
		s.clearPublished(doc)
		delete(s.docs, doc.uri)
		s.publishLimitDiagnostic(doc.uri, fmt.Sprintf(
			"document too large for grass lsp: %d bytes (limit %d bytes); diagnostics, hover and completion are unavailable for it — grass check on the saved file has no such limit",
			len(text), lspMaxDocumentBytes))
		return
	}
	doc.text = text
	if p.TextDocument.Version != nil {
		doc.version = p.TextDocument.Version
	}
	s.publishDiagnostics(doc)
}

func (s *lspServer) didClose(params json.RawMessage) {
	var p struct {
		TextDocument *struct {
			URI *string `json:"uri"`
		} `json:"textDocument"`
	}
	if err := json.Unmarshal(params, &p); err != nil || p.TextDocument == nil ||
		p.TextDocument.URI == nil {
		return
	}
	uri := *p.TextDocument.URI
	if _, ok := fileURIToPath(uri); !ok {
		return
	}
	if doc, exists := s.docs[uri]; exists {
		s.clearPublished(doc)
		delete(s.docs, uri)
		return
	}
	// Not held (rejected at open/change, or never
	// opened): still clear, so a limit diagnostic
	// published for it does not linger.
	s.publishEmpty(uri)
}

// clearPublished empties diagnostics for the document
// and every import URI it last published for.
func (s *lspServer) clearPublished(doc *lspDocument) {
	s.publishEmpty(doc.uri)
	imports := make([]string, 0, len(doc.publishedImports))
	for uri := range doc.publishedImports {
		imports = append(imports, uri)
	}
	sort.Strings(imports)
	for _, uri := range imports {
		s.publishEmpty(uri)
	}
	doc.publishedImports = map[string]bool{}
}

func (s *lspServer) publishEmpty(uri string) {
	s.sendNotification("textDocument/publishDiagnostics", map[string]any{
		"uri":         uri,
		"diagnostics": []any{},
	})
}

// publishLimitDiagnostic reports a server-side bound
// (oversize document, too many open) as one diagnostic
// on the document itself: a notification cannot carry
// an error response, and silence would look like a
// clean file.
func (s *lspServer) publishLimitDiagnostic(uri, message string) {
	s.sendNotification("textDocument/publishDiagnostics", map[string]any{
		"uri": uri,
		"diagnostics": []any{map[string]any{
			"range":    lspRange(0, 0, 0, 1),
			"severity": 1,
			"source":   "grass lsp",
			"message":  message,
		}},
	})
}

func lspRange(startLine, startChar, endLine, endChar int) map[string]any {
	return map[string]any{
		"start": map[string]any{"line": startLine, "character": startChar},
		"end":   map[string]any{"line": endLine, "character": endChar},
	}
}

// publishDiagnostics runs grassc diagnose on the buffer
// and publishes the result grouped by file: the open
// document always (empty clears), each imported file
// with diagnostics under its own file:// URI, and
// empty for import URIs published last round but clean
// now. Order is deterministic: document, sorted
// imports, sorted clears.
func (s *lspServer) publishDiagnostics(doc *lspDocument) {
	diags := s.diagnose(doc.path, doc.text)
	if len(diags) > lspMaxDiagnostics {
		diags = diags[:lspMaxDiagnostics]
	}
	type group struct {
		path  string
		diags []diagnostic
	}
	groups := map[string]*group{
		doc.uri: {path: doc.path},
	}
	for _, d := range diags {
		uri, path := doc.uri, doc.path
		if d.File != "" && d.File != doc.path {
			path = d.File
			if !filepath.IsAbs(path) {
				path = filepath.Join(filepath.Dir(doc.path), path)
			}
			path = filepath.Clean(path)
			uri = pathToFileURI(path)
		}
		g, ok := groups[uri]
		if !ok {
			g = &group{path: path}
			groups[uri] = g
		}
		g.diags = append(g.diags, d)
	}

	// Line text per file, for scalar->UTF-16 column
	// conversion. The document's is the buffer; an
	// import's is a bounded read (display conversion
	// only — diagnostics themselves are grassc's). A
	// file that cannot be read that way falls back to
	// scalar columns, exact for ASCII lines.
	lineCache := map[string][]string{doc.uri: splitLines(doc.text)}
	linesFor := func(uri, path string) []string {
		if lines, ok := lineCache[uri]; ok {
			return lines
		}
		var lines []string
		if data, err := readBoundedRegular(path, lspMaxImportTextBytes); err == nil {
			lines = splitLines(string(data))
		}
		lineCache[uri] = lines
		return lines
	}

	publish := func(uri string, g *group) {
		items := []any{}
		lines := linesFor(uri, g.path)
		for _, d := range g.diags {
			items = append(items, convertDiagnostic(d, lines))
		}
		params := map[string]any{"uri": uri, "diagnostics": items}
		if uri == doc.uri && doc.version != nil {
			params["version"] = *doc.version
		}
		s.sendNotification("textDocument/publishDiagnostics", params)
	}

	publish(doc.uri, groups[doc.uri])
	importURIs := []string{}
	for uri := range groups {
		if uri != doc.uri {
			importURIs = append(importURIs, uri)
		}
	}
	sort.Strings(importURIs)
	for _, uri := range importURIs {
		publish(uri, groups[uri])
	}
	clears := []string{}
	for uri := range doc.publishedImports {
		if _, still := groups[uri]; !still {
			clears = append(clears, uri)
		}
	}
	sort.Strings(clears)
	for _, uri := range clears {
		s.publishEmpty(uri)
	}
	doc.publishedImports = map[string]bool{}
	for _, uri := range importURIs {
		doc.publishedImports[uri] = true
	}
}

// convertDiagnostic maps one grassc diagnostic (1-based
// line, 1-based Unicode scalar column, 0 = no position)
// to an LSP diagnostic (0-based line, UTF-16 columns).
// The range covers the one scalar at the column (both
// UTF-16 units when it is astral), clamped to the line.
func convertDiagnostic(d diagnostic, lines []string) map[string]any {
	severity := 1
	if d.Severity == "warning" {
		severity = 2
	}
	message := d.Message
	if r := []rune(message); len(r) > lspMaxDiagnosticRunes {
		message = string(r[:lspMaxDiagnosticRunes]) + "…"
	}
	line, start, end := 0, 0, 1
	if d.Line > 0 {
		line = d.Line - 1
		col := d.Column - 1
		if col < 0 {
			col = 0
		}
		if line < len(lines) {
			text := lines[line]
			start = utf16FromRuneIndex(text, col)
			end = utf16FromRuneIndex(text, col+1)
			if end <= start {
				end = start
			}
		} else {
			// Past the known text (EOF position, or an
			// import too large to read for conversion):
			// scalar column as-is, exact for ASCII.
			start, end = col, col+1
		}
	}
	return map[string]any{
		"range":    lspRange(line, start, line, end),
		"severity": severity,
		"source":   "grassc",
		"message":  message,
	}
}

// splitLines splits on \n and drops a trailing \r per
// line (CRLF documents: the \r is line-break, not text,
// for LSP positions).
func splitLines(text string) []string {
	lines := strings.Split(text, "\n")
	for i, line := range lines {
		lines[i] = strings.TrimSuffix(line, "\r")
	}
	return lines
}

// utf16FromRuneIndex converts a 0-based Unicode scalar
// index in line to a UTF-16 code-unit offset, clamped
// to the line. Astral scalars count 2.
func utf16FromRuneIndex(line string, runeIndex int) int {
	if runeIndex <= 0 {
		return 0
	}
	units, seen := 0, 0
	for _, r := range line {
		if seen >= runeIndex {
			break
		}
		seen++
		if r > 0xFFFF {
			units += 2
		} else {
			units++
		}
	}
	return units
}

// runeIndexFromUTF16 converts a UTF-16 offset to a
// 0-based scalar index. An offset inside a surrogate
// pair clamps to that scalar; an offset past the line
// clamps to the end. ok=false only for a negative
// offset (invalid params territory).
func runeIndexFromUTF16(line string, units int) (int, bool) {
	if units < 0 {
		return 0, false
	}
	seen, at := 0, 0
	for _, r := range line {
		width := 1
		if r > 0xFFFF {
			width = 2
		}
		if units < at+width {
			return seen, true
		}
		at += width
		seen++
	}
	return seen, true
}

// fileURIToPath accepts file:// URIs only: empty or
// localhost host, absolute path, no query/fragment, no
// NUL. Anything else is not a document this server
// serves (untitled:, git:, https: buffers get silence,
// stated in the docs).
func fileURIToPath(uri string) (string, bool) {
	u, err := url.Parse(uri)
	if err != nil || u.Scheme != "file" || u.Opaque != "" ||
		u.RawQuery != "" || u.Fragment != "" {
		return "", false
	}
	if u.Host != "" && !strings.EqualFold(u.Host, "localhost") {
		return "", false
	}
	path := u.Path
	if path == "" || !filepath.IsAbs(path) || strings.ContainsRune(path, 0) {
		return "", false
	}
	return path, true
}

func pathToFileURI(path string) string {
	u := url.URL{Scheme: "file", Path: path}
	return u.String()
}

// ---- hover & completion ----

type lspPositionParams struct {
	TextDocument *struct {
		URI *string `json:"uri"`
	} `json:"textDocument"`
	Position *struct {
		Line      *int `json:"line"`
		Character *int `json:"character"`
	} `json:"position"`
}

// positionDoc validates hover/completion params and
// resolves the open document + line text + scalar
// column. ok=false with answered=true means an error
// response was already sent; ok=false answered=false
// means "no result" (document not open, position past
// the text) and the caller answers null/empty.
func (s *lspServer) positionDoc(id json.RawMessage, params json.RawMessage, method string) (doc *lspDocument, lineText string, runeCol int, line int, answered bool) {
	var p lspPositionParams
	if err := json.Unmarshal(params, &p); err != nil || p.TextDocument == nil ||
		p.TextDocument.URI == nil || p.Position == nil ||
		p.Position.Line == nil || p.Position.Character == nil {
		s.sendError(id, lspErrInvalidParams,
			"invalid params: "+method+" needs textDocument.uri and position {line, character}")
		return nil, "", 0, 0, true
	}
	if *p.Position.Line < 0 || *p.Position.Character < 0 {
		s.sendError(id, lspErrInvalidParams,
			"invalid params: position line/character must be >= 0")
		return nil, "", 0, 0, true
	}
	doc, ok := s.docs[*p.TextDocument.URI]
	if !ok {
		return nil, "", 0, 0, false
	}
	lines := splitLines(doc.text)
	if *p.Position.Line >= len(lines) {
		return nil, "", 0, 0, false
	}
	lineText = lines[*p.Position.Line]
	runeCol, _ = runeIndexFromUTF16(lineText, *p.Position.Character)
	return doc, lineText, runeCol, *p.Position.Line, false
}

func isIdentRune(r rune) bool {
	return r == '_' || ('a' <= r && r <= 'z') || ('A' <= r && r <= 'Z') ||
		('0' <= r && r <= '9')
}

// inStringOrComment reports whether scalar column col
// of line sits inside a string literal or after a #
// comment start. Line-local is exact for Grass: string
// literals do not span lines (an unterminated string
// is a lexer error on its line).
func inStringOrComment(line string, col int) bool {
	runes := []rune(line)
	inStr := false
	for i := 0; i < col && i < len(runes); i++ {
		switch {
		case inStr && runes[i] == '\\':
			i++
		case inStr && runes[i] == '"':
			inStr = false
		case !inStr && runes[i] == '"':
			inStr = true
		case !inStr && runes[i] == '#':
			return true
		}
	}
	return inStr
}

// wordAt returns the identifier covering scalar column
// col (cursor on or just after the word counts, the
// usual editor behaviour), with its scalar span.
func wordAt(line string, col int) (word string, start, end int, ok bool) {
	runes := []rune(line)
	if col > len(runes) {
		col = len(runes)
	}
	start, end = col, col
	for start > 0 && isIdentRune(runes[start-1]) {
		start--
	}
	for end < len(runes) && isIdentRune(runes[end]) {
		end++
	}
	if start == end {
		return "", 0, 0, false
	}
	// A word starting with a digit is a number literal
	// fragment, not an identifier.
	if '0' <= runes[start] && runes[start] <= '9' {
		return "", 0, 0, false
	}
	return string(runes[start:end]), start, end, true
}

func (s *lspServer) hover(id json.RawMessage, params json.RawMessage) {
	doc, lineText, runeCol, line, answered := s.positionDoc(id, params, "textDocument/hover")
	if answered {
		return
	}
	if doc == nil || inStringOrComment(lineText, runeCol) {
		s.sendResult(id, nil)
		return
	}
	word, start, end, ok := wordAt(lineText, runeCol)
	if !ok {
		s.sendResult(id, nil)
		return
	}
	var value string
	if sym, found := declaredSymbols(doc.text)[word]; found {
		value = fmt.Sprintf("```grass\n%s\n```\n\n%s declared in this document (line %d).",
			sym.detail, sym.kind, sym.line)
	} else if kw, found := lspKeywords[word]; found {
		value = fmt.Sprintf("```grass\n%s\n```\n\n%s", kw.detail, kw.doc)
	} else {
		s.sendResult(id, nil)
		return
	}
	s.sendResult(id, map[string]any{
		"contents": map[string]any{"kind": "markdown", "value": value},
		"range": lspRange(line, utf16FromRuneIndex(lineText, start),
			line, utf16FromRuneIndex(lineText, end)),
	})
}

func (s *lspServer) completion(id json.RawMessage, params json.RawMessage) {
	doc, lineText, runeCol, _, answered := s.positionDoc(id, params, "textDocument/completion")
	if answered {
		return
	}
	empty := map[string]any{"isIncomplete": false, "items": []any{}}
	if doc == nil || inStringOrComment(lineText, runeCol) {
		s.sendResult(id, empty)
		return
	}
	// Prefix: identifier runes immediately before the
	// cursor. A digit-led run is a number, not a prefix.
	runes := []rune(lineText)
	if runeCol > len(runes) {
		runeCol = len(runes)
	}
	start := runeCol
	for start > 0 && isIdentRune(runes[start-1]) {
		start--
	}
	prefix := string(runes[start:runeCol])
	if prefix != "" && '0' <= prefix[0] && prefix[0] <= '9' {
		s.sendResult(id, empty)
		return
	}

	type item struct {
		label  string
		kind   int
		detail string
	}
	byLabel := map[string]item{}
	for name, kw := range lspKeywords {
		byLabel[name] = item{name, kw.kind, kw.detail}
	}
	// Declared symbols shadow nothing (keywords cannot
	// be redeclared) but are listed with their own
	// declaration detail.
	for name, sym := range declaredSymbols(doc.text) {
		kind := 6 // Variable
		if sym.kind == "function" {
			kind = 3 // Function
		}
		if sym.kind == "module alias" {
			kind = 9 // Module
		}
		byLabel[name] = item{name, kind, sym.detail}
	}
	labels := make([]string, 0, len(byLabel))
	for label := range byLabel {
		if strings.HasPrefix(label, prefix) {
			labels = append(labels, label)
		}
	}
	sort.Strings(labels)
	incomplete := false
	if len(labels) > lspMaxCompletionItems {
		labels = labels[:lspMaxCompletionItems]
		incomplete = true
	}
	items := []any{}
	for _, label := range labels {
		it := byLabel[label]
		items = append(items, map[string]any{
			"label":  it.label,
			"kind":   it.kind,
			"detail": it.detail,
		})
	}
	s.sendResult(id, map[string]any{
		"isIncomplete": incomplete,
		"items":        items,
	})
}

// ---- declared symbols (hover/completion only) ----

type lspSymbol struct {
	kind   string // "function", "variable" or "parameter"
	detail string // declaration shape, e.g. "fn double(x)"
	line   int    // 1-based declaration line
}

// declaredSymbols scans the document for declarations:
// fn name(params), let [mut] name, name := ...,
// for name in ..., and import ... as alias (v3.24).
// Strings and comments are skipped, so an import's
// alias arrives as the token after `as` whose own
// predecessor is `import`.
// This is a bounded lexical scan for editor hints, not
// a parser: it never decides validity (grassc does),
// it caps at lspMaxSymbols distinct names, first
// declaration of a name wins, and a name declared in a
// scope the cursor is not in may still be offered —
// stated LSP-lite scope, not type-aware completion.
func declaredSymbols(text string) map[string]lspSymbol {
	symbols := map[string]lspSymbol{}
	add := func(name, kind, detail string, line int) {
		if name == "" || len(name) > 128 || len(symbols) >= lspMaxSymbols {
			return
		}
		if _, isKeyword := lspKeywords[name]; isKeyword {
			return
		}
		if _, exists := symbols[name]; !exists {
			symbols[name] = lspSymbol{kind: kind, detail: detail, line: line}
		}
	}

	// Token stream with a small window: identifiers and
	// the few symbols the declaration shapes need.
	type token struct {
		text string
		line int
	}
	var prev, prev2 token
	// fn parameter collection state.
	inParams := false
	fnName := ""
	fnPub := false
	fnLine := 0
	var params []string

	emit := func(tok token) {
		switch {
		case inParams && tok.text == ")":
			detail := "fn " + fnName + "(" + strings.Join(params, ", ") + ")"
			if fnPub {
				detail = "pub " + detail
			}
			add(fnName, "function", detail, fnLine)
			for _, param := range params {
				add(param, "parameter", param+" (parameter of fn "+fnName+")", fnLine)
			}
			inParams, fnName, fnPub, params = false, "", false, nil
		case inParams:
			if tok.text != "," && tok.text != "(" && len(params) < 64 {
				params = append(params, tok.text)
			}
		case prev.text == "fn" && isIdentStart(tok.text):
			// Wait for the '(' before recording, so the
			// detail carries the parameter list; a fn
			// without parens is invalid code and simply
			// yields no symbol.
			fnName, fnLine = tok.text, tok.line
			fnPub = prev2.text == "pub"
		case fnName != "" && tok.text == "(":
			inParams, params = true, nil
		case fnName != "":
			fnName, fnPub = "", false // fn name not followed by '('
		case prev.text == "let" && tok.text == "mut":
			// handled when the name arrives (prev2=let)
		case prev.text == "mut" && prev2.text == "let" && isIdentStart(tok.text):
			add(tok.text, "variable", "let mut "+tok.text, tok.line)
		case prev.text == "let" && isIdentStart(tok.text):
			add(tok.text, "variable", "let "+tok.text, tok.line)
		case prev.text == "as" && prev2.text == "import" && isIdentStart(tok.text):
			add(tok.text, "module alias", "module alias "+tok.text+" (call "+tok.text+".fn(...))", tok.line)
		case prev.text == "for" && isIdentStart(tok.text):
			add(tok.text, "variable", "for "+tok.text+" in …", tok.line)
		case tok.text == ":=" && isIdentStart(prev.text):
			add(prev.text, "variable", prev.text+" := …", prev.line)
		}
		prev2, prev = prev, tok
	}

	runes := []rune(text)
	line := 1
	for i := 0; i < len(runes); i++ {
		r := runes[i]
		switch {
		case r == '\n':
			line++
		case r == '#':
			for i < len(runes) && runes[i] != '\n' {
				i++
			}
			i-- // let the loop count the newline
		case r == '"':
			i++
			for i < len(runes) && runes[i] != '"' && runes[i] != '\n' {
				if runes[i] == '\\' {
					i++
				}
				i++
			}
		case isIdentRune(r) && !('0' <= r && r <= '9'):
			start := i
			for i < len(runes) && isIdentRune(runes[i]) {
				i++
			}
			emit(token{string(runes[start:i]), line})
			i--
		case r == ':' && i+1 < len(runes) && runes[i+1] == '=':
			emit(token{":=", line})
			i++
		case r == '(' || r == ')' || r == ',':
			emit(token{string(r), line})
		}
		if len(symbols) >= lspMaxSymbols && !inParams {
			// Cap reached: stop scanning. (Mid-params we
			// finish the shape so fn detail stays whole;
			// add() still refuses past the cap.)
			return symbols
		}
	}
	return symbols
}

func isIdentStart(s string) bool {
	if s == "" {
		return false
	}
	r, _ := utf8.DecodeRuneInString(s)
	return r == '_' || ('a' <= r && r <= 'z') || ('A' <= r && r <= 'Z')
}

// ---- keyword / builtin table (hover/completion) ----

// lspKeyword is one lexer keyword's editor face:
// completion kind (3 Function, 14 Keyword), the
// signature/detail line, and the hover explanation.
// The key set must equal compiler/src/lexer.rs exactly
// — TestLSPKeywordTableCoversLexer gates both ways, so
// a new builtin cannot ship without its editor entry
// and a removed one cannot linger.
type lspKeyword struct {
	kind   int
	detail string
	doc    string
}

var lspKeywords = map[string]lspKeyword{
	// Syntax keywords.
	"fn":       {14, "fn name(params) => expr  |  fn name(params) { ... }", "Function definition. Types are inferred from the body and call sites; `fn main()` is the entry point."},
	"if":       {14, "if cond { ... } else { ... }", "Conditional, as a statement or as a value: `s := if x == 42 { \"ok\" } else { \"meh\" }`."},
	"else":     {14, "else { ... }", "The other branch of an `if`. `else if` chains work."},
	"while":    {14, "while cond { ... }", "Loop while the condition holds."},
	"for":      {14, "for x in a { ... }", "Iterate an array's elements or a map's keys (insertion order)."},
	"in":       {14, "for x in a { ... }", "Part of the `for` loop shape."},
	"break":    {14, "break", "Leave the innermost loop."},
	"continue": {14, "continue", "Skip to the next iteration of the innermost loop."},
	"return":   {14, "return expr", "Return a value from a block-bodied function; every path must return."},
	"let":      {14, "let x = expr", "Immutable declaration. `let mut x = expr` (or `x := expr`) declares a mutable variable."},
	"mut":      {14, "let mut x = expr", "Mutable declaration, the long form of `x := expr`."},
	"true":     {14, "true", "Boolean literal."},
	"false":    {14, "false", "Boolean literal."},
	"import":   {14, "import \"lib.grass\"  |  import \"lib.grass\" as lib", "Merge another local .grass file's functions into this program, or namespace them with `as lib` and call `lib.fn(...)`. Local files and pinned packages only, relative to the importing file; no network, no registry."},
	"print":    {3, "print(x)", "Print a value and a newline to stdout."},

	// Collections.
	"len":   {3, "len(x)", "Length of an array or a string (bytes for a string)."},
	"push":  {3, "push(a, v)", "A grown copy of array `a` with `v` appended; the original is unchanged — reassign to keep it."},
	"has":   {3, "has(m, \"k\")", "True when map `m` has key `\"k\"`."},
	"del":   {3, "del(m, \"k\")", "Remove a map entry in place; returns whether the key existed."},
	"clone": {3, "clone(x)", "Deep copy of an array, map or JSON value; sharing inside the value is preserved, nothing aliases the original."},

	// Math (v1.2).
	"pow":       {3, "pow(x, y)", "x raised to y (floats). C pow / host Math.pow edge cases: pow(0.0, 0.0) is 1.0."},
	"sqrt":      {3, "sqrt(x)", "Square root (float). sqrt of a negative is NaN."},
	"log":       {3, "log(x)", "Natural logarithm (float). log(0.0) is -inf, log of a negative is NaN."},
	"exp":       {3, "exp(x)", "e raised to x (float). Overflow is inf."},
	"floor":     {3, "floor(x)", "Largest integer float <= x."},
	"ceil":      {3, "ceil(x)", "Smallest integer float >= x."},
	"round":     {3, "round(x)", "Nearest integer float, halves away from zero."},
	"abs":       {3, "abs(x)", "Absolute value; int stays int (abs of i64::MIN wraps), float stays float."},
	"min":       {3, "min(a, b)", "Smaller of two ints or two floats; float NaN propagates."},
	"max":       {3, "max(a, b)", "Larger of two ints or two floats; float NaN propagates."},
	"sin":       {3, "sin(x)", "Sine, radians (float)."},
	"cos":       {3, "cos(x)", "Cosine, radians (float)."},
	"tan":       {3, "tan(x)", "Tangent, radians (float)."},
	"atan2":     {3, "atan2(y, x)", "Angle of (x, y) in radians, -PI..PI (floats)."},
	"rng_seed":  {3, "rng_seed(seed)", "Seed the deterministic RNG; returns the previous state."},
	"rng_next":  {3, "rng_next()", "Next deterministic random int (full i64 range)."},
	"rng_range": {3, "rng_range(bound)", "Deterministic random int in [0, bound)."},
	"rng_float": {3, "rng_float()", "Deterministic random float in [0, 1)."},
	"PI":        {3, "PI", "The float constant pi."},
	"E":         {3, "E", "The float constant e."},

	// JSON.
	"json_parse":       {3, "json_parse(s)", "Parse JSON text into a JSON value; a parse failure is an error value, never an exit."},
	"json_stringify":   {3, "json_stringify(v)", "JSON value to JSON text."},
	"json_kind":        {3, "json_kind(v)", "The kind of a JSON value as a string (\"object\", \"array\", \"string\", \"int\", \"float\", \"bool\", \"null\")."},
	"json_get":         {3, "json_get(v, \"k\")", "Object entry by key; wrong kind or missing key is a clean runtime error."},
	"json_at":          {3, "json_at(v, i)", "Array element by index; out of range is a clean runtime error."},
	"json_len":         {3, "json_len(v)", "Entries/elements in a JSON object/array, bytes in a JSON string."},
	"json_has":         {3, "json_has(v, \"k\")", "True when JSON object `v` has key `\"k\"`."},
	"json_as_int":      {3, "json_as_int(v)", "The integer inside a JSON int; strict by kind — a float is an error, never a silent truncation."},
	"json_as_float":    {3, "json_as_float(v)", "The float inside a JSON float; strict by kind — an int is an error, convert explicitly."},
	"json_as_string":   {3, "json_as_string(v)", "The string inside a JSON string."},
	"json_as_bool":     {3, "json_as_bool(v)", "The boolean inside a JSON bool."},
	"json_is_null":     {3, "json_is_null(v)", "True when `v` is JSON null."},
	"json_obj":         {3, "json_obj()", "An empty JSON object, to build up with `json_set`."},
	"json_arr":         {3, "json_arr()", "An empty JSON array, to build up with `json_push`."},
	"json_null":        {3, "json_null()", "The JSON null value."},
	"json_from_string": {3, "json_from_string(s)", "A JSON string leaf from a Grass string."},
	"json_from_int":    {3, "json_from_int(n)", "A JSON int leaf from a Grass integer."},
	"json_from_float":  {3, "json_from_float(x)", "A JSON float leaf; a non-finite float is a clean error (JSON has no inf/nan)."},
	"json_from_bool":   {3, "json_from_bool(b)", "A JSON bool leaf from a Grass boolean."},
	"json_set":         {3, "json_set(obj, \"k\", val)", "Functional: a shallow copy of `obj` with the entry set; the base is unchanged — reassign to keep it."},
	"json_push":        {3, "json_push(arr, val)", "Functional: a shallow copy of `arr` with `val` appended; the base is unchanged — reassign to keep it."},
	"json_del":         {3, "json_del(obj, \"k\")", "Functional: a shallow copy of `obj` without the entry; a missing key is still a copy, never an error."},

	// HTTP (HTTPS only, failure as a value).
	"http_get":         {3, "http_get(url)", "HTTPS GET; returns {\"status\": n, \"body\": s} or {\"error\": msg} — failure is a value, never an exit."},
	"http_post_json":   {3, "http_post_json(url, body)", "HTTPS POST with a JSON body; same result shape as `http_get`."},
	"http_get_h":       {3, "http_get_h(url, headers)", "HTTPS GET with custom headers (a map of strings)."},
	"http_post_json_h": {3, "http_post_json_h(url, body, headers)", "HTTPS POST-JSON with custom headers (a map of strings)."},

	// Usable pack: args/env/files/strings.
	"args":        {3, "args()", "Program arguments (no program name) as a fresh array of strings."},
	"env":         {3, "env(\"NAME\")", "Environment variable value, or \"\" when unset. Grass cannot set environment variables."},
	"read_file":   {3, "read_file(path)", "{\"ok\": true, \"content\": s} or {\"error\": msg}; at most 4 MiB, never an exit."},
	"write_file":  {3, "write_file(path, content)", "Atomic write (temp file + rename); {\"ok\": true} or {\"error\": msg}."},
	"sleep_ms":    {3, "sleep_ms(n)", "Sleep, clamped to 0..=60000 ms; returns the clamped value."},
	"concat":      {3, "concat(a, b)", "String concatenation."},
	"contains":    {3, "contains(s, sub)", "True when `sub` occurs in `s`."},
	"starts_with": {3, "starts_with(s, prefix)", "True when `s` starts with `prefix`."},
	"trim":        {3, "trim(s)", "Strip ASCII whitespace from both ends."},
	"to_int":      {3, "to_int(s)", "{\"ok\": true, \"value\": n} or {\"error\": msg}; never truncation or wraparound."},
	"exit_code":   {3, "exit_code(n)", "Exit now with code n (clamped 0..=255); never returns."},
	"eprint":      {3, "eprint(s)", "One line to stderr; returns len(s)."},
	"now_ms":      {3, "now_ms()", "Wall-clock epoch milliseconds (can step backwards; not monotonic)."},
	"to_string":   {3, "to_string(n)", "Decimal text of an integer."},
	"split":       {3, "split(s, sep)", "Split into an array of pieces; an empty separator is a clean exit."},
	"join":        {3, "join(parts, sep)", "Join an array of strings with `sep`."},
	"list_dir":    {3, "list_dir(path)", "{\"ok\": true, \"entries\": [...]} sorted by name, or {\"error\": msg}."},
	"substring":   {3, "substring(s, start, end)", "Byte-index slice, end exclusive, clamped; a boundary inside a UTF-8 character is a clean exit."},
	"replace":     {3, "replace(s, from, to)", "Replace every non-overlapping occurrence; an empty `from` is a clean exit."},
	"path_join":   {3, "path_join(a, b)", "Join path pieces with exactly one `/`; an absolute `b` replaces `a`."},
	"file_exists": {3, "file_exists(path)", "True when stat succeeds (symlinks followed)."},
	"mkdir":       {3, "mkdir(path)", "Create one directory level; an existing directory is ok. {\"ok\": true} or {\"error\": msg}."},
	"remove_file": {3, "remove_file(path)", "Remove a file (directories refused). {\"ok\": true} or {\"error\": msg}."},
	"append_file": {3, "append_file(path, content)", "Append to a file (not atomic; symlinks refused). {\"ok\": true} or {\"error\": msg}."},
	"read_stdin":  {3, "read_stdin()", "All of stdin as {\"ok\": true, \"content\": s} or {\"error\": msg}; at most 4 MiB."},
	"format_ms":   {3, "format_ms(ms)", "Epoch milliseconds as ISO-8601 UTC text."},

	// Error values.
	"is_error":      {3, "is_error(v)", "True exactly when `v` is an object whose \"error\" entry is a string."},
	"error_message": {3, "error_message(v)", "The error message, or \"\" when `v` is not an error value."},
	"with_context":  {3, "with_context(v, ctx)", "An error value gains a \"ctx: \" prefix (a new value; the original is unchanged); anything else passes through."},
	"expect_ok":     {3, "expect_ok(v, ctx)", "`v` unchanged, or on an error value: print `grass: <ctx>: <msg>` to stderr and exit 1."},

	// Numbers.
	"to_float":        {3, "to_float(n)", "Integer to f64 float. Int/float never mix implicitly — convert explicitly."},
	"float_to_int":    {3, "float_to_int(x)", "Float to integer, truncating and saturating."},
	"float_to_string": {3, "float_to_string(x)", "Shortest-round-trip float text, byte-equal to print(x) without the newline."},

	// Testing / processes.
	"assert": {3, "assert(cond, msg)", "Returns true, or on failure prints file:line + msg to stderr and exits 1."},
	"exec":   {3, "exec(cmd, args)", "Run a program by argv array, never a shell; result is {\"ok\": true, \"code\": n, \"stdout\": s, \"stderr\": s} or {\"error\": msg}."},
}
